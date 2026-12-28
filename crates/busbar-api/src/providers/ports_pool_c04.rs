//! Go dashboard connection-model catalogue tests that run on the probe-stub transport.

use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use serde::Serialize;
use serde_json::{Map, Value, json};
use tower::ServiceExt;

use super::{
    models_list::with_model_capabilities, tests::test_state, validate_probe::stub::with_probe_stub,
};
use crate::{ApiState, providers};

fn seed(state: &ApiState, id: &str, provider: &str, auth_type: &str, data: Value) {
    let Value::Object(data) = data else { unreachable!() };
    state
        .repo
        .create_provider_connection(id, provider, auth_type, "Seed", None, &data)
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

fn model<'a>(body: &'a Value, id: &str) -> &'a Value {
    body["models"]
        .as_array()
        .and_then(|models| models.iter().find(|model| model["id"] == id))
        .unwrap_or_else(|| panic!("model {id:?} missing from catalogue: {body}"))
}

#[derive(Serialize)]
struct TypedRow {
    id: &'static str,
    name: &'static str,
}

// go: internal/handlers/dashboard/connection_models_caps_test.go::TestWithModelCapabilities_EnrichesEveryInputShape
#[test]
fn with_model_capabilities_enriches_every_input_shape() {
    // typed rows go through their serde names
    let got = with_model_capabilities("zed", &[TypedRow { id: "claude-sonnet-5-5", name: "Sonnet" }]);
    assert_eq!(got.len(), 1);
    assert_eq!(got[0]["name"], "Sonnet");
    assert!(!got[0]["contextLength"].is_null(), "contextLength missing: {}", got[0]);

    // a decoded feed keeps its own stated values
    let got = with_model_capabilities(
        "zed",
        &[json!({"id":"claude-sonnet-5-5","contextLength":42,"isVL":false})],
    );
    assert_eq!(got[0]["contextLength"], 42, "the feed's window wins");
    assert_eq!(got[0]["isVL"], false, "the feed's flag wins");

    // slug and model name the id when id is absent
    let rows: Vec<Map<String, Value>> = vec![
        serde_json::from_value(json!({"slug":"moonshotai/Kimi-K2.7-Code"})).unwrap(),
        serde_json::from_value(json!({"model":"deepseek/deepseek-v4-pro"})).unwrap(),
    ];
    let got = with_model_capabilities("commandcode", &rows);
    assert_eq!(got.len(), 2);
    assert!(
        got[0]["isReasoning"] == true && got[1]["isReasoning"] == true,
        "reasoning flag not resolved from slug/model: {got:?}"
    );

    // an entry with no id is dropped
    let got = with_model_capabilities("claude", &[json!({"name":"nameless"})]);
    assert!(got.is_empty(), "expected the id-less entry to be dropped, got {got:?}");
}

// go: internal/handlers/dashboard/connection_models_caps_test.go::TestHandleGetConnectionModels_ClaudeCarriesCapabilities
#[tokio::test]
async fn claude_catalogue_carries_capabilities() {
    let (_file, state) = test_state();
    seed(&state, "c04-claude-caps", "claude", "oauth", json!({"accessToken":"sk-ant-oat-caps"}));
    let _guard = with_probe_stub(|_, _| {
        Ok((
            200,
            br#"{"data":[
                {"id":"claude-sonnet-5-5","display_name":"Claude Sonnet 5.5"},
                {"id":"claude-fable-5-2","display_name":"Claude Fable 5.2"}
            ]}"#
            .to_vec(),
        ))
    });
    let (status, body) = fetch(&state, "c04-claude-caps").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let sonnet = model(&body, "claude-sonnet-5-5");
    assert_eq!(sonnet["isReasoning"], true, "{sonnet}");
    assert!(sonnet["contextLength"].as_u64().is_some_and(|window| window > 0), "{sonnet}");
}

