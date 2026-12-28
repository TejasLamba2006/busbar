use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::Extension;
use busbar_db::repo::CreateApiKeyParams;
use busbar_db::usage::UsageHistoryWrite;
use busbar_policy::budget::{held_micros, model_dim};
use serde_json::{Value, json};

use crate::common::{Fixture, Reply, fixture, spawn_mock};
use crate::support::post;

const MODEL: &str = "deepseek-chat";

fn insert_key(f: &Fixture, id: &str, raw: &str) {
    f.repo.create_api_key(CreateApiKeyParams {
        id: id.into(), key: raw.into(), name: Some(id.into()), machine_id: None,
        key_display: None, token_quota: 0, context_limit: 0,
    }).expect("insert API key");
}

fn keyed_app(f: &Fixture, raw: &str) -> axum::Router {
    let key = f.repo.get_api_key_by_key(raw).expect("lookup key").expect("key row");
    f.app().layer(Extension(busbar_auth::AuthenticatedApiKey(key)))
}

fn save_settings(f: &Fixture, model_budget: Value, disabled: bool) {
    f.raw_settings(&json!({
        "modelBudgets":model_budget,
        "budgetReservationDisabled":disabled
    }).to_string());
}

fn seed_spend(f: &Fixture, raw: &str, cost: f64) {
    f.repo.insert_usage_history(&UsageHistoryWrite {
        provider: "deepseek".into(), model: MODEL.into(), connection_id: "c1".into(),
        api_key: "sk-upstream".into(), client_key: busbar_chat::usage_log::mask_api_key(raw),
        endpoint: "/v1/chat/completions".into(), prompt_tokens: 10, completion_tokens: 5,
        cost, status: "success".into(), tokens: "{}".into(), meta: "{}".into(),
        ..UsageHistoryWrite::default()
    }).expect("seed usage");
}

fn request() -> Value {
    json!({"model":"deepseek/deepseek-chat","max_tokens":1_000_000,"messages":[{"role":"user","content":"hello ".repeat(2000)}]})
}

fn unique_key(test: &str) -> (String, String) {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    (format!("budget-reservation-{test}-{id}"), format!("sk-budget-reservation-{test}-{id}"))
}

/// Go `modelBudgetLedgerSpellings`: the bare resolved id and its provider-prefixed form.
fn spellings() -> Vec<String> {
    vec![MODEL.to_owned(), format!("deepseek/{MODEL}")]
}

fn model_budget() -> Value {
    json!({MODEL:{"limitMicros":1_000_000,"period":"monthly"}})
}

// go: internal/handlers/chat/budget_reservation_test.go::TestBudgetReservationHoldsClampedToRemainder
#[tokio::test]
async fn holds_clamp_to_remaining_model_budget() {
    let upstream = spawn_mock(|_, _| Reply::ok("served").after(Duration::from_millis(100))).await;
    let f = fixture();
    f.upstream_conn("deepseek", "budget-reservation-clamp", 1, &upstream.url);
    let (id, raw) = unique_key("clamp");
    insert_key(&f, &id, &raw);
    seed_spend(&f, &raw, 0.999);
    save_settings(&f, model_budget(), false);
    let app = keyed_app(&f, &raw);
    let client = tokio::spawn({
        let app = app.clone();
        async move { post(&app, "/chat/completions", &request(), &[]).await }
    });
    let dim = model_dim(&raw, &spellings());
    tokio::time::timeout(Duration::from_secs(2), async {
        while held_micros(&dim) == 0 { tokio::task::yield_now().await; }
    }).await.expect("first request took a reservation");
    assert_eq!(held_micros(&dim), 1_000, "the clamped remainder: limit 1000000 - spend 999000");
    // While the hold is alive a second request sees spend + hold at the ceiling.
    let (status, _, _) = post(&app, "/chat/completions", &request(), &[]).await;
    assert_eq!(status, axum::http::StatusCode::PAYMENT_REQUIRED);
    let (status, _, _) = client.await.expect("upstream request task");
    assert_eq!(status, axum::http::StatusCode::OK);
    assert_eq!(held_micros(&dim), 0, "finished request releases its hold");
    let (status, _, text) = post(&app, "/chat/completions", &request(), &[]).await;
    assert_eq!(status, axum::http::StatusCode::OK, "a fresh request after the release is admitted: {text}");
}

