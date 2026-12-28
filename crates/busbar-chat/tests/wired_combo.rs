//! How a combo picks its first member: stored weights, stored order, the smart router, and what a
//! restricted key may reach, through the real chat route.

mod common;

use axum::{body::Body, http::Request};
use common::{Fixture, Mock, Reply, call, chat, fixture, spawn_mock};
use serde_json::{Value, json};
use tower::ServiceExt;

fn models(up: &Mock) -> Vec<String> {
    let bodies = up.bodies.lock();
    bodies
        .iter()
        .filter(|body| body.get("questions").is_none())
        .map(|body| body["model"].as_str().unwrap_or_default().to_owned())
        .collect()
}

fn combo_row(f: &Fixture, name: &str, entries: Value) {
    f.repo
        .create_combo(&format!("combo-{name}"), name, Some("llm"), &entries.to_string(), "", "")
        .expect("combo");
}

fn strategy(f: &Fixture, name: &str, config: Value) {
    f.raw_settings(&json!({"comboStrategies": {name: config}}).to_string());
}

/// Weights live in the combo row when the settings carry none.
#[tokio::test]
async fn round_robin_follows_the_weights_stored_in_the_combo() {
    let up = spawn_mock(|_, _| Reply::ok("ok")).await;
    let f = fixture();
    f.upstream_conn("deepseek", "conn-1", 1, &up.url);
    combo_row(&f, "weighted", json!([
        {"model": "deepseek/heavy", "weight": 3}, {"model": "deepseek/light", "weight": 1},
    ]));
    strategy(&f, "weighted", json!({"strategy": "round-robin"}));
    let app = f.app();
    for _ in 0..8 {
        call(&app, "/chat/completions", &chat("weighted")).await;
    }
    let served = models(&up);
    let heavy = served.iter().filter(|model| *model == "heavy").count();
    assert_eq!((heavy, served.len()), (6, 8), "{served:?}");
}

#[tokio::test]
async fn respect_stored_order_switches_the_rotation_off() {
    for (respect, want) in [(true, vec!["a", "a", "a", "a"]), (false, vec!["a", "b", "a", "b"])] {
        let up = spawn_mock(|_, _| Reply::ok("ok")).await;
        let f = fixture();
        f.upstream_conn("deepseek", "conn-1", 1, &up.url);
        combo_row(&f, "stored", json!(["deepseek/a", "deepseek/b"]));
        strategy(&f, "stored", json!({"strategy": "round-robin", "respectStoredOrder": respect}));
        let app = f.app();
        for _ in 0..4 {
            call(&app, "/chat/completions", &chat("stored")).await;
        }
        assert_eq!(models(&up), want, "respectStoredOrder={respect}");
    }
}

