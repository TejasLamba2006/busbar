//! Batch of ported Go tests.

use busbar_chat::attempt::{AttemptRequest, ExecutorAttempt, ModelAttempt};
use busbar_core::ClientFormat;
use serde_json::{Value, json};
use tower::ServiceExt;

use crate::common::{Reply, fixture, spawn_mock};

const MCP_DEDUP_MODEL: &str = "qwen4-max";

/// An `alitp-intl` connection (the Token Plan shape: only an API key) dialling the loopback upstream.
fn alitp_attempt(f: &crate::common::Fixture, upstream: &crate::common::Mock, id: &str, api_key: &str) -> ExecutorAttempt {
    f.insert_conn(
        "alitp-intl",
        id,
        1,
        &json!({"apiKey":api_key,"baseUrl":format!("{}/apps/anthropic/v1/messages", upstream.url),"allowPrivateNetworking":true}).to_string(),
    );
    let connection = f.repo.get_provider_connection_by_id(id).expect("read connection").expect("connection");
    ExecutorAttempt::new(connection)
}

/// Dispatches `body` as the given client wire and returns the tool names the upstream received,
/// in either shape (Claude flat name, OpenAI function wrapper).
async fn mcp_sent_names(attempt: &ExecutorAttempt, upstream: &crate::common::Mock, client_format: ClientFormat, body: Value) -> Vec<String> {
    let before = upstream.hits();
    attempt
        .attempt(AttemptRequest { model: MCP_DEDUP_MODEL.into(), body, stream: false, client_format })
        .await
        .expect("forward to loopback upstream");
    assert_eq!(upstream.hits(), before + 1);
    let sent = upstream.bodies.lock().last().cloned().expect("upstream captured request");
    sent["tools"]
        .as_array()
        .unwrap_or_else(|| panic!("tools is not an array: {sent}"))
        .iter()
        .filter_map(|tool| {
            tool["name"].as_str().or_else(|| tool.pointer("/function/name").and_then(Value::as_str)).map(str::to_owned)
        })
        .collect()
}

fn has(names: &[String], wanted: &str) -> bool {
    names.iter().any(|name| name == wanted)
}

/// One client request carrying both an MCP web tool and the built-ins it supersedes.
fn mcp_dedup_body(extra: Value) -> Value {
    let mut body = json!({
        "model": MCP_DEDUP_MODEL, "max_tokens": 16,
        "messages": [{"role":"user","content":"hi"}],
        "tools": [
            {"name":"mcp__exa__web_search_exa","description":"exa","input_schema":{"type":"object"}},
            {"name":"WebSearch","description":"builtin","input_schema":{"type":"object"}},
            {"name":"Bash","description":"keep","input_schema":{"type":"object"}}
        ]
    });
    body.as_object_mut().expect("body").extend(extra.as_object().expect("extra").clone());
    body
}

