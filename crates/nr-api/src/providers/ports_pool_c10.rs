//! Go dashboard connection-model discovery tests (`provider_nodes_update_test.go`) on the probe-stub transport.

use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::{tests::test_state, validate_probe::stub::with_probe_stub};
use crate::{ApiState, providers};

fn seed(state: &ApiState, id: &str, provider: &str, auth_type: &str, name: &str, data: Value) {
    let Value::Object(data) = data else { unreachable!() };
    state
        .repo
        .create_provider_connection(id, provider, auth_type, name, Some(1), &data)
        .unwrap();
}

/// `GET /api/providers/{id}/models` through the dashboard router.
async fn fetch(state: &ApiState, id: &str) -> (StatusCode, Value) {
    let response = providers::dashboard_routes()
        .with_state(state.clone())
        .oneshot(
            Request::builder()
                .uri(format!("/api/providers/{id}/models"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

// go: internal/handlers/dashboard/provider_nodes_update_test.go::TestHandleGetConnectionModels_CompatibleProbe
#[tokio::test]
async fn compatible_node_models_come_from_its_own_models_url() {
    let (_file, state) = test_state();
    seed(
        &state,
        "conn-oc",
        "openai-compatible-chat-abc",
        "apikey",
        "K",
        json!({"apiKey":"sk-x","providerSpecificData":{"prefix":"acme","apiType":"chat","baseUrl":"http://upstream.example/v1"}}),
    );
    let guard = with_probe_stub(|_, _| Ok((200, br#"{"data":[{"id":"gpt-4o-mini"}]}"#.to_vec())));
    let (status, body) = fetch(&state, "conn-oc").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let models = body["models"].as_array().unwrap();
    assert!(models.len() == 1 && models[0]["id"] == "gpt-4o-mini", "unexpected models: {body}");
    let calls = guard.calls();
    assert_eq!(calls.len(), 1, "expected 1 probe");
    assert_eq!(calls[0].url, "http://upstream.example/v1/models");
    assert_eq!(calls[0].header("Authorization"), "Bearer sk-x");
}

// go: internal/handlers/dashboard/provider_nodes_update_test.go::TestHandleGetConnectionModels_NonCompatibleRejected
#[tokio::test]
async fn non_compatible_provider_models_request_is_rejected() {
    let (_file, state) = test_state();
    seed(&state, "conn-oa", "openai", "apikey", "K", json!({"apiKey":"sk-x"}));
    let (status, body) = fetch(&state, "conn-oa").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}

// go: internal/handlers/dashboard/provider_nodes_update_test.go::TestHandleGetConnectionModels_Antigravity
#[tokio::test]
async fn antigravity_models_keep_only_callable_chat_models() {
    let (_file, state) = test_state();
    seed(
        &state,
        "conn-ag-test",
        "antigravity",
        "oauth",
        "AG",
        json!({"accessToken":"ya29.fake","providerSpecificData":{"projectId":"ag-proj"}}),
    );
    let guard = with_probe_stub(|_, _| {
        Ok((
            200,
            br#"{"models":{
                "gemini-3.1-flash":{"displayName":"Gemini 3.1 Flash","supportsImages":true,"supportsThinking":true,"isInternal":false},
                "gemini-3-pro-image-preview":{"displayName":"Gemini 3 Pro Image","isInternal":false},
                "gemini-2.5-flash":{"displayName":"Gemini 2.5 Flash","isInternal":false},
                "chat_internal_1":{"displayName":"Internal Chat","isInternal":true}
            }}"#
            .to_vec(),
        ))
    });
    let (status, body) = fetch(&state, "conn-ag-test").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["provider"], "antigravity");
    // gemini-3.1-flash is the only callable chat model: the image model is a non-chat surface,
    // gemini-2.5-flash is retired and chat_internal_1 is an internal slot.
    let models = body["models"].as_array().unwrap();
    assert!(models.len() == 1 && models[0]["id"] == "gemini-3.1-flash", "unexpected models: {body}");
    let calls = guard.calls();
    assert_eq!(calls.len(), 1, "expected 1 probe call");
    assert!(calls[0].url.contains(":fetchAvailableModels"), "unexpected probe url {}", calls[0].url);
    assert_eq!(calls[0].header("Authorization"), "Bearer ya29.fake");
}

// go: internal/handlers/dashboard/provider_nodes_update_test.go::TestHandleGetConnectionModels_Claude
#[tokio::test]
async fn claude_oauth_models_are_listed_with_oauth_beta_header() {
    let (_file, state) = test_state();
    seed(&state, "conn-claude-test", "claude", "oauth", "Claude", json!({"accessToken":"sk-ant-oat-test"}));
    let guard = with_probe_stub(|_, _| {
        Ok((
            200,
            br#"{"data":[
                {"id":"claude-opus-5-5","display_name":"Claude Opus 5.5"},
                {"id":"claude-fable-5-2","display_name":"Claude Fable 5.2"}
            ]}"#
            .to_vec(),
        ))
    });
    let (status, body) = fetch(&state, "conn-claude-test").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["provider"], "claude");
    let models = body["models"].as_array().unwrap();
    assert!(
        models.len() == 2 && models[0]["id"] == "claude-opus-5-5" && models[0]["name"] == "Claude Opus 5.5",
        "unexpected models: {body}"
    );
    let calls = guard.calls();
    assert_eq!(calls.len(), 1, "expected 1 probe call");
    assert!(calls[0].url.contains("api.anthropic.com/v1/models?limit=1000"), "unexpected probe url {}", calls[0].url);
    assert_eq!(calls[0].header("Authorization"), "Bearer sk-ant-oat-test");
    assert_eq!(calls[0].header("Anthropic-Beta"), "oauth-2025-04-20");
}

// go: internal/handlers/dashboard/provider_nodes_update_test.go::TestHandleGetConnectionModels_Anthropic
#[tokio::test]
async fn anthropic_api_key_models_are_listed_with_x_api_key() {
    let (_file, state) = test_state();
    seed(&state, "conn-anthropic-test", "anthropic", "apikey", "Anthropic", json!({"apiKey":"sk-ant-api-test"}));
    let guard = with_probe_stub(|_, _| {
        Ok((
            200,
            br#"{"data":[{"id":"claude-sonnet-4-20250514","display_name":"Claude Sonnet 4"}]}"#.to_vec(),
        ))
    });
    let (status, body) = fetch(&state, "conn-anthropic-test").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["provider"], "anthropic");
    let models = body["models"].as_array().unwrap();
    assert!(
        models.len() == 1 && models[0]["id"] == "claude-sonnet-4-20250514" && models[0]["name"] == "Claude Sonnet 4",
        "unexpected models: {body}"
    );
    let calls = guard.calls();
    assert_eq!(calls.len(), 1, "expected 1 probe call");
    assert!(calls[0].url.contains("api.anthropic.com/v1/models"), "unexpected probe url {}", calls[0].url);
    assert_eq!(calls[0].header("x-api-key"), "sk-ant-api-test");
}
