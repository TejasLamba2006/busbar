//! The Claude subscription lane through the real chat routes: a fake `sk-ant-oat01-…` token and the
//! mock upstream of `common`. Nothing here reaches the internet.

mod common;

use axum::Router;
use axum::body::Body;
use axum::http::Request;
use common::{Fixture, Mock, Reply, fixture, spawn_mock};
use busbar_chat::lanes::claude;
use serde_json::{Value, json};
use tower::ServiceExt;

const OAT: &str = "sk-ant-oat01-fake-subscription-token";
const MODEL: &str = "claude/claude-opus-5-5";

fn message_reply(content: Value, stop: &str) -> Reply {
    Reply::json(
        200,
        &json!({"id":"msg_1","type":"message","role":"assistant","model":"claude-opus-5-5","content":content,"stop_reason":stop,"usage":{"input_tokens":2,"output_tokens":1}}).to_string(),
    )
}

fn text_reply() -> Reply {
    message_reply(json!([{"type":"text","text":"hi"}]), "end_turn")
}

fn subscription(f: &Fixture, id: &str, url: &str) {
    f.insert_conn(
        "claude",
        id,
        1,
        &json!({"apiKey": OAT, "baseUrl": url, "allowPrivateNetworking": true}).to_string(),
    );
}

async fn post(app: &Router, path: &str, headers: &[(&str, &str)], body: &Value) -> (u16, String) {
    let mut builder = Request::builder()
        .method("POST")
        .uri(path)
        .header("content-type", "application/json");
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let response = app
        .clone()
        .oneshot(builder.body(Body::from(body.to_string())).expect("request"))
        .await
        .expect("route");
    let status = response.status().as_u16();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 22)
        .await
        .unwrap_or_default();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

fn last_body(mock: &Mock) -> Value {
    mock.bodies.lock().last().cloned().expect("a received body")
}

fn last_header(mock: &Mock, name: &str) -> Option<String> {
    mock.headers.lock().last().and_then(|headers| headers.get(name).cloned())
}

fn user_id(body: &Value) -> Value {
    serde_json::from_str(body.pointer("/metadata/user_id").and_then(Value::as_str).unwrap_or("{}"))
        .expect("metadata.user_id is JSON")
}

/// The `cch` of the received body, recomputed the way Anthropic would: placeholder back in, then
/// hashed over the serialized body.
fn recomputed_cch(body: &Value) -> (String, String) {
    let text = serde_json::to_string(body).expect("body");
    let start = text.find("cch=").expect("billing cch") + 4;
    let sent = text[start..start + 5].to_owned();
    let unsigned = format!("{}00000{}", &text[..start], &text[start + 5..]);
    (sent, claude::compute_cch(unsigned.as_bytes()))
}

#[tokio::test]
async fn only_a_subscription_has_the_opencode_environment_heading_rewritten() {
    const HEADING: &str = "Here is some useful information about the environment you are running in:";
    let system = format!("{HEADING}\n<env>\n</env>");
    for (key, rewritten) in [(OAT, true), ("sk-ant-api03-fake-key", false)] {
        let mock = spawn_mock(|_, _| text_reply()).await;
        let f = fixture();
        let data = json!({"apiKey": key, "baseUrl": mock.url, "allowPrivateNetworking": true});
        f.insert_conn("claude", "conn-1", 1, &data.to_string());
        for sent in [json!(system), json!([{"type": "text", "text": system}])] {
            let body = json!({"model": MODEL, "max_tokens": 16, "system": sent,
                "messages": [{"role": "user", "content": "hi"}]});
            let (status, reply) = post(&f.app(), "/messages", &[], &body).await;
            assert_eq!(status, 200, "{reply}");
            let received = last_body(&mock)["system"].to_string();
            assert_eq!(received.contains(HEADING), !rewritten, "{received}");
            assert_eq!(received.contains("Environment information for this session:"), rewritten, "{received}");
        }
    }
}

// ---- Chat, Messages and Responses clients are cloaked ----------------------------------------

