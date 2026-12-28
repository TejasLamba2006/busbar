//! Go `quota_inactive_guard_test.go`: the quota endpoints refuse a turned-off connection before any upstream call.

use std::time::Duration;

use axum::http::StatusCode;
use busbar_chat::codexquota::Endpoints as CodexEndpoints;
use serde_json::{Value, json};

use super::{
    live::{
        Endpoints,
        testutil::{Mock, Reply, serve},
    },
    reset_credits::{consume_codex, list_claude},
    test_support::{body_json, read_usage, runtime, seed, state},
};

const CEDAR: &str = r#"{"cedar_ember":{"eligible":true,"grants":[]},"credits":[],"available_count":0}"#;

fn claude_data(token: &str, org: &str) -> Value {
    json!({"accessToken": token, "providerSpecificData": {"organizationUuid": org}})
}

fn codex_data(token: &str, account: &str) -> Value {
    json!({"accessToken": token, "providerSpecificData": {"chatgptAccountId": account}})
}

fn endpoints(mock: &Mock) -> Endpoints {
    let mut endpoints = Endpoints::default();
    endpoints.claude.usage = mock.url.clone();
    endpoints.claude.profile = format!("{}/api/oauth/profile", mock.url);
    endpoints.codex = CodexEndpoints {
        reset_credits: format!("{}/credits", mock.url),
        consume_reset_credits: format!("{}/credits/consume", mock.url),
        ..CodexEndpoints::default()
    };
    endpoints
}

// go: internal/handlers/dashboard/quota_inactive_guard_test.go::TestQuotaEndpointsRefuseInactiveConnections
#[tokio::test]
async fn quota_endpoints_refuse_inactive_connections_before_any_upstream_call() {
    let (_dir, state) = state();
    let mock = serve(|_| Reply::json(CEDAR)).await;
    let rt = runtime(endpoints(&mock), Duration::ZERO);
    seed(&state, "claude-off", "claude", "oauth", &claude_data("tok-1", "org-123"));
    seed(&state, "codex-off", "codex", "oauth", &codex_data("tok-2", "acct-1"));
    state.repo.set_connection_active("claude-off", false).unwrap();
    state.repo.set_connection_active("codex-off", false).unwrap();

    // claude reset credits list refuses an inactive connection
    let (status, body) = body_json(list_claude(&state, &rt, "claude-off").await).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.to_string().contains("turned off"), "body = {body}, want a turned-off refusal");
    assert_eq!(mock.calls().len(), 0, "upstream was called for an inactive connection");

    // codex reset consume refuses an inactive connection
    let (status, body) =
        body_json(consume_codex(&state, &rt, "codex-off", Some(br#"{"selectionToken":"c1"}"#)).await).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.to_string().contains("turned off"), "body = {body}, want a turned-off refusal");
    assert_eq!(mock.calls().len(), 0, "upstream was called for an inactive connection");

    // per-connection usage refuses an inactive connection
    let (status, body) = read_usage(&state, &rt, "claude-off").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.to_string().contains("turned off"), "body = {body}, want a turned-off refusal");
    assert_eq!(mock.calls().len(), 0, "upstream was called for an inactive connection");
}

// go: internal/handlers/dashboard/quota_inactive_guard_test.go::TestQuotaEndpointsAnswerForActiveConnections
#[tokio::test]
async fn quota_endpoints_answer_for_active_connections() {
    let (_dir, state) = state();
    let mock = serve(|_| Reply::json(CEDAR)).await;
    let rt = runtime(endpoints(&mock), Duration::ZERO);
    seed(&state, "claude-on", "claude", "oauth", &claude_data("tok-1", "org-123"));

    let (status, body) = body_json(list_claude(&state, &rt, "claude-on").await).await;
    assert_eq!(status, StatusCode::OK, "active connection list: {body}");
    let (status, body) = read_usage(&state, &rt, "claude-on").await;
    assert_eq!(status, StatusCode::OK, "active connection usage: {body}");
}