/// The router model picks the member; the session keeps it without asking again under `strict`, and
/// loses the pin once that member fails.
#[tokio::test]
async fn the_smart_strategy_asks_its_router_model_and_pins_the_session() {
    let up = spawn_mock(|_, body| {
        if body.get("questions").is_some() {
            Reply::json(200, r#"{"answers":{"route":{"choice":"deepseek/b","confidence":0.95}}}"#)
        } else if body["messages"][0]["content"] == "break" && body["model"] == "b" {
            Reply::json(500, "{}")
        } else {
            Reply::ok("ok")
        }
    })
    .await;
    let f = fixture();
    f.upstream_conn("deepseek", "conn-1", 1, &up.url);
    combo_row(&f, "clever", json!(["deepseek/a", "deepseek/b"]));
    strategy(&f, "clever", json!({"strategy": "smart", "smartPolicy": "strict", "routerModel": "deepseek/router"}));
    let app = f.app();
    let ask = |content: &str| {
        json!({"model": "clever", "metadata": {"session_id": "s1"},
            "messages": [{"role": "user", "content": content}]})
    };
    let asked = |up: &Mock| up.bodies.lock().iter().filter(|b| b.get("questions").is_some()).count();
    for _ in 0..3 {
        call(&app, "/chat/completions", &ask("hi")).await;
    }
    assert_eq!(models(&up), ["b", "b", "b"]);
    assert_eq!(asked(&up), 1, "a locked session is not evaluated again");
    call(&app, "/chat/completions", &ask("break")).await;
    assert_eq!(models(&up)[3..], ["b", "a"], "the turn moves on to the other member");
    call(&app, "/chat/completions", &ask("hi")).await;
    assert_eq!(asked(&up), 2, "the failed member lost the pin");
}

/// An image sent to a text-only combo pulls in a vision model from the adapter pool, but never one
/// the caller's key may not use.
#[tokio::test]
async fn the_capacity_adapter_respects_the_keys_allowed_models() {
    for (allowed, reaches) in [
        (vec![], true),
        (vec!["texts".to_owned()], false),
        (vec!["texts".to_owned(), "openai/gpt-4o".to_owned()], true),
    ] {
        let text = spawn_mock(|_, _| Reply::ok("text")).await;
        let vision = spawn_mock(|_, _| Reply::ok("vision")).await;
        let f = fixture();
        f.upstream_conn("deepseek", "conn-text", 1, &text.url);
        f.upstream_conn("openai", "conn-vision", 1, &vision.url);
        combo_row(&f, "texts", json!(["deepseek/deepseek-chat"]));
        f.raw_settings(r#"{"capacityAdapter":{"vision":{"enabled":true,"models":["openai/gpt-4o"]}}}"#);
        let key: busbar_db::repo::ApiKey =
            serde_json::from_value(json!({"id": "key-1", "key": "sk-1", "isActive": 1,
                "createdAt": "2026-07-18T00:00:00Z"})).unwrap();
        if !allowed.is_empty() {
            f.repo.set_allowed_models("key-1", &allowed).expect("allow");
        }
        let body = json!({"model": "texts", "messages": [{"role": "user", "content": [
            {"type": "text", "text": "what is this"},
            {"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA"}},
        ]}]});
        let mut request = Request::builder()
            .method("POST")
            .uri("/chat/completions")
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        request.extensions_mut().insert(busbar_auth::AuthenticatedApiKey(key));
        let response = f.app().oneshot(request).await.unwrap();
        assert_eq!(response.status(), 200, "{allowed:?}");
        assert_eq!(vision.hits() == 1, reaches, "{allowed:?}");
        assert_eq!(text.hits() == 1, !reaches, "{allowed:?}");
    }
}

/// A nested combo is judged by its members, so one that can read the image goes ahead of a
/// text-only member and keeps the adapter pool out.
#[tokio::test]
async fn a_capable_nested_combo_is_used_before_the_adapter_pool() {
    let text = spawn_mock(|_, _| Reply::ok("text")).await;
    let nested = spawn_mock(|_, _| Reply::ok("nested")).await;
    let pool = spawn_mock(|_, _| Reply::ok("pool")).await;
    let f = fixture();
    f.upstream_conn("deepseek", "conn-text", 1, &text.url);
    f.upstream_conn("openai", "conn-nested", 1, &nested.url);
    f.upstream_conn("mistral", "conn-pool", 1, &pool.url);
    combo_row(&f, "seeing", json!(["openai/gpt-4o"]));
    combo_row(&f, "middle", json!(["seeing"]));
    combo_row(&f, "main", json!(["deepseek/deepseek-chat", "middle"]));
    f.raw_settings(r#"{"capacityAdapter":{"vision":{"enabled":true,"models":["mistral/pixtral-12b"]}}}"#);
    let body = json!({"model": "main", "messages": [{"role": "user", "content": [
        {"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA"}},
    ]}]});
    call(&f.app(), "/chat/completions", &body).await;
    assert_eq!((text.hits(), nested.hits(), pool.hits()), (0, 1, 0));
}