/// Sends `body` and reports its status plus the largest hold the model dimension showed meanwhile.
async fn status_and_peak_hold(app: &axum::Router, body: &Value, dim: &str) -> (axum::http::StatusCode, i64) {
    let task = tokio::spawn({
        let (app, body) = (app.clone(), body.clone());
        async move { post(&app, "/chat/completions", &body, &[]).await }
    });
    let mut peak = 0;
    while !task.is_finished() {
        peak = peak.max(held_micros(dim));
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    (task.await.expect("request task").0, peak)
}

// go: internal/handlers/chat/budget_reservation_test.go::TestBudgetReservationInertShapes
#[tokio::test]
async fn no_hold_for_unpriceable_combo_keyless_or_disabled_request() {
    let upstream = spawn_mock(|_, _| Reply::ok("served").after(Duration::from_millis(60))).await;
    let f = fixture();
    f.upstream_conn("deepseek", "budget-reservation-inert", 1, &upstream.url);
    let (id, raw) = unique_key("inert");
    insert_key(&f, &id, &raw);
    seed_spend(&f, &raw, 0.0);
    save_settings(&f, model_budget(), false);
    let app = keyed_app(&f, &raw);

    let mut unpriceable = request();
    unpriceable["model"] = json!("deepseek/no-such-model-xyz");
    let (status, _, _) = post(&app, "/chat/completions", &unpriceable, &[]).await;
    // No price, so no hold and no refusal: the upstream answers.
    assert_eq!(status, axum::http::StatusCode::OK);
    let dim = model_dim(&raw, &spellings());

    f.repo.create_combo(
        "budget-reservation-inert-combo",
        "budget-reservation-inert-combo",
        Some("llm"),
        r#"["deepseek/deepseek-chat"]"#,
        "",
        "fallback",
    ).expect("seed combo");
    let mut combo = request();
    combo["model"] = json!("budget-reservation-inert-combo");
    let (status, peak) = status_and_peak_hold(&app, &combo, &dim).await;
    assert_eq!((status, peak), (axum::http::StatusCode::OK, 0), "a combo takes no hold in v1");

    // A keyless caller has nothing to hold against.
    let (status, peak) = status_and_peak_hold(&f.app(), &request(), &dim).await;
    assert_eq!((status, peak), (axum::http::StatusCode::OK, 0), "a keyless caller takes no hold");

    save_settings(&f, model_budget(), true);
    let (status, peak) = status_and_peak_hold(&app, &request(), &dim).await;
    assert_eq!((status, peak), (axum::http::StatusCode::OK, 0), "the settings toggle turns the holds off");

    // Control: with the feature on, the same keyed request does take a hold.
    save_settings(&f, model_budget(), false);
    let (status, peak) = status_and_peak_hold(&app, &request(), &dim).await;
    assert_eq!(status, axum::http::StatusCode::OK);
    assert!(peak > 0, "the same request takes a hold when reservations are on");
    assert_eq!(held_micros(&dim), 0);
    assert_eq!(upstream.hits(), 5);
}

// go: internal/handlers/chat/budget_reservation_test.go::TestBudgetReservationUnarmedKeyTakesNoHold
#[tokio::test]
async fn unarmed_key_budget_takes_no_hold() {
    let upstream = spawn_mock(|_, _| Reply::ok("served")).await;
    let f = fixture();
    f.upstream_conn("deepseek", "budget-reservation-unarmed", 1, &upstream.url);
    let (id, raw) = unique_key("unarmed");
    insert_key(&f, &id, &raw);
    seed_spend(&f, &raw, 0.0);
    save_settings(&f, json!({}), false);
    let (status, _, text) = post(&keyed_app(&f, &raw), "/chat/completions", &request(), &[]).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{text}");
    let dim = model_dim(&raw, &spellings());
    assert_eq!(held_micros(&dim), 0);
    assert_eq!(upstream.hits(), 1);
}
