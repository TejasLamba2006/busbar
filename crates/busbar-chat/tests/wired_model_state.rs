//! What a failed or served turn leaves behind: the retired-model record, the per-model breaker and
//! the account's own cooldown, through the real chat route.
//!
//! The breaker registry is process-wide, so every test uses its own model ids.

mod common;

use axum::http::StatusCode;
use common::{Fixture, Mock, Reply, call, chat, fixture, spawn_mock};
use busbar_db::repo::ModelDeprecation;
use serde_json::{Value, json};

const RETIRED: &str = r#"{"error":{"type":"ModelDeprecated","message":"old was retired, use qwen3-32b instead","successor":"qwen3-32b"}}"#;

/// Answers `dead` for the named model and serves every other one.
async fn upstream(dead_model: &'static str, status: u16, dead: &'static str) -> Mock {
    spawn_mock(move |_, body| {
        if body["model"] == dead_model {
            Reply::json(status, dead)
        } else {
            Reply::ok("served by the live model")
        }
    })
    .await
}

fn record(f: &Fixture, model: &str) -> Option<ModelDeprecation> {
    f.repo.get_model_deprecation("deepseek", model).expect("read record")
}

// go: internal/handlers/chat/deprecation_failover_test.go::TestComboFailsOverPastDeprecatedModel
#[tokio::test]
async fn a_combo_passes_a_retired_model_and_records_it() {
    let up = upstream("old-a", 410, RETIRED).await;
    let f = fixture();
    f.upstream_conn("deepseek", "conn-1", 1, &up.url);
    f.upstream_conn("deepseek", "conn-2", 2, &up.url);
    f.combo("retired-combo", &["deepseek/old-a", "deepseek/live-a"], "fallback");
    let app = f.app();
    let (status, _, body) = call(&app, "/chat/completions", &chat("retired-combo")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("served by the live model"), "{body}");
    let gone = record(&f, "old-a").expect("the dashboard needs the record");
    assert_eq!((gone.status.as_str(), gone.successor.as_str()), ("gone", "qwen3-32b"));
    assert_eq!(up.hits(), 2, "the retired model costs one call");
}