#[tokio::test]
async fn every_client_wire_gets_the_claude_code_shape_signed_over_the_sent_bytes() {
    let wires = [
        (
            "/chat/completions",
            json!({"model": MODEL, "max_tokens": 16, "messages": [{"role":"system","content":"be brief"},{"role":"user","content":"hello world"}]}),
        ),
        (
            "/messages",
            json!({"model": MODEL, "max_tokens": 16, "system": "be brief", "messages": [{"role":"user","content":"hello world"}]}),
        ),
        (
            "/responses",
            json!({"model": MODEL, "max_output_tokens": 16, "instructions": "be brief", "input": "hello world"}),
        ),
    ];
    for (path, request) in wires {
        let mock = spawn_mock(|_, _| text_reply()).await;
        let f = fixture();
        subscription(&f, "conn-shape", &mock.url);
        let (status, body) = post(&f.app(), path, &[], &request).await;
        assert_eq!(status, 200, "{path}: {body}");
        let sent = last_body(&mock);
        let system = sent["system"].as_array().unwrap_or_else(|| panic!("{path}: system {sent}"));
        let billing = system[0]["text"].as_str().unwrap();
        assert!(billing.starts_with("x-anthropic-billing-header: cc_version="), "{path}: {billing}");
        assert!(
            system.iter().any(|block| block["text"].as_str().is_some_and(|text| text.contains("You are Claude Code"))),
            "{path}: identity line missing: {system:?}"
        );
        assert!(
            system.iter().any(|block| block["text"] == "be brief"),
            "{path}: the client's own system prompt is kept"
        );
        let identity = user_id(&sent);
        let session = identity["session_id"].as_str().expect("session in user_id");
        assert_eq!(
            last_header(&mock, "x-claude-code-session-id").as_deref(),
            Some(session),
            "{path}: the session header names the session of metadata.user_id"
        );
        let (cch_sent, cch_recomputed) = recomputed_cch(&sent);
        assert_ne!(cch_sent, "00000", "{path}: the placeholder was signed");
        assert_eq!(cch_sent, cch_recomputed, "{path}: cch covers the received bytes");
        // One version in the User-Agent and in the billing block.
        let agent = last_header(&mock, "user-agent").expect("user-agent");
        let version = agent
            .strip_prefix("claude-cli/")
            .and_then(|rest| rest.split(' ').next())
            .expect("claude-cli UA");
        assert!(billing.contains(&format!("cc_version={version}.")), "{path}: {agent} vs {billing}");
        assert!(last_header(&mock, "x-stainless-arch").is_some(), "{path}: stainless arch");
        assert!(last_header(&mock, "x-stainless-os").is_some(), "{path}: stainless os");
    }
}

#[tokio::test]
async fn a_client_session_uuid_and_parent_session_survive_the_rebuild() {
    let mock = spawn_mock(|_, _| text_reply()).await;
    let f = fixture();
    subscription(&f, "conn-session", &mock.url);
    let session = "11111111-2222-4333-8444-555555555555";
    let parent = "66666666-7777-4888-9999-aaaaaaaaaaaa";
    let client_id = json!({"device_id":"d","account_uuid":"a","session_id":session,"parent_session_id":parent}).to_string();
    let request = json!({"model": MODEL, "max_tokens": 16, "metadata": {"user_id": client_id}, "messages": [{"role":"user","content":"hi"}]});
    let (status, body) = post(&f.app(), "/messages", &[], &request).await;
    assert_eq!(status, 200, "{body}");
    let sent = last_body(&mock);
    let identity = user_id(&sent);
    assert_eq!(identity["session_id"], session);
    assert_eq!(identity["parent_session_id"], parent);
    assert_ne!(identity["device_id"], "d", "the device is the connection's");
    assert_eq!(last_header(&mock, "x-claude-code-session-id").as_deref(), Some(session));
}

// ---- client tools --------------------------------------------------------------------------

