use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::{
    tests::test_state,
    validate_probe::stub::{static_probe_stub, with_probe_stub},
};
use crate::{ApiState, providers};

fn create_connection(
    state: &ApiState,
    id: &str,
    provider: &str,
    auth: &str,
    name: &str,
    data: Value,
) {
    let data = data.as_object().cloned().unwrap();
    state
        .repo
        .create_provider_connection(id, provider, auth, name, None, &data)
        .unwrap();
}

pub(super) async fn post_test(state: &ApiState, id: &str, body: &str) -> (StatusCode, Value) {
    let response = providers::dashboard_routes()
        .with_state(state.clone())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/providers/{id}/test"))
                .body(Body::from(body.to_owned()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let payload =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap())
            .unwrap_or(Value::Null);
    (status, payload)
}

fn stored(state: &ApiState, id: &str) -> Value {
    let row = state
        .repo
        .get_provider_connection_by_id(id)
        .unwrap()
        .unwrap();
    serde_json::from_str(&row.data).unwrap()
}

// go: internal/handlers/dashboard/connection_probe_test.go::TestTestConnection_OpenAICompatibleNode
#[tokio::test]
async fn test_connection_openai_compatible_node() {
    let (_file, state) = test_state();
    let id = "openai-compatible-chat-probe1";
    create_connection(
        &state,
        id,
        id,
        "apikey",
        "Node",
        json!({"apiKey":"sk-live","providerSpecificData":{"baseUrl":"https://node.example.com/v1"}}),
    );
    let guard = with_probe_stub(|_, _| Ok((200, br#"{"data":[]}"#.to_vec())));
    let (status, body) = post_test(&state, id, "").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["valid"], true, "{body}");
    let calls = guard.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].url, "https://node.example.com/v1/models");
    assert_eq!(stored(&state, id)["testStatus"], "active");
}

// go: internal/handlers/dashboard/connection_probe_test.go::TestTestConnection_OpenAICompatibleNodeRejectsBadKey
#[tokio::test]
async fn test_connection_openai_compatible_node_rejects_bad_key() {
    let (_file, state) = test_state();
    let id = "openai-compatible-chat-probe2";
    create_connection(
        &state,
        id,
        id,
        "apikey",
        "Node",
        json!({"apiKey":"sk-bad","providerSpecificData":{"baseUrl":"https://node.example.com/v1/"}}),
    );
    let _guard = static_probe_stub(&[401]);
    let (status, body) = post_test(&state, id, "").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["valid"], false);
    assert_eq!(body["error"], "Invalid API key or base URL");
    let data = stored(&state, id);
    assert_eq!(data["testStatus"], "error");
    assert_eq!(data["lastError"], "Invalid API key or base URL");
    assert!(
        !data["lastErrorAt"].is_null(),
        "lastErrorAt must be set on failure"
    );
}

// go: internal/handlers/dashboard/connection_probe_test.go::TestTestConnection_AnthropicCompatibleNode
#[tokio::test]
async fn test_connection_anthropic_compatible_node() {
    let (_file, state) = test_state();
    let id = "anthropic-compatible-chat-probe3";
    create_connection(
        &state,
        id,
        id,
        "apikey",
        "Node",
        json!({"apiKey":"sk-ant","providerSpecificData":{"baseUrl":"https://node.example.com/v1/messages"}}),
    );
    let guard = static_probe_stub(&[400]);
    let (_, body) = post_test(&state, id, "").await;
    // 400 still proves the key was accepted.
    assert_eq!(body["valid"], true, "{body}");
    let calls = guard.calls();
    assert_eq!(calls[0].url, "https://node.example.com/v1/messages");
    assert!(
        calls[0].body.contains("claude-haiku-4-5-20251001"),
        "{}",
        calls[0].body
    );
    drop(guard);

    let _guard = static_probe_stub(&[401]);
    let (_, body) = post_test(&state, id, "").await;
    assert_eq!(body["valid"], false);
    assert_eq!(body["error"], "Invalid API key or base URL");
}

// go: internal/handlers/dashboard/connection_probe_test.go::TestTestConnection_CompatibleNodeFromNodeRow
#[tokio::test]
async fn test_connection_compatible_node_from_node_row() {
    let (_file, state) = test_state();
    let node_id = "openai-compatible-chat-node9";
    let node = json!({"prefix":"n9","baseUrl":"https://from-node.example.com/v1"});
    state
        .repo
        .create_provider_node(
            node_id,
            Some("openai-compatible"),
            Some("Node 9"),
            node.as_object().unwrap(),
        )
        .unwrap();
    create_connection(
        &state,
        node_id,
        node_id,
        "apikey",
        "Node Key",
        json!({"apiKey":"sk-live"}),
    );
    let guard = static_probe_stub(&[200]);
    let (_, body) = post_test(&state, node_id, "").await;
    assert_eq!(body["valid"], true, "{body}");
    assert_eq!(
        guard.calls()[0].url,
        "https://from-node.example.com/v1/models"
    );
}

