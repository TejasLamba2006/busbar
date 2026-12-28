//! Go `usage_webhook_test.go`: the request-terminal webhook events. Its own test binary: the
//! webhook emitter is process-wide, so an armed source would also see every other test's logs.

mod common;

use std::sync::Arc;
use std::time::Duration;

use axum::{Router, body::Body, http::Request};
use busbar_chat::usage_log::{LogContext, UsageLogInfo};
use busbar_core::Usage;
use serde_json::{Value, json};

/// The webhook emitter is process-wide: the tests that arm it take turns.
static WEBHOOK_TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// A receiver that decodes every delivery into a channel, so tests assert on payloads without
/// sleeping (Go `webhookCapture`).
async fn webhook_capture() -> (String, tokio::sync::mpsc::Receiver<Value>) {
    let (payload_tx, payload_rx) = tokio::sync::mpsc::channel::<Value>(8);
    let receiver = Router::new().fallback(move |request: Request<Body>| {
        let payload_tx = payload_tx.clone();
        async move {
            let bytes = axum::body::to_bytes(request.into_body(), 1 << 20).await.unwrap_or_default();
            let payload: Value = serde_json::from_slice(&bytes).expect("webhook body is JSON");
            let _ = payload_tx.send(payload).await;
            axum::http::StatusCode::OK
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("webhook bind");
    let url = format!("http://{}", listener.local_addr().expect("webhook address"));
    tokio::spawn(async move { axum::serve(listener, receiver).await.expect("webhook receiver") });
    (url, payload_rx)
}

/// Arms the webhook on the repo's own settings row (the row the terminal gate reads) and points
/// the emitter's source at the same repo, the wiring the server boot performs.
fn arm_webhook(f: &common::Fixture, url: &str, usage: bool, error: bool) {
    f.raw_settings(&json!({"webhookEnabled": true, "webhookUrl": url, "webhookEvents": {"usage": usage, "quota": false, "error": error}}).to_string());
    busbar_auth::webhook::reset_for_test();
    let repo = f.repo.clone();
    busbar_auth::webhook::set_source(Arc::new(move || busbar_db::settings::get_settings(repo.db()).ok()));
}

async fn wait_payload(deliveries: &mut tokio::sync::mpsc::Receiver<Value>) -> Value {
    tokio::time::timeout(Duration::from_secs(3), deliveries.recv())
        .await
        .expect("no webhook delivery within 3s")
        .expect("webhook receiver closed")
}

async fn assert_silent(deliveries: &mut tokio::sync::mpsc::Receiver<Value>) {
    if let Ok(payload) = tokio::time::timeout(Duration::from_millis(100), deliveries.recv()).await {
        panic!("unexpected webhook delivery: {payload:?}");
    }
}

fn webhook_info() -> UsageLogInfo {
    UsageLogInfo {
        provider: "openai".into(),
        model: "gpt-test".into(),
        connection_id: "conn-1".into(),
        endpoint: "/v1/chat/completions".into(),
        ..UsageLogInfo::default()
    }
}

// go: internal/handlers/chat/usage_webhook_test.go::TestUsageWebhookFiresOnLogUsage
#[tokio::test]
async fn the_usage_webhook_fires_at_the_response_terminal_only_when_its_flag_is_on() {
    let _turn = WEBHOOK_TURN.lock().await;
    let (url, mut deliveries) = webhook_capture().await;
    let f = common::fixture();
    let usage = Usage { prompt_tokens: 7, completion_tokens: 3, ..Usage::default() };
    let served = |f: &common::Fixture| f.state.log_usage(&LogContext::default(), &webhook_info(), &usage, 42, br#"{"model":"gpt-test"}"#, "", 0);

    // Flag off: the completed request fires nothing.
    busbar_auth::webhook::reset_for_test();
    served(&f);
    assert_silent(&mut deliveries).await;

    // Flag on: the same shape fires one usage event with the aggregate numbers.
    arm_webhook(&f, &url, true, false);
    served(&f);
    let payload = wait_payload(&mut deliveries).await;
    assert_eq!((&payload["event"], &payload["name"]), (&json!("usage"), &json!("request_completed")));
    assert_eq!((&payload["provider"], &payload["model"]), (&json!("openai"), &json!("gpt-test")));
    assert_eq!((&payload["promptTokens"], &payload["completionTokens"], &payload["totalTokens"]), (&json!(7), &json!(3), &json!(10)));
    assert_eq!(payload["status"], "success");
    assert!(payload.get("messages").is_none(), "payload carries message content: {payload}");
    assert_silent(&mut deliveries).await;
    busbar_auth::webhook::reset_for_test();
}

// go: internal/handlers/chat/usage_webhook_test.go::TestErrorWebhookFiresOnLogFailure
#[tokio::test]
async fn the_error_webhook_fires_at_the_failure_terminal_with_the_status_the_client_saw() {
    let _turn = WEBHOOK_TURN.lock().await;
    let (url, mut deliveries) = webhook_capture().await;
    let f = common::fixture();
    arm_webhook(&f, &url, false, true);
    let failure = busbar_core::Error::Upstream { status: 502, body: r#"{"error":{"message":"boom"}}"#.into() };
    f.state.log_failure(&LogContext::default(), &webhook_info(), &Usage { prompt_tokens: 7, ..Usage::default() }, &failure, 42, br#"{"model":"gpt-test"}"#, "");
    let payload = wait_payload(&mut deliveries).await;
    assert_eq!((&payload["event"], &payload["name"]), (&json!("error"), &json!("request_failed")));
    assert_eq!(payload["statusCode"], 502);
    assert_eq!(payload["status"], "error");
    assert_eq!(payload["provider"], "openai");
    assert!(payload.get("messages").is_none(), "payload carries message content: {payload}");
    assert_silent(&mut deliveries).await;
    busbar_auth::webhook::reset_for_test();
}