// go: internal/handlers/chat/deprecation_failover_test.go::TestNonModelGoneErrorDoesNotRecordDeprecation
#[tokio::test]
async fn a_410_about_something_else_records_nothing() {
    let up = upstream("old-b", 410, r#"{"error":{"type":"session_expired","message":"session expired, re-claim it"}}"#).await;
    let f = fixture();
    f.upstream_conn("deepseek", "conn-1", 1, &up.url);
    f.combo("expired-combo", &["deepseek/old-b", "deepseek/live-b"], "fallback");
    call(&f.app(), "/chat/completions", &chat("expired-combo")).await;
    assert_eq!(record(&f, "old-b"), None);
}

// go: internal/handlers/chat/deprecation_failover_test.go::TestServedRequestClearsDeprecation
#[tokio::test]
async fn a_served_request_clears_the_record() {
    let up = upstream("none", 410, RETIRED).await;
    let f = fixture();
    f.upstream_conn("deepseek", "conn-1", 1, &up.url);
    f.repo
        .record_model_deprecation(ModelDeprecation {
            provider: "deepseek".into(),
            model: "live-c".into(),
            status: "gone".into(),
            ..Default::default()
        })
        .unwrap();
    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("deepseek/live-c")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(f.state.usage_writer.flush(std::time::Duration::from_secs(5)));
    assert_eq!(record(&f, "live-c"), None);
}

/// A passing fault badges the model; the only account stays usable.
#[tokio::test]
async fn a_500_badges_the_model_without_locking_the_account() {
    let up = spawn_mock(|hit, _| if hit == 1 { Reply::json(500, "{}") } else { Reply::ok("back") }).await;
    let f = fixture();
    f.upstream_conn("deepseek", "conn-1", 1, &up.url);
    let app = f.app();
    let (status, _, _) = call(&app, "/chat/completions", &chat("deepseek/flaky-d")).await;
    assert_ne!(status, StatusCode::OK);
    assert_eq!(record(&f, "flaky-d").expect("badge").status, "cooldown");
    let (status, _, body) = call(&app, "/chat/completions", &chat("deepseek/flaky-d")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

// go: internal/handlers/chat/model_breaker_combo_test.go::TestModelBreakerCombo_SkipsOpenBreakerWithoutStarvingSiblingModel
#[tokio::test]
async fn an_open_model_breaker_is_skipped_and_the_sibling_keeps_both_accounts() {
    let up = upstream("broken-e", 200, "{}").await;
    let f = fixture();
    f.upstream_conn("deepseek", "conn-1", 1, &up.url);
    f.upstream_conn("deepseek", "conn-2", 2, &up.url);
    f.combo("breaker-combo", &["deepseek/broken-e", "deepseek/live-e"], "fallback");
    let breaker = busbar_resilience::modelbreaker::breaker_for("deepseek", "broken-e", Default::default());
    while breaker.allow() {
        breaker.record_failure();
    }
    let app = f.app();
    let (status, _, body) = call(&app, "/chat/completions", &chat("breaker-combo")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(up.bodies.lock().iter().all(|sent| sent["model"] == "live-e"));

    let (status, headers, body) = call(&app, "/chat/completions", &chat("deepseek/broken-e")).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    let error: Value = serde_json::from_str(&body).expect("a parseable refusal");
    assert_eq!(error["error"]["code"], "model_cooling_down", "{body}");
    assert!(headers.contains_key("retry-after"), "{headers:?}");
}

/// Only a model that is itself unavailable opens the breaker; a provider fault does not.
// go: internal/handlers/chat/model_breaker_test.go::TestModelBreakerFailureChargesOnlyModelScope
#[tokio::test]
async fn live_failures_open_the_breaker_only_for_an_unavailable_model() {
    for (model, status, reply, opens) in [
        ("missing-f", 404, r#"{"error":{"code":"model_not_found","message":"The model does not exist"}}"#, true),
        ("down-f", 500, r#"{"error":{"message":"internal"}}"#, false),
        ("long-f", 400, r#"{"error":{"code":"context_length_exceeded","message":"maximum context length"}}"#, false),
    ] {
        let up = upstream(model, status, reply).await;
        let breaker = busbar_resilience::modelbreaker::breaker_for("deepseek", model, Default::default());
        for _ in 0..7 {
            let f = fixture();
            f.upstream_conn("deepseek", "conn-1", 1, &up.url);
            call(&f.app(), "/chat/completions", &chat(&format!("deepseek/{model}"))).await;
        }
        assert_eq!(!breaker.allow(), opens, "{model}");
        assert_eq!(up.hits() < 7, opens, "{model}: an open breaker saves the call");
    }
}

/// An account that answers again loses its cooldown, recorded error and ban streak at once.
#[tokio::test]
async fn a_served_account_leaves_its_cooldown() {
    let up = spawn_mock(|_, _| Reply::ok("ok")).await;
    let f = fixture();
    let past = common::iso_in(-chrono::Duration::minutes(1));
    f.insert_conn("deepseek", "conn-1", 1, &json!({
        "apiKey": "sk-1", "baseUrl": up.url, "allowPrivateNetworking": true,
        "rateLimitedUntil": past, "accountLockedUntil": past, "accountBanFailureCount": 3,
        "backoffLevel": 4, "status": "error", "lastError": {"status": 429},
        "modelLock_live-g": past, "modelLock_other": past,
    }).to_string());
    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("deepseek/live-g")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(f.state.usage_writer.flush(std::time::Duration::from_secs(5)));
    let data: Value = serde_json::from_str(&f.connection_data("conn-1")).unwrap();
    for key in ["rateLimitedUntil", "accountLockedUntil", "lastError", "modelLock_live-g"] {
        assert!(data[key].is_null(), "{key}: {data}");
    }
    assert_eq!((&data["accountBanFailureCount"], &data["backoffLevel"]), (&json!(0), &json!(0)));
    assert_eq!(data["status"], "active");
    assert_eq!(data["modelLock_other"], past, "another model's lock is not this turn's to lift");
}