fn calculator_request(stream: bool) -> Value {
    json!({
        "model": MODEL, "max_tokens": 64, "stream": stream,
        "tools": [{"name":"calculator","description":"calc","input_schema":{"type":"object","properties":{}}}],
        "tool_choice": {"type":"tool","name":"calculator"},
        "messages": [
            {"role":"user","content":"run calc"},
            {"role":"assistant","content":[{"type":"tool_use","id":"toolu_0","name":"calculator","input":{}}]},
            {"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_0","content":"4"}]},
        ],
    })
}

// go: internal/handlers/chat/claude_cloaking_test.go::TestOAuthKey_AppliesToolCloakingAndDecoys
#[tokio::test]
async fn client_tools_are_suffixed_padded_and_restored_in_a_buffered_reply() {
    let mock = spawn_mock(|_, _| {
        message_reply(json!([{"type":"tool_use","id":"toolu_1","name":"calculator_ide","input":{}}]), "tool_use")
    })
    .await;
    let f = fixture();
    subscription(&f, "conn-tools", &mock.url);
    let (status, reply) = post(&f.app(), "/messages", &[], &calculator_request(false)).await;
    assert_eq!(status, 200, "{reply}");
    let sent = last_body(&mock);
    let names: Vec<&str> = sent["tools"].as_array().unwrap().iter().filter_map(|tool| tool["name"].as_str()).collect();
    assert!(names.contains(&"calculator_ide"), "{names:?}");
    assert!(!names.contains(&"calculator"), "{names:?}");
    assert!(names.contains(&"Task") && names.contains(&"Bash"), "decoys are present: {names:?}");
    assert_eq!(sent["tool_choice"]["name"], "calculator_ide");
    assert_eq!(sent["messages"][1]["content"][0]["name"], "calculator_ide", "history is renamed");
    let reply: Value = serde_json::from_str(&reply).expect("json reply");
    assert_eq!(reply["content"][0]["name"], "calculator", "the client gets its own name back");
}

