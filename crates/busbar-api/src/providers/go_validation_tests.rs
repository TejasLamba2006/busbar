use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use serde_json::{Value, json};
use sha2::Digest as _;
use tower::ServiceExt;

use super::{
    tests::test_state,
    validate_probe::stub::{Captured, Guard, static_probe_stub, with_probe_stub},
};
use crate::{ApiState, providers};

pub(super) async fn post_to(state: &ApiState, uri: &str, body: &str) -> (StatusCode, Value) {
    let response = providers::dashboard_routes()
        .with_state(state.clone())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(uri)
                .header("content-type", "application/json")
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

pub(super) async fn validate(body: &str) -> (StatusCode, Value) {
    let (_file, state) = test_state();
    post_to(&state, "/api/providers/validate", body).await
}

/// The message out of either error envelope (Go `errorMessage`).
pub(super) fn error_message(out: &Value) -> String {
    match &out["error"] {
        Value::String(text) => text.clone(),
        Value::Object(object) => object
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        _ => String::new(),
    }
}

// Wellflow lists its models to anyone, so a wrong key must not pass because the list answered.
#[tokio::test]
async fn wellflow_key_is_checked_with_a_chat_request() {
    let guard = with_probe_stub(|_, call| {
        let wrong = call.url.ends_with("/chat/completions") && call.header("authorization") != "Bearer wf_good";
        Ok((if wrong { 401 } else { 200 }, Vec::new()))
    });
    let (_, wrong) = validate(r#"{"provider":"wellflow","apiKey":"wf_bad"}"#).await;
    assert_eq!(wrong["valid"], false, "{wrong}");
    let (_, right) = validate(r#"{"provider":"wellflow","apiKey":"wf_good"}"#).await;
    assert_eq!(right["valid"], true, "{right}");
    assert!(find(&guard.calls(), 0).body.contains("deepseek-v4.1-flash-1017-free"));
}

fn find(calls: &[Captured], index: usize) -> &Captured {
    calls
        .get(index)
        .unwrap_or_else(|| panic!("probe {index} missing: {calls:?}"))
}

// go: internal/handlers/dashboard/connection_probe_test.go::TestTestConnection_UnknownProviderIsUnsupported
#[tokio::test]
async fn test_connection_unknown_provider_is_unsupported() {
    let (_file, state) = test_state();
    let connection = busbar_db::repo::Obj::from_iter([("apiKey".into(), json!("k"))]);
    state
        .repo
        .create_provider_connection(
            "conn-unknown",
            "totally-unknown",
            "apikey",
            "X",
            None,
            &connection,
        )
        .unwrap();
    let (status, payload) = post_to(&state, "/api/connections/conn-unknown/test", "").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(payload["valid"], false);
    assert_eq!(payload["error"], "Provider test not supported");
    let stored = state
        .repo
        .get_provider_connection_by_id("conn-unknown")
        .unwrap()
        .unwrap();
    let data: Value = serde_json::from_str(&stored.data).unwrap();
    assert_eq!(data["testStatus"], "active");
    assert!(data["lastError"].is_null());
}

// go: internal/handlers/dashboard/connection_probe_test.go::TestTestConnection_NotFound
#[tokio::test]
async fn test_connection_not_found() {
    let (_file, state) = test_state();
    let (status, payload) = post_to(&state, "/api/connections/missing-connection/test", "").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(payload["valid"], false);
    assert_eq!(payload["error"], "Connection not found");
}

// go: internal/handlers/dashboard/validate_test.go::TestHandleValidateProvider_RequiresProviderAndKey
#[tokio::test]
async fn handle_validate_provider_requires_provider_and_key() {
    let calls = static_probe_stub(&[200]);
    let (status, out) = validate("{}").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error_message(&out), "Provider and API key required");
    let (status, _) = validate(r#"{"provider":"clinepass"}"#).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(calls.calls().is_empty());
}

// go: internal/handlers/dashboard/validate_test.go::TestHandleValidateProvider_UnknownProviderIsUnsupported
#[tokio::test]
async fn handle_validate_provider_unknown_provider_is_unsupported() {
    let calls = static_probe_stub(&[200]);
    let (status, out) = validate(r#"{"provider":"no-such-provider","apiKey":"k"}"#).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error_message(&out), "Provider validation not supported");
    assert!(calls.calls().is_empty());
}

// go: internal/handlers/dashboard/validate_test.go::TestHandleValidateProvider_ClinepassProbesRegistryModelsEndpoint
#[tokio::test]
async fn handle_validate_provider_clinepass_probes_registry_models_endpoint() {
    let guard = with_probe_stub(|_, probe| {
        if probe.url.ends_with("/models") {
            Ok((200, br#"{"data":[{"id":"custom-model"}]}"#.to_vec()))
        } else {
            Ok((200, br#"{"choices":[{"message":{"content":"ok"}}]}"#.to_vec()))
        }
    });
    let (status, out) = validate(r#"{"provider":"clinepass","apiKey":"sk-test"}"#).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(out["valid"], true);
    assert_eq!(out["supported"], true);
    assert!(out["error"].is_null());
    let calls = guard.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].method, "GET");
    assert_eq!(calls[0].url, "https://api.cline.bot/api/v1/models");
    assert_eq!(calls[0].header("Authorization"), "Bearer sk-test");
    // API-key probes carry no identity User-Agent (the Busbar identity goes on OAuth probes).
    assert_eq!(calls[0].header("User-Agent"), "");
}

// go: internal/handlers/dashboard/validate_test.go::TestHandleValidateProvider_AliasResolvesToCanonicalProvider
#[tokio::test]
async fn handle_validate_provider_alias_resolves_to_canonical_provider() {
    let guard = static_probe_stub(&[200]);
    let (status, _) = validate(r#"{"provider":"cp","apiKey":"sk-test"}"#).await;
    assert_eq!(status, StatusCode::OK);
    let calls = guard.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].url, "https://api.cline.bot/api/v1/models");
}

// go: internal/handlers/dashboard/validate_test.go::TestHandleValidateProvider_InvalidKeyIsAValidResponse
#[tokio::test]
async fn handle_validate_provider_invalid_key_is_a_valid_response() {
    let _guard = static_probe_stub(&[401]);
    let (status, out) = validate(r#"{"provider":"clinepass","apiKey":"nope"}"#).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(out["valid"], false);
    assert_eq!(out["error"], "Invalid API key");
}

// go: internal/handlers/dashboard/validate_test.go::TestHandleValidateProvider_FallsBackToChatProbe
#[tokio::test]
async fn handle_validate_provider_falls_back_to_chat_probe() {
    let guard = static_probe_stub(&[404, 400]);
    let (status, out) = validate(r#"{"provider":"clinepass","apiKey":"sk-test"}"#).await;
    assert_eq!(status, StatusCode::OK);
    let calls = guard.calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].url, "https://api.cline.bot/api/v1/models");
    assert_eq!(calls[1].method, "POST");
    assert_eq!(
        calls[1].url,
        "https://api.cline.bot/api/v1/chat/completions"
    );
    assert!(calls[1].body.contains(r#""messages""#));
    // 400 means auth passed (model resolution error), so the key is accepted.
    assert_eq!(out["valid"], true, "{out}");
}

// go: internal/handlers/dashboard/validate_test.go::TestHandleValidateProvider_AnthropicStyleProbe
#[tokio::test]
async fn handle_validate_provider_anthropic_style_probe() {
    let guard = static_probe_stub(&[400]);
    let (status, out) = validate(r#"{"provider":"anthropic","apiKey":"sk-ant-test"}"#).await;
    assert_eq!(status, StatusCode::OK);
    let calls = guard.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].method, "POST");
    assert_eq!(calls[0].url, "https://api.anthropic.com/v1/messages");
    assert_eq!(calls[0].header("x-api-key"), "sk-ant-test");
    assert_eq!(calls[0].header("anthropic-version"), "2023-06-01");
    assert_eq!(out["valid"], true);
}

// go: internal/handlers/dashboard/validate_test.go::TestHandleValidateProvider_AzureRequiresProviderSpecificData
#[tokio::test]
async fn handle_validate_provider_azure_requires_provider_specific_data() {
    let (_file, state) = test_state();
    let guard = static_probe_stub(&[200]);
    let (status, out) = post_to(
        &state,
        "/api/providers/validate",
        r#"{"provider":"azure","apiKey":"az-key"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(out["valid"], false);
    assert_eq!(out["error"], "Invalid API key or Azure configuration");
    assert!(guard.calls().is_empty());

    let body = r#"{"provider":"azure","apiKey":"az-key","providerSpecificData":{"azureEndpoint":"https://my-res.openai.azure.com/","deployment":"gpt-4","apiVersion":"2024-10-01-preview","organization":"org-1"}}"#;
    let (status, out) = post_to(&state, "/api/providers/validate", body).await;
    assert_eq!(status, StatusCode::OK);
    let calls = guard.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].url,
        "https://my-res.openai.azure.com/openai/deployments/gpt-4/chat/completions?api-version=2024-10-01-preview"
    );
    assert_eq!(calls[0].header("api-key"), "az-key");
    assert_eq!(calls[0].header("OpenAI-Organization"), "org-1");
    assert_eq!(out["valid"], true);
}

// go: internal/handlers/dashboard/validate_test.go::TestHandleValidateProvider_CloudflareRequiresAccountID
#[tokio::test]
async fn handle_validate_provider_cloudflare_requires_account_id() {
    let (_file, state) = test_state();
    let guard = static_probe_stub(&[200]);
    let (status, out) = post_to(
        &state,
        "/api/providers/validate",
        r#"{"provider":"cloudflare-ai","apiKey":"cf-token"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(out["valid"], false);
    assert_eq!(out["error"], "Missing Account ID");
    assert!(guard.calls().is_empty());

    let (status, out) = post_to(
        &state,
        "/api/providers/validate",
        r#"{"provider":"cloudflare-ai","apiKey":"cf-token","providerSpecificData":{"accountId":"acc123"}}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let calls = guard.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].url,
        "https://api.cloudflare.com/client/v4/accounts/acc123/ai/v1/chat/completions"
    );
    assert_eq!(out["valid"], true);
}

// go: internal/handlers/dashboard/validate_test.go::TestHandleValidateProvider_OllamaLocalUsesHostFromProviderData
#[tokio::test]
async fn handle_validate_provider_ollama_local_uses_host_from_provider_data() {
    let guard = static_probe_stub(&[200]);
    let (status, out) = validate(
        r#"{"provider":"ollama-local","apiKey":"","providerSpecificData":{"baseUrl":"http://192.168.1.10:11434/"}}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let calls = guard.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].url, "http://192.168.1.10:11434/api/tags");
    assert_eq!(calls[0].header("Authorization"), "");
    assert_eq!(out["valid"], true);
}

// go: internal/handlers/dashboard/validate_test.go::TestHandleValidateProvider_XiaomiTokenplanRegion
#[tokio::test]
async fn handle_validate_provider_xiaomi_tokenplan_region() {
    let (_file, state) = test_state();
    let guard = static_probe_stub(&[403]);
    let (status, out) = post_to(
        &state,
        "/api/providers/validate",
        r#"{"provider":"xiaomi-tokenplan","apiKey":"tp-1","providerSpecificData":{"region":"cn"}}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let calls = guard.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].url,
        "https://token-plan-cn.xiaomimimo.com/v1/models"
    );
    // 403 means the key is valid but lacks list permission: only 401 is fatal.
    assert_eq!(out["valid"], true);
    drop(guard);

    let _guard = static_probe_stub(&[401]);
    let (_, out) = post_to(
        &state,
        "/api/providers/validate",
        r#"{"provider":"xiaomi-tokenplan","apiKey":"tp-1"}"#,
    )
    .await;
    assert_eq!(out["valid"], false);
}

// go: internal/handlers/dashboard/validate_test.go::TestHandleValidateProvider_NoAuthProviderSkipsProbe
#[tokio::test]
async fn handle_validate_provider_no_auth_provider_skips_probe() {
    let guard = static_probe_stub(&[500]);
    let (status, out) = validate(r#"{"provider":"comfyui","apiKey":""}"#).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(out["valid"], true);
    assert_eq!(out["supported"], true);
    assert!(out["error"].is_null());
    assert!(guard.calls().is_empty());
}

// go: internal/handlers/dashboard/validate_test.go::TestHandleValidateProvider_ProbeFailureIsReportedAsInvalid
#[tokio::test]
async fn handle_validate_provider_probe_failure_is_reported_as_invalid() {
    let _guard = with_probe_stub(|_, _| Err("context deadline exceeded".to_owned()));
    let (status, out) = validate(r#"{"provider":"clinepass","apiKey":"sk-test"}"#).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(out["valid"], false);
    assert!(out["error"].as_str().unwrap().contains("deadline exceeded"));
}

// go: internal/handlers/dashboard/validate_test.go::TestHandleValidateProvider_GrokWebCookieProbe
#[tokio::test]
async fn handle_validate_provider_grok_web_cookie_probe() {
    use base64::Engine as _;
    let guard = static_probe_stub(&[200]);
    let (status, out) = validate(r#"{"provider":"grok-web","apiKey":"sso=sso-token-1"}"#).await;
    assert_eq!(status, StatusCode::OK);
    let calls = guard.calls();
    assert_eq!(calls.len(), 1);
    let probe = &calls[0];
    assert_eq!(probe.method, "POST");
    assert_eq!(
        probe.url,
        "https://grok.com/rest/app-chat/conversations/new"
    );
    // The `sso=` prefix must be stripped, not doubled.
    assert_eq!(probe.header("Cookie"), "sso=sso-token-1");
    let want = base64::engine::general_purpose::STANDARD
        .encode("e:TypeError: Cannot read properties of null (reading 'children')");
    assert_eq!(probe.header("x-statsig-id"), want);
    let trace = regex::Regex::new(r"^00-[0-9a-f]{32}-[0-9a-f]{16}-00$").unwrap();
    assert!(
        trace.is_match(probe.header("traceparent")),
        "{}",
        probe.header("traceparent")
    );
    assert!(probe.body.contains(r#""modelMode":"MODEL_MODE_GROK_4""#));
    assert_eq!(out["valid"], true);
}

// go: internal/handlers/dashboard/validate_test.go::TestHandleValidateProvider_GrokWebRejectsBadCookie
#[tokio::test]
async fn handle_validate_provider_grok_web_rejects_bad_cookie() {
    let _guard = static_probe_stub(&[403]);
    let (_, out) = validate(r#"{"provider":"grok-web","apiKey":"raw-token"}"#).await;
    assert_eq!(out["valid"], false);
    assert!(error_message(&out).contains("Invalid SSO cookie"));
}

// go: internal/handlers/dashboard/validate_test.go::TestHandleValidateProvider_PerplexityWebSessionProbe
#[tokio::test]
async fn handle_validate_provider_perplexity_web_session_probe() {
    let guard = static_probe_stub(&[429]);
    let (status, out) = validate(
        r#"{"provider":"perplexity-web","apiKey":"__Secure-next-auth.session-token=sess-1"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let calls = guard.calls();
    assert_eq!(calls.len(), 1);
    let probe = &calls[0];
    assert_eq!(probe.method, "POST");
    assert_eq!(
        probe.url,
        "https://www.perplexity.ai/rest/sse/perplexity_ask"
    );
    assert_eq!(
        probe.header("Cookie"),
        "__Secure-next-auth.session-token=sess-1"
    );
    assert_eq!(probe.header("X-App-ApiVersion"), "2.18");
    assert!(probe.body.contains(r#""query_str":"ping""#));
    // 429 means the cookie was accepted.
    assert_eq!(out["valid"], true, "{out}");
}

// go: internal/handlers/dashboard/validate_test.go::TestHandleValidateProvider_PerplexityWebRejectsBadCookie
#[tokio::test]
async fn handle_validate_provider_perplexity_web_rejects_bad_cookie() {
    let _guard = static_probe_stub(&[401]);
    let (_, out) = validate(r#"{"provider":"perplexity-web","apiKey":"sess-bad"}"#).await;
    assert_eq!(out["valid"], false);
    assert!(error_message(&out).contains("Invalid session cookie"));
}

/// Answers the Qoder PAT exchange, userinfo and model list by URL (Go `qoderProbeStub`).
fn qoder_probe_stub(list_status: u16, list_body: &'static str) -> Guard {
    with_probe_stub(move |_, probe| {
        if probe.url.ends_with("/jobToken/exchange") {
            Ok((200, br#"{"token":"jt-abc"}"#.to_vec()))
        } else if probe.url.ends_with("/userinfo") {
            Ok((200, br#"{"id":"user-1"}"#.to_vec()))
        } else if probe.url.ends_with("/model/list") {
            Ok((list_status, list_body.as_bytes().to_vec()))
        } else {
            Ok((404, Vec::new()))
        }
    })
}

// go: internal/handlers/dashboard/validate_test.go::TestHandleValidateProvider_QoderPATExchangesAndListsModels
#[tokio::test]
async fn handle_validate_provider_qoder_pat_exchanges_and_lists_models() {
    let guard = qoder_probe_stub(
        200,
        r#"{"chat":[{"key":"auto","enable":true},{"key":"hidden","enable":false}]}"#,
    );
    let (status, out) = validate(r#"{"provider":"qoder","apiKey":"pt-personal-token"}"#).await;
    assert_eq!(status, StatusCode::OK);
    let calls = guard.calls();
    assert_eq!(calls.len(), 3, "{calls:?}");
    let exchange = find(&calls, 0);
    assert_eq!(
        exchange.url,
        "https://openapi.qoder.sh/api/v1/jobToken/exchange"
    );
    assert_eq!(exchange.method, "POST");
    assert!(
        exchange
            .body
            .contains(r#""personal_token":"pt-personal-token""#)
    );
    assert_eq!(exchange.header("User-Agent"), "qodercli/1.0.0");
    let userinfo = find(&calls, 1);
    assert_eq!(userinfo.url, "https://openapi.qoder.sh/api/v1/userinfo");
    assert_eq!(userinfo.header("Authorization"), "Bearer jt-abc");
    // Job tokens must hit api2: api3 answers 403 "Login expired".
    let list = find(&calls, 2);
    assert_eq!(list.url, "https://api2.qoder.sh/algo/api/v2/model/list");
    assert_eq!(list.header("Cosy-User"), "user-1");
    assert_eq!(list.header("Cosy-Sigpath"), "/api/v2/model/list");
    assert!(list.header("Authorization").starts_with("Bearer COSY."));
    assert_eq!(out["valid"], true, "{out}");
}

// go: internal/handlers/dashboard/validate_test.go::TestHandleValidateProvider_QoderNonPATStaysOnApi3
#[tokio::test]
async fn handle_validate_provider_qoder_non_pat_stays_on_api3() {
    let guard = qoder_probe_stub(200, r#"{"chat":[{"key":"auto"}]}"#);
    let (_, out) = validate(
        r#"{"provider":"qoder","apiKey":"dt-device-token","providerSpecificData":{"userId":"user-9"}}"#,
    )
    .await;
    assert_eq!(out["valid"], true, "{out}");
    // Device tokens skip the exchange entirely.
    let calls = guard.calls();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0].url, "https://api3.qoder.sh/algo/api/v2/model/list");
}

// go: internal/handlers/dashboard/validate_test.go::TestHandleValidateProvider_QoderPATExchangeFailure
#[tokio::test]
async fn handle_validate_provider_qoder_pat_exchange_failure() {
    let _guard = with_probe_stub(|_, _| Ok((401, br#"{"message":"bad token"}"#.to_vec())));
    let (_, out) = validate(r#"{"provider":"qoder","apiKey":"pt-bad"}"#).await;
    assert_eq!(out["valid"], false);
    assert!(error_message(&out).contains("PAT exchange failed"));
}

// go: internal/handlers/dashboard/validate_test.go::TestHandleValidateProvider_QoderWithoutUserIDOrModels
#[tokio::test]
async fn handle_validate_provider_qoder_without_user_id_or_models() {
    // PAT exchange works but userinfo has no id, so COSY cannot be signed.
    let guard = with_probe_stub(|_, probe| {
        if probe.url.ends_with("/jobToken/exchange") {
            Ok((200, br#"{"token":"jt-abc"}"#.to_vec()))
        } else if probe.url.ends_with("/userinfo") {
            Ok((200, b"{}".to_vec()))
        } else {
            Ok((200, br#"{"chat":[]}"#.to_vec()))
        }
    });
    let (_, out) = validate(r#"{"provider":"qoder","apiKey":"pt-x"}"#).await;
    assert_eq!(out["valid"], false);
    assert!(error_message(&out).contains("user ID missing"));
    drop(guard);

    // Credential resolves but the catalog has no enabled models.
    let guard = qoder_probe_stub(200, r#"{"chat":[{"key":"hidden","enable":false}]}"#);
    let (_, out) = validate(r#"{"provider":"qoder","apiKey":"pt-y"}"#).await;
    assert_eq!(out["valid"], false);
    assert!(error_message(&out).contains("no models"));
    assert_eq!(guard.calls().len(), 3);
}

// go: internal/handlers/dashboard/validate_test.go::TestHandleValidateProvider_IflowUsesGenericProbe
#[tokio::test]
async fn handle_validate_provider_iflow_uses_generic_probe() {
    let guard = static_probe_stub(&[200]);
    let (status, out) = validate(r#"{"provider":"iflow","apiKey":"iflow-key"}"#).await;
    assert_eq!(status, StatusCode::OK);
    let calls = guard.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].url, "https://apis.iflow.cn/v1/models");
    assert_eq!(calls[0].header("Authorization"), "Bearer iflow-key");
    assert_eq!(out["valid"], true);
}

pub(super) fn create_node(state: &ApiState, id: &str, kind: &str, name: &str, data: Value) {
    let data = data.as_object().cloned().unwrap();
    state
        .repo
        .create_provider_node(id, Some(kind), Some(name), &data)
        .unwrap();
}

// go: internal/handlers/dashboard/validate_test.go::TestHandleValidateProvider_CustomOpenAINode
#[tokio::test]
async fn handle_validate_provider_custom_openai_node() {
    let (_file, state) = test_state();
    create_node(
        &state,
        "openai-compatible-chat-custom123",
        "openai-compatible",
        "Custom Node",
        json!({"baseUrl":"https://my-custom-llm.com/v1","prefix":"cllm"}),
    );
    let guard = with_probe_stub(|call, _probe| {
        if call == 0 {
            Ok((200, br#"{"data":[{"id":"cllm/chat-model"}]}"#.to_vec()))
        } else {
            Ok((200, br#"{"choices":[{"message":{"content":"ok"}}]}"#.to_vec()))
        }
    });
    let (status, out) = post_to(
        &state,
        "/api/providers/validate",
        r#"{"provider":"openai-compatible-chat-custom123","apiKey":"my-secret-key"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let calls = guard.calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].url, "https://my-custom-llm.com/v1/models");
    assert_eq!(
        calls[1].url,
        "https://my-custom-llm.com/v1/chat/completions"
    );
    assert_eq!(calls[0].header("Authorization"), "Bearer my-secret-key");
    assert_eq!(calls[1].header("Authorization"), "Bearer my-secret-key");
    assert_eq!(out["valid"], true);
    assert_eq!(out["supported"], true);
}

// go: internal/handlers/dashboard/validate_test.go::TestHandleValidateProvider_CustomOpenAINode_InvalidKeyRejection
#[tokio::test]
async fn handle_validate_provider_custom_openai_node_invalid_key_rejection() {
    let (_file, state) = test_state();
    create_node(
        &state,
        "openai-compatible-chat-public-models",
        "openai-compatible",
        "Public Models Node",
        json!({"baseUrl":"https://public-models-llm.com/v1","prefix":"pm"}),
    );
    // /models is public (200) but /chat/completions rejects the key (401).
    let guard = with_probe_stub(|_, probe| {
        if probe.url.ends_with("/models") {
            Ok((200, br#"{"data":[{"id":"test-model"}]}"#.to_vec()))
        } else {
            Ok((401, br#"{"error":{"message":"invalid token"}}"#.to_vec()))
        }
    });
    let (status, out) = post_to(
        &state,
        "/api/providers/validate",
        r#"{"provider":"openai-compatible-chat-public-models","apiKey":"fake-random-key"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(guard.calls().len(), 2);
    assert_eq!(out["valid"], false);
    assert_eq!(out["error"], "Invalid API key");
}

// go: internal/handlers/dashboard/validate_test.go::TestHandleValidateProvider_CustomAnthropicNodeProbeModel
#[tokio::test]
async fn handle_validate_provider_custom_anthropic_node_probe_model() {
    let cases = [
        (
            "no assigned model uses the first model listed by the node",
            "",
            "ac/claude-sonnet-5-6",
        ),
        (
            "an assigned model wins over the constant",
            r#","providerSpecificData":{"assignedModel":"ac/claude-sonnet-4-6"}"#,
            "ac/claude-sonnet-4-6",
        ),
        (
            "a blank assigned model uses the first model listed by the node",
            r#","providerSpecificData":{"assignedModel":"   "}"#,
            "ac/claude-sonnet-5-6",
        ),
    ];
    for (name, psd, want) in cases {
        let (_file, state) = test_state();
        create_node(
            &state,
            "anthropic-compatible-node-probe",
            "anthropic-compatible",
            "AC",
            json!({"baseUrl":"https://ac.example/v1","prefix":"ac"}),
        );
        let guard = with_probe_stub(|call, _| {
            if call == 0 {
                Ok((200, br#"{"data":[{"id":"ac/claude-sonnet-5-6"}]}"#.to_vec()))
            } else {
                Ok((200, br#"{"content":[{"type":"text","text":"ok"}]}"#.to_vec()))
            }
        });
        let body =
            format!(r#"{{"provider":"anthropic-compatible-node-probe","apiKey":"sk-ant"{psd}}}"#);
        let (status, _) = post_to(&state, "/api/providers/validate", &body).await;
        assert_eq!(status, StatusCode::OK, "{name}");
        let calls = guard.calls();
        let sent_call = calls.iter().find(|call| call.method == "POST").unwrap();
        let sent: Value = serde_json::from_str(&sent_call.body).unwrap();
        assert_eq!(sent["model"], want, "{name}");
    }
}

// go: internal/handlers/dashboard/validate_test.go::TestHandleValidateProvider_Nous
#[tokio::test]
async fn handle_validate_provider_nous() {
    let guard = static_probe_stub(&[200]);
    let (status, out) = validate(r#"{"provider":"nous","apiKey":"portal-key"}"#).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(out["valid"], true, "{out}");
    let calls = guard.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].url,
        "https://inference-api.nousresearch.com/v1/chat/completions"
    );
    assert_eq!(calls[0].method, "POST");
    assert_eq!(calls[0].header("Authorization"), "Bearer portal-key");
    let sent: Value = serde_json::from_str(&calls[0].body).unwrap();
    assert_eq!(sent["model"], "poolside/laguna-xs-2.1:free");
    assert_eq!(sent["max_tokens"], 1);
    assert_eq!(sent["stream"], false);
    drop(guard);

    let _guard = static_probe_stub(&[401]);
    let (_, out) = validate(r#"{"provider":"nous","apiKey":"bad-key"}"#).await;
    assert_eq!(out["valid"], false);
    assert_eq!(out["error"], "Invalid or inactive API key");
    drop(_guard);

    let _guard = static_probe_stub(&[402]);
    let (_, out) = validate(r#"{"provider":"nous","apiKey":"key"}"#).await;
    assert_eq!(out["valid"], false);
    assert_eq!(out["error"], "Unable to verify API key (Nous returned 402)");
}

// go: internal/handlers/dashboard/validate_test.go::TestHandleValidateProvider_RuncrateProbesBillingBalance
#[tokio::test]
async fn handle_validate_provider_runcrate_probes_billing_balance() {
    let guard = static_probe_stub(&[200]);
    let (status, out) = validate(r#"{"provider":"runcrate","apiKey":"rc-test"}"#).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(out["valid"], true);
    assert_eq!(out["supported"], true);
    assert!(out["error"].is_null());
    let calls = guard.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].method, "GET");
    assert_eq!(
        calls[0].url,
        "https://www.runcrate.ai/api/v1/billing/balance"
    );
    assert_eq!(calls[0].header("Authorization"), "Bearer rc-test");
}

// go: internal/handlers/dashboard/validate_test.go::TestHandleValidateProvider_RuncrateAliasResolves
#[tokio::test]
async fn handle_validate_provider_runcrate_alias_resolves() {
    let guard = static_probe_stub(&[200]);
    let (status, _) = validate(r#"{"provider":"rc","apiKey":"rc-test"}"#).await;
    assert_eq!(status, StatusCode::OK);
    let calls = guard.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].url,
        "https://www.runcrate.ai/api/v1/billing/balance"
    );
}

// go: internal/handlers/dashboard/validate_test.go::TestHandleValidateProvider_RuncrateInvalidKey
#[tokio::test]
async fn handle_validate_provider_runcrate_invalid_key() {
    let _guard = static_probe_stub(&[401]);
    let (status, out) = validate(r#"{"provider":"runcrate","apiKey":"nope"}"#).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(out["valid"], false);
    assert_eq!(out["error"], "Invalid API key");
}

const SSE_HELLO: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"Hello!\"}}]}\n\n";

// go: internal/handlers/dashboard/validate_test.go::TestHandleValidateProvider_OpencodeSuccess
#[tokio::test]
async fn handle_validate_provider_opencode_success() {
    let guard = with_probe_stub(|_, _| Ok((200, SSE_HELLO.as_bytes().to_vec())));
    let (status, out) = validate(r#"{"provider":"opencode"}"#).await;
    assert_eq!(status, StatusCode::OK);
    let calls = guard.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].url,
        "https://opencode.ai/inference/openai/v1/chat/completions"
    );
    assert!(
        calls[0]
            .body
            .contains(r#""content":"Hi there, how are you?""#)
    );
    assert!(calls[0].body.contains(r#""stream":true"#));
    assert_eq!(out["valid"], true);
}

// go: internal/handlers/dashboard/validate_test.go::TestHandleValidateProvider_OpencodeGoSendsSessionHeader
#[tokio::test]
async fn handle_validate_provider_opencode_go_sends_session_header() {
    let guard = with_probe_stub(|_, _| Ok((200, SSE_HELLO.as_bytes().to_vec())));
    let (status, out) = validate(r#"{"provider":"opencode-go","apiKey":"sk-test"}"#).await;
    assert_eq!(status, StatusCode::OK);
    let calls = guard.calls();
    assert_eq!(calls.len(), 1);
    let digest = hex::encode(sha2::Sha256::digest(b"sk-test"));
    assert_eq!(
        calls[0].header("x-opencode-session"),
        format!("validate-{}", &digest[..16])
    );
    assert_eq!(out["valid"], true);
}

// go: internal/handlers/dashboard/validate_test.go::TestHandleValidateProvider_OpencodeQuotaLimit
#[tokio::test]
async fn handle_validate_provider_opencode_quota_limit() {
    let message = "Free usage limit reached. Free models work in OpenCode (https://opencode.ai); subscribe to OpenCode Go to keep going: https://opencode.ai/go";
    let body = json!({"error":{"message":message,"type":"FreeUsageLimitError"},"type":"error"})
        .to_string()
        .into_bytes();
    let _guard = with_probe_stub(move |_, _| Ok((429, body.clone())));
    let (status, out) = validate(r#"{"provider":"opencode"}"#).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(out["valid"], false);
    assert_eq!(out["error"], message);
}

// go: internal/handlers/dashboard/validate_test.go::TestHandleValidateProvider_KenariUsesGenericProbe
#[tokio::test]
async fn handle_validate_provider_kenari_uses_generic_probe() {
    let guard = static_probe_stub(&[200]);
    let (status, out) = validate(r#"{"provider":"kenari","apiKey":"kenari-key"}"#).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(out["valid"], true);
    assert_eq!(out["supported"], true);
    let calls = guard.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].method, "GET");
    assert_eq!(calls[0].url, "https://kenari.id/v1/models");
    assert_eq!(calls[0].header("Authorization"), "Bearer kenari-key");
}

// go: internal/handlers/dashboard/validate_test.go::TestHandleValidateProvider_KenariAliasResolves
#[tokio::test]
async fn handle_validate_provider_kenari_alias_resolves() {
    let guard = static_probe_stub(&[200]);
    let (status, _) = validate(r#"{"provider":"ki","apiKey":"kenari-key"}"#).await;
    assert_eq!(status, StatusCode::OK);
    let calls = guard.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].url, "https://kenari.id/v1/models");
}

// go: internal/handlers/dashboard/validate_test.go::TestHandleValidateProvider_DeepRelayProbesBillingBalance
#[tokio::test]
async fn handle_validate_provider_deep_relay_probes_billing_balance() {
    let guard = static_probe_stub(&[200]);
    let (status, out) =
        validate(r#"{"provider":"deeprelay","apiKey":"deeprelay_live_test"}"#).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(out["valid"], true);
    assert_eq!(out["supported"], true);
    let calls = guard.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].method, "GET");
    assert_eq!(calls[0].url, "https://api.deeprelay.ai/v1/billing/balance");
    assert_eq!(
        calls[0].header("Authorization"),
        "Bearer deeprelay_live_test"
    );
}

// go: internal/handlers/dashboard/validate_test.go::TestHandleValidateProvider_DeepRelayAliasResolves
#[tokio::test]
async fn handle_validate_provider_deep_relay_alias_resolves() {
    let guard = static_probe_stub(&[200]);
    let (status, _) = validate(r#"{"provider":"dr","apiKey":"k"}"#).await;
    assert_eq!(status, StatusCode::OK);
    let calls = guard.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].url, "https://api.deeprelay.ai/v1/billing/balance");
}

// go: internal/handlers/dashboard/validate_test.go::TestHandleValidateProvider_DeepRelayInvalidKey
#[tokio::test]
async fn handle_validate_provider_deep_relay_invalid_key() {
    let _guard = static_probe_stub(&[401]);
    let (status, out) = validate(r#"{"provider":"deeprelay","apiKey":"nope"}"#).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(out["valid"], false);
    assert_eq!(out["error"], "Invalid API key");
}

// go: internal/handlers/dashboard/validate_test.go::TestHandleValidateProvider_QoderTeamUsesCNHosts
#[tokio::test]
async fn handle_validate_provider_qoder_team_uses_cn_hosts() {
    let guard = qoder_probe_stub(200, r#"{"chat":[{"key":"auto","enable":true}]}"#);
    let (status, out) = validate(r#"{"provider":"qoder-team","apiKey":"pt-team-token"}"#).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(out["valid"], true, "{out}");
    let calls = guard.calls();
    assert_eq!(calls.len(), 3, "{calls:?}");
    assert_eq!(
        calls[0].url,
        "https://openapi.qoder.com.cn/api/v1/jobToken/exchange"
    );
    assert_eq!(
        calls[2].url,
        "https://gateway.qoder.com.cn/algo/api/v2/model/list"
    );
}