// go: internal/handlers/dashboard/connection_models_caps_test.go::TestHandleGetConnectionModels_CommandCodeCarriesCapabilities
#[tokio::test]
async fn command_code_catalogue_carries_capabilities() {
    let (_file, state) = test_state();
    seed(&state, "c04-commandcode-caps", "commandcode", "apikey", json!({"apiKey":"user_test"}));
    let guard = with_probe_stub(|_, _| {
        Ok((200, br#"{"data":[{"id":"moonshotai/Kimi-K2.7-Code","name":"Kimi K2.7 Code"}]}"#.to_vec()))
    });
    let (status, body) = fetch(&state, "c04-commandcode-caps").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(guard.calls()[0].url, "https://api.commandcode.ai/provider/v1/models");
    let kimi = model(&body, "moonshotai/Kimi-K2.7-Code");
    assert_eq!(kimi["contextLength"], 1_000_000, "CommandCode's declared window: {kimi}");
    assert_eq!(kimi["isVL"], true, "{kimi}");
    assert!(
        kimi["thinking_levels"].as_array().is_some_and(|levels| !levels.is_empty()),
        "thinking_levels missing for a reasoning model: {kimi}"
    );
}

// go: internal/handlers/dashboard/connection_models_caps_test.go::TestHandleGetConnectionModels_MiniMaxLiveCatalog
#[tokio::test]
async fn minimax_live_catalogue_merges_over_static() {
    let (_file, state) = test_state();
    seed(&state, "c04-minimax-caps", "minimax", "apikey", json!({"apiKey":"sk-minimax-caps"}));
    let guard = with_probe_stub(|_, call| match call.url.as_str() {
        "https://api.minimax.io/v1/models" => Ok((
            200,
            br#"{"data":[
                {"id":"MiniMax-LiveOnly","context_length":1000000,"max_output_tokens":524288},
                {"id":"MiniMax-M4"}
            ]}"#
            .to_vec(),
        )),
        "https://api.minimax.io/anthropic/v1/models" => Ok((
            200,
            br#"{"data":[{"id":"MiniMax-M3.1-Flash","display_name":"M3.1 Flash"}]}"#.to_vec(),
        )),
        other => Ok((404, format!("unexpected url {other}").into_bytes())),
    });
    let (status, body) = fetch(&state, "c04-minimax-caps").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let calls = guard.calls();
    assert_eq!(calls.len(), 2, "{calls:?}");
    for call in &calls {
        match call.url.as_str() {
            "https://api.minimax.io/v1/models" => {
                assert_eq!(call.header("Authorization"), "Bearer sk-minimax-caps");
            }
            "https://api.minimax.io/anthropic/v1/models" => {
                assert_eq!(call.header("x-api-key"), "sk-minimax-caps");
                assert_eq!(call.header("anthropic-version"), "2023-06-01");
            }
            other => panic!("unexpected url {other}"),
        }
    }
    let live = model(&body, "MiniMax-LiveOnly");
    assert_eq!(live["maxOutputTokens"], 524_288, "MiniMax's own output limit: {live}");
    assert_eq!(live["contextLength"], 1_000_000, "{live}");
    assert_eq!(model(&body, "MiniMax-M3.1-Flash")["name"], "M3.1 Flash", "the feed display_name wins");
    model(&body, "speech-2.8-hd"); // static non-chat entries survive the merge
    assert_eq!(model(&body, "MiniMax-M4")["contextLength"], 1_000_000, "the static window");
    assert!(body.get("warning").is_none_or(Value::is_null), "no warning when a feed answered: {body}");
}

// go: internal/handlers/dashboard/connection_models_caps_test.go::TestHandleGetConnectionModels_MiniMaxStaticFallback
#[tokio::test]
async fn minimax_static_fallback_carries_warning() {
    let (_file, state) = test_state();
    seed(&state, "c04-minimax-down", "minimax", "apikey", json!({"apiKey":"sk-minimax-down"}));
    let _guard = with_probe_stub(|_, _| Ok((503, Vec::new())));
    let (status, body) = fetch(&state, "c04-minimax-down").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    model(&body, "MiniMax-M3.1-Flash");
    model(&body, "MiniMax-M4");
    assert!(
        body["warning"].as_str().is_some_and(|warning| !warning.is_empty()),
        "fallback must carry a warning: {body}"
    );
}