#[tokio::test]
async fn client_tools_are_restored_in_a_streamed_reply() {
    let frames = [
        ("message_start", json!({"type":"message_start","message":{"id":"msg_1","type":"message","role":"assistant","model":"claude-opus-5-5","content":[],"usage":{"input_tokens":2,"output_tokens":0}}})),
        ("content_block_start", json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_1","name":"calculator_ide","input":{}}})),
        ("content_block_delta", json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{}"}})),
        ("content_block_stop", json!({"type":"content_block_stop","index":0})),
        ("message_delta", json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":1}})),
        ("message_stop", json!({"type":"message_stop"})),
    ];
    let sse: String = frames.iter().map(|(event, data)| format!("event: {event}\ndata: {data}\n\n")).collect();
    let mock = spawn_mock(move |_, _| Reply {
        status: 200,
        headers: vec![("content-type".into(), "text/event-stream".into())],
        body: sse.clone(),
        delay: Default::default(),
    })
    .await;
    let f = fixture();
    subscription(&f, "conn-stream", &mock.url);
    let (status, reply) = post(&f.app(), "/messages", &[], &calculator_request(true)).await;
    assert_eq!(status, 200, "{reply}");
    assert!(reply.contains(r#""name":"calculator""#), "{reply}");
    assert!(!reply.contains("calculator_ide"), "{reply}");
    assert!(last_body(&mock)["tools"].as_array().unwrap().iter().any(|tool| tool["name"] == "calculator_ide"));
}

#[tokio::test]
async fn a_chat_client_gets_its_tool_names_back_from_the_claude_reply() {
    let mock = spawn_mock(|_, _| {
        message_reply(json!([{"type":"tool_use","id":"toolu_1","name":"calculator_ide","input":{"x":1}}]), "tool_use")
    })
    .await;
    let f = fixture();
    subscription(&f, "conn-chat-tools", &mock.url);
    let request = json!({"model": MODEL, "max_tokens": 16, "messages": [{"role":"user","content":"calc"}],
        "tools": [{"type":"function","function":{"name":"calculator","description":"calc","parameters":{"type":"object","properties":{}}}}]});
    let (status, reply) = post(&f.app(), "/chat/completions", &[], &request).await;
    assert_eq!(status, 200, "{reply}");
    let sent = last_body(&mock);
    assert!(sent["tools"].as_array().unwrap().iter().any(|tool| tool["name"] == "calculator_ide"), "{sent}");
    let reply: Value = serde_json::from_str(&reply).expect("json reply");
    assert_eq!(reply["choices"][0]["message"]["tool_calls"][0]["function"]["name"], "calculator");
}

#[tokio::test]
async fn a_client_that_declares_claude_codes_tools_keeps_them_unchanged() {
    let mock = spawn_mock(|_, _| text_reply()).await;
    let f = fixture();
    subscription(&f, "conn-native", &mock.url);
    let tool = |name: &str| json!({"name": name, "description": name, "input_schema": {"type":"object","properties":{}}});
    let request = json!({"model": MODEL, "max_tokens": 16, "messages": [{"role":"user","content":"go"}],
        "tools": [tool("Bash"), tool("Read"), tool("Edit"), tool("my_tool")]});
    let (status, body) = post(&f.app(), "/messages", &[], &request).await;
    assert_eq!(status, 200, "{body}");
    let sent = last_body(&mock);
    let names: Vec<&str> = sent["tools"].as_array().unwrap().iter().filter_map(|tool| tool["name"].as_str()).collect();
    for name in ["Bash", "Read", "Edit", "my_tool"] {
        assert!(names.contains(&name), "{name} arrives unchanged: {names:?}");
    }
    assert!(names.iter().all(|name| !name.ends_with("_ide")), "{names:?}");
    assert_eq!(names.len(), 4, "no decoys are added to a Claude Code client: {names:?}");
}

// ---- a real Claude Code client -------------------------------------------------------------

#[tokio::test]
async fn a_confirmed_claude_code_client_keeps_its_betas_and_request_ids() {
    let mock = spawn_mock(|_, _| text_reply()).await;
    let f = fixture();
    subscription(&f, "conn-native-client", &mock.url);
    let session = "11111111-2222-4333-8444-555555555555";
    let identity = json!({"device_id":"d","account_uuid":"a","session_id":session}).to_string();
    let request = json!({"model": MODEL, "max_tokens": 16, "metadata": {"user_id": identity}, "messages": [{"role":"user","content":"hello world"}]});
    let headers = [
        ("user-agent", "claude-cli/2.1.100 (external, cli)"),
        ("x-app", "cli"),
        ("anthropic-beta", "claude-code-20250219,afk-mode-2026-01-31,some-future-beta"),
        ("x-client-request-id", "req-123"),
        ("x-claude-code-agent-id", "agent-1"),
    ];
    let (status, body) = post(&f.app(), "/messages", &headers, &request).await;
    assert_eq!(status, 200, "{body}");
    let beta = last_header(&mock, "anthropic-beta").expect("beta header");
    assert!(
        beta.starts_with("claude-code-20250219,oauth-2025-04-20,afk-mode-2026-01-31,some-future-beta"),
        "the client's own order leads: {beta}"
    );
    assert_eq!(last_header(&mock, "x-client-request-id").as_deref(), Some("req-123"));
    assert_eq!(last_header(&mock, "x-claude-code-agent-id").as_deref(), Some("agent-1"));
    assert_ne!(
        last_header(&mock, "user-agent").as_deref(),
        Some("claude-cli/2.1.100 (external, cli)"),
        "device identity is never forwarded"
    );
    assert_eq!(last_header(&mock, "x-claude-code-session-id").as_deref(), Some(session));
    assert_eq!(user_id(&last_body(&mock))["session_id"], session);
}

#[tokio::test]
async fn an_unconfirmed_client_does_not_get_its_request_ids_forwarded() {
    let mock = spawn_mock(|_, _| text_reply()).await;
    let f = fixture();
    subscription(&f, "conn-plain-client", &mock.url);
    let request = json!({"model": MODEL, "max_tokens": 16, "messages": [{"role":"user","content":"hi"}]});
    let (status, body) = post(&f.app(), "/messages", &[("x-client-request-id", "req-9")], &request).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(last_header(&mock, "x-client-request-id"), None);
}

// ---- other lanes stay as they were ---------------------------------------------------------

// go: internal/handlers/chat/claude_cloaking_test.go::TestStandardKey_SkipsToolCloakingAndDecoys
#[tokio::test]
async fn an_api_key_connection_and_other_providers_are_untouched() {
    let mock = spawn_mock(|_, _| text_reply()).await;
    let f = fixture();
    f.insert_conn(
        "claude",
        "conn-key",
        1,
        &json!({"apiKey": "sk-ant-api03-regular", "baseUrl": mock.url, "allowPrivateNetworking": true}).to_string(),
    );
    let request = json!({"model": MODEL, "max_tokens": 16, "messages": [{"role":"user","content":"hi"}],
        "tools": [{"name":"calculator","description":"calc","input_schema":{"type":"object","properties":{}}}]});
    let (status, body) = post(&f.app(), "/messages", &[], &request).await;
    assert_eq!(status, 200, "{body}");
    let sent = last_body(&mock);
    assert!(sent.get("system").is_none(), "{sent}");
    assert!(sent.pointer("/metadata/user_id").is_none(), "{sent}");
    assert_eq!(sent["tools"].as_array().unwrap().len(), 1);
    assert_eq!(sent["tools"][0]["name"], "calculator");
    assert_eq!(last_header(&mock, "x-claude-code-session-id"), None);

    let other = spawn_mock(|_, _| Reply::ok("hi")).await;
    let g = fixture();
    g.upstream_conn("deepseek", "conn-ds", 1, &other.url);
    let (status, body) = post(&g.app(), "/chat/completions", &[], &common::chat("deepseek/deepseek-chat")).await;
    assert_eq!(status, 200, "{body}");
    let sent = last_body(&other);
    assert!(sent.get("system").is_none() && sent.get("metadata").is_none(), "{sent}");
    assert_eq!(last_header(&other, "x-claude-code-session-id"), None);
}

// ---- unified rate limits ------------------------------------------------------------------

fn rate_limited_until(f: &Fixture, id: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    let data: Value = serde_json::from_str(&f.connection_data(id)).expect("connection data");
    data.get("rateLimitedUntil")
        .and_then(Value::as_str)
        .and_then(|until| chrono::DateTime::parse_from_rfc3339(until).ok())
        .map(|until| until.with_timezone(&chrono::Utc))
}

#[tokio::test]
async fn unified_rate_limit_headers_park_the_account_until_the_exact_reset() {
    let reset = chrono::Utc::now().timestamp() + 3 * 3600;
    let mock = spawn_mock(move |_, _| {
        Reply::json(429, r#"{"type":"error","error":{"type":"rate_limit_error","message":"Error"}}"#)
            .header("anthropic-ratelimit-unified-status", "rejected")
            .header("anthropic-ratelimit-unified-5h-status", "rejected")
            .header("anthropic-ratelimit-unified-5h-reset", &reset.to_string())
    })
    .await;
    let f = fixture();
    subscription(&f, "conn-quota", &mock.url);
    let request = json!({"model": MODEL, "max_tokens": 16, "messages": [{"role":"user","content":"hi"}]});
    let (status, _) = post(&f.app(), "/messages", &[], &request).await;
    assert_eq!(status, 429);
    let until = rate_limited_until(&f, "conn-quota").expect("the account is parked");
    assert!(
        (until.timestamp() - reset).abs() <= 2,
        "parked until {until}, reset is {reset}: not the generic 30 minute clamp"
    );
}

#[tokio::test]
async fn a_request_scoped_429_parks_nothing() {
    let mock = spawn_mock(|_, _| {
        Reply::json(429, r#"{"type":"error","error":{"type":"rate_limit_error","message":"This model is overloaded"}}"#)
    })
    .await;
    let f = fixture();
    subscription(&f, "conn-model", &mock.url);
    let request = json!({"model": MODEL, "max_tokens": 16, "messages": [{"role":"user","content":"hi"}]});
    let (status, _) = post(&f.app(), "/messages", &[], &request).await;
    assert_eq!(status, 429);
    assert!(rate_limited_until(&f, "conn-model").is_none(), "{}", f.connection_data("conn-model"));
}