async fn mcp_upstream() -> crate::common::Mock {
    spawn_mock(|_, _| {
        Reply::json(200, r#"{"id":"msg_1","type":"message","role":"assistant","model":"qwen4-max","content":[{"type":"text","text":"ok"}],"stop_reason":"end_turn","usage":{"input_tokens":1,"output_tokens":1}}"#)
    }).await
}

// go: internal/handlers/chat/mcp_dedup_test.go::TestMCPDedup_GatesOnClientWireFormat
#[tokio::test]
async fn mcp_dedup_gates_on_the_client_wire_format() {
    let upstream = mcp_upstream().await;
    let f = fixture();
    let attempt = alitp_attempt(&f, &upstream, "conn-c06-mcp-gate", "sk-alitp");
    let body = mcp_dedup_body(json!({}));

    let names = mcp_sent_names(&attempt, &upstream, ClientFormat::Claude, body.clone()).await;
    assert!(!has(&names, "WebSearch") && !has(&names, "WebFetch"), "claude lane kept a superseded built-in web tool: {names:?}");
    assert!(has(&names, "mcp__exa__web_search_exa") && has(&names, "Bash"), "claude lane lost a tool it must keep: {names:?}");

    let names = mcp_sent_names(&attempt, &upstream, ClientFormat::Chat, body).await;
    assert!(has(&names, "WebSearch") && has(&names, "Bash"), "chat lane lost a tool no rule touches: {names:?}");
}

// go: internal/handlers/chat/mcp_dedup_test.go::TestMCPDedup_ClaudeClientWithoutTrigger
#[tokio::test]
async fn mcp_dedup_without_a_trigger_keeps_the_builtins() {
    let upstream = mcp_upstream().await;
    let f = fixture();
    let attempt = alitp_attempt(&f, &upstream, "conn-c06-mcp-builtin", "sk-alitp");
    let body = json!({
        "model": MCP_DEDUP_MODEL, "max_tokens": 16,
        "messages": [{"role":"user","content":"hi"}],
        "tools": [
            {"name":"WebSearch","description":"builtin","input_schema":{"type":"object"}},
            {"name":"WebFetch","description":"builtin","input_schema":{"type":"object"}}
        ]
    });
    let names = mcp_sent_names(&attempt, &upstream, ClientFormat::Claude, body).await;
    assert!(has(&names, "WebSearch") && has(&names, "WebFetch"), "claude lane without a trigger lost the built-ins: {names:?}");
}

// go: internal/handlers/chat/mcp_dedup_test.go::TestMCPDedup_PreservesToolChoiceTarget
#[tokio::test]
async fn mcp_dedup_never_strips_the_forced_tool() {
    let upstream = mcp_upstream().await;
    let f = fixture();
    let attempt = alitp_attempt(&f, &upstream, "conn-c06-mcp-choice", "sk-alitp");
    let body = mcp_dedup_body(json!({"tool_choice":{"type":"tool","name":"WebSearch"}}));
    let names = mcp_sent_names(&attempt, &upstream, ClientFormat::Claude, body).await;
    assert!(has(&names, "WebSearch"), "forced tool_choice target was stripped: {names:?}");
}

// go: internal/handlers/chat/mcp_dedup_test.go::TestMCPDedup_RunsBeforeOAuthCloaking
#[tokio::test]
async fn mcp_dedup_runs_before_the_oauth_cloak_suffixes_tool_names() {
    let upstream = mcp_upstream().await;
    let f = fixture();
    // Assembled from pieces so no contiguous credential shape lands in the file.
    let token = format!("sk-ant-{}", "oat01-inert-probe-token");
    let attempt = alitp_attempt(&f, &upstream, "conn-c06-mcp-oauth", &token);
    let names = mcp_sent_names(&attempt, &upstream, ClientFormat::Claude, mcp_dedup_body(json!({}))).await;
    // The suffixed form is what the cloaker produces from the client's declaration: its presence
    // means the rules ran too late to match.
    assert!(!has(&names, "WebSearch_ide"), "dedup ran after the cloak, so the superseded tool survived as WebSearch_ide: {names:?}");
    assert!(has(&names, "mcp__exa__web_search_exa_ide") || has(&names, "mcp__exa__web_search_exa"), "MCP trigger lost on the OAuth lane: {names:?}");
    assert!(has(&names, "Bash_ide") || has(&names, "Bash"), "OAuth lane lost a tool it must keep: {names:?}");
}

// go: internal/handlers/chat/oauth_credential_test.go::TestRefreshOAuth_KeepsDeliberateCredential
#[tokio::test]
async fn an_unexpired_kiro_connection_keeps_the_selected_api_key() {
    let f = fixture();
    let expires_at = chrono::Utc::now()
        .checked_add_signed(chrono::Duration::hours(2))
        .expect("future expiry")
        .to_rfc3339();
    let data = json!({
        "apiKey":"deliberate-api-key",
        "accessToken":"oauth-access-token",
        "refreshToken":"refresh-token",
        "expiresAt":expires_at,
        "providerSpecificData":{"authMethod":"api_key"}
    });
    f.repo.create_provider_connection(
        "conn-c06-deliberate-credential",
        "kiro",
        "oauth",
        "Kiro",
        Some(1),
        data.as_object().expect("connection data object"),
    ).expect("create Kiro connection");
    let chosen = busbar_chat::attempt::resolve_provider_auth_token(
        "kiro",
        "deliberate-api-key",
        "oauth-access-token",
        Some("api_key"),
    );
    assert_eq!(chosen, "deliberate-api-key");

    let refreshed = busbar_chat::service::refresh_oauth_connection(
        &f.state,
        "conn-c06-deliberate-credential",
        busbar_chat::service::RefreshMode::Expired { lead_seconds: 60 },
    ).await.expect("refresh check").expect("connection remains present");
    assert_eq!(refreshed.data, serde_json::to_string(&data).expect("connection JSON"));
    let refreshed_data: Value = serde_json::from_str(&refreshed.data).expect("stored connection JSON");
    assert_eq!(
        busbar_chat::attempt::resolve_provider_auth_token(
            "kiro",
            refreshed_data["apiKey"].as_str().expect("stored API key"),
            refreshed_data["accessToken"].as_str().expect("stored access token"),
            refreshed_data["providerSpecificData"]["authMethod"].as_str(),
        ),
        chosen,
        "valid OAuth row must preserve selected credential"
    );
}

// go: internal/handlers/chat/mistral_vibe_catalog_test.go::TestAppendConnectionModelsMistralVibeCatalog
#[tokio::test]
async fn mistral_vibe_catalog_filters_non_chat_models_and_adds_gateway_alias_once() {
    let upstream = spawn_mock(|_, _| {
        Reply::json(200, r#"{"data":[
            {"id":"mistral-large-4","capabilities":{"completion_chat":true}},
            {"id":"mistral-embed","capabilities":{"completion_chat":false}},
            {"id":"mistral-large","capabilities":{"completion_chat":true}}
        ]}"#)
    }).await;
    let f = fixture();
    f.insert_conn(
        "mistral",
        "conn-c06-mistral-vibe-catalog",
        1,
        &json!({
            "apiKey":"vibe-test-key",
            "baseUrl":format!("{}/v1", upstream.url),
            "allowPrivateNetworking":true,
            "providerSpecificData":{"usageLane":"vibe"}
        }).to_string(),
    );
    let connection = f.repo
        .get_provider_connection_by_id("conn-c06-mistral-vibe-catalog")
        .expect("read connection")
        .expect("Mistral connection");
    busbar_chat::live_catalog::resolve(&f.state, &connection, "mistral")
        .await
        .expect("fetch Vibe catalog");
    let response = f.app().oneshot(
        axum::http::Request::builder()
            .uri("/v1/models")
            .body(axum::body::Body::empty())
            .expect("models request"),
    ).await.expect("models route");
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await.expect("models body");
    let models: Value = serde_json::from_slice(&bytes).expect("models JSON");
    let ids = models["data"].as_array().expect("model list")
        .iter().filter_map(|model| model["id"].as_str()).collect::<Vec<_>>();
    assert!(ids.contains(&"mistral/mistral-large-4"), "{ids:?}");
    assert!(ids.contains(&"mistral/mistral-large"), "{ids:?}");
    assert!(!ids.contains(&"mistral/mistral-embed"), "{ids:?}");
    assert_eq!(ids.iter().filter(|id| **id == "mistral/mistral-large").count(), 1, "{ids:?}");
}