// go: internal/handlers/dashboard/connection_models_caps_test.go::TestWithModelCapabilities_MatchesModelCapsEndpoint
#[test]
fn with_model_capabilities_matches_model_caps_endpoint() {
    let (provider, id) = ("commandcode", "moonshotai/Kimi-K2.7-Code");
    let detail = busbar_providers::caps::get_capabilities_detail_for_model(provider, id);
    let got = with_model_capabilities(provider, &[json!({"id":id})]);
    assert_eq!(got.len(), 1);
    assert_eq!(got[0]["contextLength"], json!(detail.context_window));
    assert_eq!(got[0]["isVL"], json!(detail.vision));
    assert_eq!(got[0]["isReasoning"], json!(detail.reasoning));
}

// go: internal/handlers/dashboard/connection_models_error_test.go::TestConnectionModelsErrorClassification
#[tokio::test]
async fn connection_models_error_classification() {
    let cases = [
        ("i/o timeout", StatusCode::GATEWAY_TIMEOUT, "Request timeout"),
        ("context deadline exceeded", StatusCode::GATEWAY_TIMEOUT, "Request timeout"),
        ("connection refused", StatusCode::BAD_GATEWAY, "Connection refused"),
        ("lookup example.com: no such host", StatusCode::BAD_GATEWAY, "DNS lookup failed"),
    ];
    for (index, (probe_error, want_status, want_text)) in cases.into_iter().enumerate() {
        let (_file, state) = test_state();
        let id = format!("c04-error-class-{index}");
        seed(&state, &id, "antigravity", "oauth", json!({"accessToken":"tok"}));
        let _guard = with_probe_stub(move |_, _| Err(probe_error.to_owned()));
        let (status, body) = fetch(&state, &id).await;
        assert_eq!(status, want_status, "{probe_error}: {body}");
        assert!(body.to_string().contains(want_text), "{probe_error}: {body}");
    }
}

