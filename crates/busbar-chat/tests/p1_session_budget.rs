mod common;

use axum::Extension;
use axum::http::{Request, StatusCode};
use common::{Reply, fixture, spawn_mock};
use busbar_auth::AuthenticatedApiKey;
use busbar_db::repo::CreateApiKeyParams;
use serde_json::{Value, json};
use std::time::Duration;
use tower::ServiceExt;

fn authenticated_app(f: &common::Fixture, raw: &str) -> axum::Router {
    let key = f
        .repo
        .get_api_key_by_key(raw)
        .expect("key lookup")
        .expect("key exists");
    f.app().layer(Extension(AuthenticatedApiKey(key)))
}

async fn call(app: &axum::Router, session: &str, body: Value) -> (StatusCode, String) {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/chat/completions")
                .header("content-type", "application/json")
                .header("x-session-id", session)
                .body(axum::body::Body::from(body.to_string()))
                .expect("request"),
        )
        .await
        .expect("route");
    let (parts, body) = response.into_parts();
    let bytes = axum::body::to_bytes(body, 1 << 20).await.expect("body");
    (parts.status, String::from_utf8_lossy(&bytes).into_owned())
}

fn insert_key(f: &common::Fixture, id: &str, raw: &str) {
    f.repo
        .create_api_key(CreateApiKeyParams {
            id: id.into(),
            key: raw.into(),
            name: Some(id.into()),
            machine_id: None,
            key_display: None,
            token_quota: 0,
            context_limit: 0,
        })
        .expect("insert API key");
}

// go: internal/handlers/chat/session_budget_test.go::TestSessionGateRefusesAtIterationCap
#[tokio::test]
async fn session_iteration_limit_refuses_before_second_dispatch() {
    let upstream = spawn_mock(|_, _| Reply::ok("served")).await;
    let f = fixture();
    f.upstream_conn("openai", "p1-session-iteration", 0, &upstream.url);
    insert_key(&f, "p1-iteration-key", "sk-p1-iteration-key");
    f.exec(
        "UPDATE apiKeys SET maxIterations = 1 WHERE id = ?",
        vec!["p1-iteration-key".into()],
    );
    let app = authenticated_app(&f, "sk-p1-iteration-key");
    let request = json!({"model":"openai/gpt-4o","messages":[{"role":"user","content":"hello"}]});

    let (first, body) = call(&app, "p1-iteration-session", request.clone()).await;
    assert_eq!(first, StatusCode::OK, "{body}");
    let (second, body) = call(&app, "p1-iteration-session", request).await;
    assert_eq!(second, StatusCode::TOO_MANY_REQUESTS, "{body}");
    assert!(body.contains("insufficient_quota"), "{body}");
    assert_eq!(upstream.hits(), 1);
}

// go: internal/handlers/chat/session_budget_test.go::TestSessionGateInertWithoutCaps
#[tokio::test]
async fn session_budget_without_session_or_caps_stays_inert() {
    let upstream = spawn_mock(|_, _| Reply::ok("served")).await;
    let f = fixture();
    f.upstream_conn("openai", "p1-session-inert", 0, &upstream.url);
    insert_key(&f, "p1-inert-key", "sk-p1-inert-key");
    f.raw_settings(r#"{}"#);
    let app = authenticated_app(&f, "sk-p1-inert-key");
    let request = json!({"model":"openai/gpt-4o","messages":[{"role":"user","content":"hello"}]});
    let (status, body) = call(&app, "", request).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(upstream.hits(), 1);
}

// go: internal/handlers/chat/session_budget_test.go::TestSessionIDFromBodyMetadata
#[tokio::test]
async fn metadata_session_id_enforces_the_same_iteration_limit_as_header() {
    let upstream = spawn_mock(|_, _| Reply::ok("served")).await;
    let f = fixture();
    f.upstream_conn("openai", "p1-session-body", 0, &upstream.url);
    insert_key(&f, "p1-body-key", "sk-p1-body-key");
    f.exec(
        "UPDATE apiKeys SET maxIterations = 1 WHERE id = ?",
        vec!["p1-body-key".into()],
    );
    let app = authenticated_app(&f, "sk-p1-body-key");
    let request = json!({"model":"openai/gpt-4o","metadata":{"session_id":"p1-body-session"},"messages":[{"role":"user","content":"hello"}]});
    let (first, body) = call(&app, "", request.clone()).await;
    assert_eq!(first, StatusCode::OK, "{body}");
    let (second, body) = call(&app, "", request).await;
    assert_eq!(second, StatusCode::TOO_MANY_REQUESTS, "{body}");
    assert_eq!(upstream.hits(), 1);
}

// go: internal/handlers/chat/session_budget_test.go::TestSessionGateRequiresSessionID
#[tokio::test]
async fn key_can_require_session_identity() {
    let upstream = spawn_mock(|_, _| Reply::ok("unexpected")).await;
    let f = fixture();
    f.upstream_conn("openai", "p1-session-required", 0, &upstream.url);
    insert_key(&f, "p1-required-key", "sk-p1-required-key");
    f.exec(
        "UPDATE apiKeys SET requireSessionID = 1 WHERE id = ?",
        vec!["p1-required-key".into()],
    );
    let app = authenticated_app(&f, "sk-p1-required-key");
    let (status, body) = call(&app, "", json!({"model":"openai/gpt-4o","messages":[]})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(upstream.hits(), 0);
}

// go: internal/handlers/chat/session_budget_test.go::TestLogUsageChargesSessionBudget
#[tokio::test]
async fn successful_turn_charges_session_budget_for_next_request() {
    let upstream = spawn_mock(|_, _| Reply::json(200, r#"{"id":"c","object":"chat.completion","model":"gpt-4o","choices":[{"index":0,"message":{"role":"assistant","content":"served"},"finish_reason":"stop"}],"usage":{"prompt_tokens":1000,"completion_tokens":500}}"#)).await;
    let f = fixture();
    f.upstream_conn("openai", "p1-session-cost", 0, &upstream.url);
    insert_key(&f, "p1-cost-key", "sk-p1-cost-key");
    f.exec(
        "UPDATE apiKeys SET maxBudgetPerSession = 1 WHERE id = ?",
        vec!["p1-cost-key".into()],
    );
    let app = authenticated_app(&f, "sk-p1-cost-key");
    let request = json!({"model":"openai/gpt-4o","messages":[{"role":"user","content":"hello"}]});
    let (first, body) = call(&app, "p1-cost-session", request.clone()).await;
    assert_eq!(first, StatusCode::OK, "{body}");
    assert!(
        f.state.usage_writer.flush(Duration::from_secs(5)),
        "usage writer did not drain"
    );
    let (second, body) = call(&app, "p1-cost-session", request).await;
    assert_eq!(second, StatusCode::PAYMENT_REQUIRED, "{body}");
    assert_eq!(upstream.hits(), 1);
}