// go: internal/handlers/dashboard/connection_probe_test.go::TestTestConnection_APIKeyProviderReusesKeyProbe
#[tokio::test]
async fn test_connection_api_key_provider_reuses_key_probe() {
    let (_file, state) = test_state();
    create_connection(
        &state,
        "conn-openai",
        "openai",
        "apikey",
        "OpenAI",
        json!({"apiKey":"sk-test"}),
    );
    let guard = static_probe_stub(&[401]);
    let (_, body) = post_test(&state, "conn-openai", "").await;
    assert_eq!(body["valid"], false);
    assert_eq!(body["error"], "Invalid API key");
    drop(guard);

    let _guard = static_probe_stub(&[200]);
    let (_, body) = post_test(&state, "conn-openai", "").await;
    assert_eq!(body["valid"], true, "{body}");
    assert!(stored(&state, "conn-openai")["lastError"].is_null());
}

// go: internal/handlers/dashboard/connection_probe_test.go::TestTestConnection_OAuthTokenExists
#[tokio::test]
async fn test_connection_oauth_token_exists() {
    let (_file, state) = test_state();
    create_connection(
        &state,
        "conn-cursor",
        "cursor",
        "oauth",
        "Cursor",
        json!({"accessToken":"cursor-token"}),
    );
    let (_, body) = post_test(&state, "conn-cursor", "").await;
    assert_eq!(body["valid"], true, "{body}");
}

// go: internal/handlers/dashboard/connection_probe_test.go::TestTestConnection_OAuthExpiredWithoutRefreshToken
#[tokio::test]
async fn test_connection_oauth_expired_without_refresh_token() {
    let (_file, state) = test_state();
    let expired = (chrono::Utc::now() - chrono::Duration::hours(2))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    create_connection(
        &state,
        "conn-claude",
        "claude",
        "oauth",
        "Claude",
        json!({"accessToken":"old","expiresAt":expired}),
    );
    let (_, body) = post_test(&state, "conn-claude", "").await;
    assert_eq!(body["valid"], false);
    assert_eq!(body["error"], "Token expired");
}

// go: internal/handlers/dashboard/connection_probe_test.go::TestTestConnection_ProxyPrecheckFailure
#[tokio::test]
async fn test_connection_proxy_precheck_failure() {
    let (_file, state) = test_state();
    // Unreachable local proxy: the pre-check must fail before any provider call.
    create_connection(
        &state,
        "conn-proxy",
        "openai-compatible-chat-proxy",
        "apikey",
        "Node",
        json!({"apiKey":"sk-live","connectionProxyEnabled":true,"connectionProxyUrl":"http://127.0.0.1:1","providerSpecificData":{"baseUrl":"https://node.example.com/v1"}}),
    );
    let guard = static_probe_stub(&[200]);
    let (_, body) = post_test(&state, "conn-proxy", "").await;
    assert_eq!(body["valid"], false, "{body}");
    assert!(
        guard.calls().is_empty(),
        "provider must not be probed when the proxy pre-check fails"
    );
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .starts_with("Proxy test failed"),
        "{body}"
    );
    assert_eq!(stored(&state, "conn-proxy")["testStatus"], "error");
}

// go: internal/handlers/dashboard/connection_probe_test.go::TestProbeProviderErrorMessage
#[test]
fn probe_provider_error_message() {
    use super::vendor_validate::provider_error_message;
    for (body, want) in [
        (
            r#"{"error":{"message":"quota exceeded"}}"#,
            "quota exceeded",
        ),
        (r#"{"message":"boom"}"#, "boom"),
        (r#"{"error":"bad"}"#, "bad"),
        ("oops", "oops"),
        ("", "fallback"),
    ] {
        assert_eq!(
            provider_error_message(body.as_bytes(), "fallback"),
            want,
            "{body}"
        );
    }
}

// go: internal/handlers/dashboard/connection_probe_test.go::TestHandleTestConnectionReadsRequestBody
#[tokio::test]
async fn handle_test_connection_reads_request_body() {
    let (_file, state) = test_state();
    create_connection(
        &state,
        "conn-cursor2",
        "cursor",
        "oauth",
        "Cursor",
        json!({"accessToken":"tok"}),
    );
    let (status, body) = post_test(&state, "conn-cursor2", "{}").await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

// go: internal/handlers/dashboard/connection_probe_test.go::TestTestConnection_OpencodeQuotaLimit
#[tokio::test]
async fn test_connection_opencode_quota_limit() {
    let (_file, state) = test_state();
    create_connection(
        &state,
        "conn-opencode-test",
        "opencode",
        "apikey",
        "OpenCode Free",
        json!({"defaultModel":"deepseek-v4.1-flash-free"}),
    );
    let message = "Free usage limit reached. Free models work in OpenCode";
    let body = json!({"error":{"message":message,"type":"FreeUsageLimitError"}})
        .to_string()
        .into_bytes();
    let _guard = with_probe_stub(move |_, _| Ok((429, body.clone())));
    let (status, out) = post_test(&state, "conn-opencode-test", "").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(out["valid"], false);
    assert_eq!(out["error"], message);
}