// go: internal/handlers/dashboard/connection_models_error_test.go::TestConnectionModels_ProviderRejectionIsNotSessionError
#[tokio::test]
async fn provider_rejection_is_not_a_session_error() {
    let cases = [
        ("upstream 401 becomes 502", json!({"accessToken":"ya29.expired"}), 401_u16, StatusCode::BAD_GATEWAY, "failed to fetch models: 401"),
        ("missing token guard", json!({}), 0, StatusCode::BAD_GATEWAY, "no valid token found"),
        ("other statuses mirror", json!({"accessToken":"ya29.expired"}), 429, StatusCode::TOO_MANY_REQUESTS, "failed to fetch models: 429"),
    ];
    for (index, (name, data, probe_status, want_code, want_text)) in cases.into_iter().enumerate() {
        let (_file, state) = test_state();
        let id = format!("c04-status-{index}");
        seed(&state, &id, "antigravity", "oauth", data);
        let _guard = with_probe_stub(move |_, _| Ok((probe_status, br#"{"error":{}}"#.to_vec())));
        let (status, body) = fetch(&state, &id).await;
        assert_ne!(status, StatusCode::UNAUTHORIZED, "{name}: 401 makes the SPA log the operator out: {body}");
        assert_eq!(status, want_code, "{name}: {body}");
        assert!(body.to_string().contains(want_text), "{name}: {body}");
    }
}

// go: internal/handlers/dashboard/connection_models_error_test.go::TestConnectionModels_Nous
#[tokio::test]
async fn nous_catalogue_is_routed_and_filtered() {
    let (_file, state) = test_state();
    seed(&state, "c04-nous-1", "nous", "apikey", json!({"apiKey":"test-key"}));
    let guard = with_probe_stub(|_, _| {
        Ok((
            200,
            br#"{"data":[{"id":"poolside/laguna-s-2.1:free","name":"Laguna S","context_length":262144,"architecture":{"output_modalities":["text"]}},{"id":"vendor/embedding","architecture":{"output_modalities":["embeddings"]}}]}"#.to_vec(),
        ))
    });
    let (status, body) = fetch(&state, "c04-nous-1").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(guard.calls().len(), 1);
    assert_eq!(guard.calls()[0].url, "https://inference-api.nousresearch.com/v1/models");
    assert_eq!((&body["provider"], &body["connectionId"]), (&json!("nous"), &json!("c04-nous-1")));
    let models = body["models"].as_array().unwrap();
    assert_eq!(models.len(), 1, "embeddings filtered: {body}");
    assert_eq!(models[0]["id"], "nous/poolside/laguna-s-2.1:free");
    assert_eq!(models[0]["upstreamModelId"], "poolside/laguna-s-2.1:free");
}

// go: internal/handlers/dashboard/connection_models_fingerprint_test.go::TestHandleGetConnectionModels_AntigravityCarriesClientFingerprint
#[tokio::test]
async fn antigravity_catalogue_carries_client_fingerprint() {
    let (_file, state) = test_state();
    seed(&state, "c04-agy-fingerprint", "antigravity", "oauth", json!({"accessToken":"***"}));
    let guard = with_probe_stub(|_, _| {
        Ok((200, br#"{"models":{"gemini-4-carbon":{"displayName":"Gemini 4 Carbon"}}}"#.to_vec()))
    });
    let (status, body) = fetch(&state, "c04-agy-fingerprint").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let calls = guard.calls();
    assert_eq!(calls.len(), 1, "expected 1 probe: {calls:?}");
    assert_eq!(calls[0].method, "POST");
    assert_eq!(calls[0].url, "https://daily-cloudcode-pa.googleapis.com/v1internal:fetchAvailableModels");
    assert_eq!(calls[0].header("X-Client-Name"), "antigravity");
    assert_eq!(
        calls[0].header("X-Client-Version"),
        busbar_providers::antigravity_profile::ANTIGRAVITY_CLI_VERSION
    );
}

// go: internal/handlers/dashboard/connection_models_url_test.go::TestHandleGetConnectionModels_UsesCompatibleNodeDerivation
#[tokio::test]
async fn compatible_node_models_url_is_derived_from_the_chat_route() {
    let cases = [
        ("bare host gains the v1 lane", "http://upstream.example", "http://upstream.example/v1/models"),
        ("vendor-prefixed version is not doubled", "http://upstream.example/api/v1", "http://upstream.example/api/v1/models"),
        ("full chat route is reduced to models", "http://upstream.example/v1/chat/completions", "http://upstream.example/v1/models"),
    ];
    for (index, (name, base_url, want_url)) in cases.into_iter().enumerate() {
        let (_file, state) = test_state();
        let node = json!({"prefix":"anyrouter","apiType":"chat","baseUrl":base_url});
        state
            .repo
            .create_provider_node(
                "openai-compatible-chat-anyrouter",
                Some("openai-compatible"),
                Some("AnyRouter"),
                node.as_object().unwrap(),
            )
            .unwrap();
        // The live catalogue cache is keyed by connection id, so each case gets its own.
        let id = format!("c04-anyrouter-{index}");
        seed(&state, &id, "openai-compatible-chat-anyrouter", "apikey", json!({"apiKey":"sk-x"}));
        let guard = with_probe_stub(|_, _| Ok((200, br#"{"data":[{"id":"anyrouter/auto"}]}"#.to_vec())));
        let (status, body) = fetch(&state, &id).await;
        assert_eq!(status, StatusCode::OK, "{name}: {body}");
        let calls = guard.calls();
        assert_eq!(calls.len(), 1, "{name}: expected 1 probe");
        assert_eq!(calls[0].url, want_url, "{name}");
        assert_eq!(calls[0].header("Authorization"), "Bearer sk-x", "{name}");
    }
}