// go: internal/handlers/chat/mistral_vibe_catalog_test.go::TestAPILaneKeepsMistralCatalogUnchanged
#[tokio::test]
async fn mistral_api_lane_does_not_add_vibe_aliases() {
    let upstream = spawn_mock(|_, _| {
        Reply::json(200, r#"{"data":[{"id":"mistral-embed","capabilities":{"completion_chat":false}}]}"#)
    }).await;
    let f = fixture();
    f.insert_conn(
        "mistral",
        "conn-c06-mistral-api-catalog",
        1,
        &json!({
            "apiKey":"api-lane-key",
            "baseUrl":format!("{}/v1", upstream.url),
            "allowPrivateNetworking":true,
            "providerSpecificData":{"usageLane":"api"}
        }).to_string(),
    );
    let connection = f.repo
        .get_provider_connection_by_id("conn-c06-mistral-api-catalog")
        .expect("read connection")
        .expect("Mistral connection");
    busbar_chat::live_catalog::resolve(&f.state, &connection, "mistral")
        .await
        .expect("fetch API catalog");
    let response = f.app().oneshot(
        axum::http::Request::builder()
            .uri("/v1/models")
            .body(axum::body::Body::empty())
            .expect("models request"),
    ).await.expect("models route");
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await.expect("models body");
    let models: Value = serde_json::from_slice(&bytes).expect("models JSON");
    let ids = models["data"].as_array().expect("model list")
        .iter().filter_map(|model| model["id"].as_str()).collect::<Vec<_>>();
    assert!(!ids.iter().any(|id| id.contains("mistral-large")), "{ids:?}");
}
