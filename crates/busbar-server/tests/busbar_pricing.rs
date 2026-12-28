//! Busbar's manual prices (kv scope `pricing`) set the cost a request records, and a key budget is
//! measured on that cost. The database is the one `scripts/busbar_key_fixture.mjs` writes; the
//! price row is the shape Busbar's `pricingRepo.js` stores: one row per provider, `{model: rates}`.

#[path = "it/common.rs"]
mod common;

use axum::http::Method;
use common::{Env, Upstream, chat_body, chat_completion};
use busbar_db::SqlExt;
use serde_json::json;

/// The manual prices are process-wide state that opening a server reloads: one scenario at a time.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn key_of(env: &Env, name: &str) -> String {
    env.repo
        .db()
        .with(|conn| {
            conn.query_row("SELECT key FROM apiKeys WHERE name=?", [name], |row| row.get(0)).db()
        })
        .expect("fixture key")
}

/// The fixture database, optionally with a manual price for `deepseek-chat` already stored, and
/// the operator's connection pointed at a fake provider.
async fn world(price: Option<&str>) -> (Env, Upstream) {
    let env = Env::with_config(|config| {
        let dir = config.data_dir.join("db");
        std::fs::create_dir_all(&dir).unwrap();
        let conn = rusqlite::Connection::open(dir.join("data.sqlite")).unwrap();
        conn.execute_batch(include_str!("fixtures/busbar_keys.sql")).unwrap();
        if let Some(price) = price {
            conn.execute(
                "INSERT INTO kv(scope,key,value) VALUES('pricing','deepseek',?)",
                [price],
            )
            .unwrap();
        }
    });
    let provider = env.upstream(|_| chat_completion()).await;
    let url = format!("{}/chat/completions", provider.url);
    env.repo
        .db()
        .with(|conn| {
            conn.execute(
                "UPDATE providerConnections SET data=json_set(data,'$.providerSpecificData.baseUrl',?) WHERE name='op-deepseek'",
                [url.as_str()],
            )
            .db()
        })
        .expect("point the connection at the fake provider");
    (env, provider)
}

async fn call(env: &Env, key: &str) -> (u16, String) {
    let res = env
        .req(Method::POST, "/v1/chat/completions")
        .api_key(&key_of(env, key))
        .json(&chat_body("deepseek/deepseek-chat", false))
        .send()
        .await;
    let code = res.json()["error"]["code"].as_str().unwrap_or_default().to_owned();
    (res.status, code)
}

/// The dearest recorded request: the fixture's own history rows cost a few dollars at most.
async fn dearest_cost(env: &Env) -> f64 {
    env.usage_rows().await.iter().map(|row| row.cost).fold(0.0, f64::max)
}

#[tokio::test]
async fn a_price_row_written_by_busbar_exhausts_a_key_budget() {
    let _serial = SERIAL.lock().await;
    // 11 + 7 tokens at $1000 per token is far past what `budget-left` has left of $1000.
    let (env, provider) = world(Some(
        r#"{"deepseek-chat":{"input":1000000000,"output":1000000000}}"#,
    ))
    .await;
    assert_eq!(call(&env, "budget-left").await, (200, String::new()));
    env.flush_usage().await;
    assert!(dearest_cost(&env).await > 10_000.0, "the manual price is the recorded cost");
    assert_eq!(call(&env, "budget-left").await, (402, "payment_required".into()));
    assert_eq!(provider.count(), 1, "the exhausted key reaches no provider");
}

#[tokio::test]
async fn without_the_row_the_same_key_keeps_its_budget() {
    let _serial = SERIAL.lock().await;
    let (env, provider) = world(None).await;
    for _ in 0..2 {
        assert_eq!(call(&env, "budget-left").await, (200, String::new()));
        env.flush_usage().await;
    }
    assert!(dearest_cost(&env).await < 100.0);
    assert_eq!(provider.count(), 2);
}

#[tokio::test]
async fn the_pricing_api_reads_and_writes_the_rows_busbar_reads() {
    let _serial = SERIAL.lock().await;
    let (env, _provider) = world(None).await;
    let stored = |env: &Env| {
        env.repo
            .db()
            .with(|conn| {
                conn.query_row(
                    "SELECT value FROM kv WHERE scope='pricing' AND key='deepseek'",
                    [],
                    |row| row.get::<_, String>(0),
                )
                .db()
            })
            .ok()
            .map(|raw| serde_json::from_str::<serde_json::Value>(&raw).expect("JSON row"))
    };

    let res = env.patch("/api/pricing", &json!({"deepseek": {"deepseek-chat": {"input": 5.0, "output": 6.0}}})).await;
    res.assert_status(200);
    assert_eq!(stored(&env), Some(json!({"deepseek-chat": {"input": 5.0, "output": 6.0}})));
    // A partial edit merges into the row, as Busbar's `updatePricing` does.
    env.patch("/api/pricing", &json!({"deepseek": {"deepseek-chat": {"input": 7.0}}}))
        .await
        .assert_status(200);
    assert_eq!(stored(&env), Some(json!({"deepseek-chat": {"input": 7.0, "output": 6.0}})));

    let one = env.get("/api/pricing?provider=deepseek&model=deepseek-chat").await;
    // The row is laid over the built-in price: unedited fields keep the rates underneath.
    let one = one.json();
    assert_eq!((&one["rates"]["input"], &one["rates"]["output"], &one["source"]), (&json!(7.0), &json!(6.0), &json!("manual")));
    assert!(one["rates"]["cached"].as_f64().unwrap_or_default() > 0.0, "{one}");
    let view = env.get("/api/pricing").await.json();
    assert_eq!(view["manualOverrides"]["deepseek"]["deepseek-chat"]["input"], 7.0);

    for (body, field) in [
        (json!({"deepseek": {"m": {"input": -1}}}), "input"),
        (json!({"deepseek": {"m": {"bogus": 1}}}), "bogus"),
    ] {
        let res = env.patch("/api/pricing", &body).await;
        res.assert_status(400);
        assert!(res.text().contains(field), "{}", res.text());
    }

    env.delete("/api/pricing?provider=deepseek&model=deepseek-chat").await.assert_status(200);
    assert_eq!(stored(&env), None, "an emptied row is deleted");
    let one = env.get("/api/pricing?provider=deepseek&model=deepseek-chat").await;
    assert_eq!(one.json()["source"], "hardcoded");
}
