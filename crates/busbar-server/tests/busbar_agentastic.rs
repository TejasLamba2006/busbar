//! Busbar 1.0.80: the Agentastic provider end to end and the OAuth callback relay guard, through
//! the production router against loopback upstreams.

#[path = "it/common.rs"]
mod common;

use axum::{
    body::Body,
    extract::ConnectInfo,
    http::{Method, Request},
};
use common::{Env, Reply, Upstream, chat_body, claude_messages_body, sse_data_lines};
use serde_json::{Value, json};
use std::net::SocketAddr;

/// A text delta and one tool call, as `/v1/responses` streams them.
const RESPONSES_SSE: &str = concat!(
    "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_1\",\"model\":\"agentastic:opus\",\"status\":\"in_progress\",\"output\":[]}}\n\n",
    "data: {\"type\":\"response.output_text.delta\",\"output_index\":0,\"delta\":\"Hello\"}\n\n",
    "data: {\"type\":\"response.output_item.added\",\"output_index\":1,\"item\":{\"type\":\"function_call\",\"id\":\"fc_1\",\"call_id\":\"call_1\",\"name\":\"lookup\",\"arguments\":\"\"}}\n\n",
    "data: {\"type\":\"response.function_call_arguments.delta\",\"output_index\":1,\"item_id\":\"fc_1\",\"delta\":\"{\\\"q\\\":1}\"}\n\n",
    "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\",\"model\":\"agentastic:opus\",\"status\":\"completed\",\"output\":[",
    "{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"Hello\"}]},",
    "{\"type\":\"function_call\",\"id\":\"fc_1\",\"call_id\":\"call_1\",\"name\":\"lookup\",\"arguments\":\"{\\\"q\\\":1}\"}],",
    "\"usage\":{\"input_tokens\":11,\"output_tokens\":7}}}\n\n",
);

async fn setup() -> (Env, Upstream) {
    let env = Env::new();
    let up = env.upstream(|_| Reply::sse(RESPONSES_SSE)).await;
    env.add_connection_data(
        "conn-ast",
        "agentastic",
        "Agentastic",
        json!({"accessToken": "ast-token", "baseUrl": format!("{}/v1/responses", up.url)}),
    );
    (env, up)
}

#[tokio::test]
async fn the_upstream_request_carries_the_cli_identity_and_reasoning_effort() {
    let (env, up) = setup().await;
    let mut body = chat_body("ast/agentastic:opus", false);
    body["reasoning_effort"] = json!("max");
    body["frequency_penalty"] = json!(0.5);
    body["messages"].as_array_mut().unwrap().insert(0, json!({"role": "system", "content": "be terse"}));
    env.post("/v1/chat/completions", &body).await.assert_status(200);

    let sent = up.last();
    assert_eq!((sent.method.as_str(), sent.path.as_str()), ("POST", "/v1/responses"));
    assert_eq!(sent.header("authorization"), "Bearer ast-token");
    assert_eq!(sent.header("originator"), "agentastic-tui");
    assert_eq!(sent.headers.get_all("user-agent").iter().count(), 1);
    assert_eq!(sent.header("user-agent"), "agentastic-tui/0.28.1");
    let session = sent.header("session-id");
    assert!(uuid_shaped(&session), "{session}");
    assert_eq!(sent.header("thread-id"), session);
    assert_eq!(sent.header("x-client-request-id"), session);
    assert_eq!(sent.header("x-codex-window-id"), format!("{session}:0"));
    assert!(uuid_shaped(&sent.header("x-codex-installation-id")));
    assert_eq!(sent.header("x-codex-exclude"), "tools,usage.attribution");
    assert_eq!(
        sent.header("x-codex-exclude-stream-fields"),
        "delta.sequence_number,reasoning.added.encrypted_content"
    );
    assert_eq!(sent.header("x-codex-beta-features"), "remote_compaction_v2");
    let metadata: Value = serde_json::from_str(&sent.header("x-codex-turn-metadata")).unwrap();
    assert_eq!(metadata["session_id"], session.as_str());
    assert_eq!(metadata["agent_name"], "/root");
    assert_eq!(metadata["request_kind"], "turn");
    assert_eq!(metadata["reasoning_effort"], "max");
    assert_eq!(metadata["model"], "agentastic:opus");

    let wire = sent.json();
    assert_eq!(wire["model"], "agentastic:opus");
    assert_eq!(wire["stream"], true);
    assert_eq!(wire["store"], false);
    assert_eq!(wire["reasoning"]["effort"], "max");
    assert_eq!(wire["instructions"], "be terse");
    assert_eq!(wire["prompt_cache_key"], session.as_str());
    assert_eq!(wire["input"][0]["content"][0]["type"], "input_text");
    assert!(wire.get("messages").is_none() && wire.get("frequency_penalty").is_none(), "{wire}");
    assert_eq!(wire["client_metadata"]["turn_id"], metadata["turn_id"]);
    assert_eq!(wire["client_metadata"]["originator"], "agentastic-tui");
}

fn uuid_shaped(value: &str) -> bool {
    value.len() == 36 && value.bytes().filter(|b| *b == b'-').count() == 4
}

#[tokio::test]
async fn a_bare_agentastic_id_is_routed_and_a_chat_client_gets_json() {
    let (env, up) = setup().await;
    let res = env.post("/v1/chat/completions", &chat_body("agentastic:opus", false)).await;
    res.assert_status(200);
    let answer = res.json();
    assert_eq!(answer["choices"][0]["message"]["content"], "Hello", "{answer}");
    assert_eq!(answer["choices"][0]["message"]["tool_calls"][0]["function"]["name"], "lookup");
    assert_eq!(answer["choices"][0]["finish_reason"], "tool_calls");
    assert_eq!(up.last().json()["model"], "agentastic:opus");
}

#[tokio::test]
async fn a_chat_client_gets_a_chat_stream_with_the_tool_call() {
    let (env, _up) = setup().await;
    let res = env.post("/v1/chat/completions", &chat_body("ast/agentastic:opus", true)).await;
    res.assert_status(200);
    let lines = sse_data_lines(&res.text());
    assert_eq!(lines.last().map(String::as_str), Some("[DONE]"), "{lines:?}");
    let chunks: Vec<Value> = lines.iter().filter_map(|line| serde_json::from_str(line).ok()).collect();
    let text: String = chunks
        .iter()
        .filter_map(|c| c["choices"][0]["delta"]["content"].as_str())
        .collect();
    assert_eq!(text, "Hello");
    assert!(
        chunks.iter().any(|c| c["choices"][0]["delta"]["tool_calls"][0]["function"]["name"] == "lookup"),
        "{lines:?}"
    );
    assert!(chunks.iter().any(|c| c["choices"][0]["finish_reason"] == "tool_calls"), "{lines:?}");
}

#[tokio::test]
async fn a_claude_client_gets_messages_json_and_events() {
    let (env, up) = setup().await;
    let res = env.post("/v1/messages", &claude_messages_body("ast/agentastic:opus", false)).await;
    res.assert_status(200);
    let answer = res.json();
    assert_eq!(answer["type"], "message", "{answer}");
    assert_eq!(answer["content"][0]["text"], "Hello", "{answer}");
    assert!(answer["content"].as_array().unwrap().iter().any(|b| b["type"] == "tool_use" && b["name"] == "lookup"));
    let wire = up.last().json();
    assert_eq!(wire["instructions"], "be terse");
    assert_eq!(wire["input"][0]["content"][0]["text"], "Summarize the Go memory model.");

    let res = env.post("/v1/messages", &claude_messages_body("ast/agentastic:opus", true)).await;
    res.assert_status(200);
    let events = res.text();
    for want in ["message_start", "text_delta", "Hello", "tool_use", "input_json_delta", "message_stop"] {
        assert!(events.contains(want), "missing {want}: {events}");
    }
}

#[tokio::test]
async fn no_account_is_a_clear_error_and_nothing_is_dialled() {
    let env = Env::new();
    let res = env.post("/v1/chat/completions", &chat_body("ast/agentastic:opus", false)).await;
    // The gateway's answer for every provider without an account.
    res.assert_status(502);
    assert!(res.error_message().contains("no active connections for provider: agentastic"), "{}", res.trunc());
}

/// A request to the relay as `peer` would send it, with no credential of any kind.
async fn relay(env: &Env, method: Method, uri: &str, peer: &str, headers: &[(&str, &str)], body: &str) -> (u16, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json");
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let mut request = request.body(Body::from(body.to_owned())).unwrap();
    request
        .extensions_mut()
        .insert(ConnectInfo(peer.parse::<SocketAddr>().unwrap()));
    let res = env.send(request).await;
    (res.status, serde_json::from_slice(&res.body).unwrap_or(Value::Null))
}

#[tokio::test]
async fn only_a_local_popup_may_write_the_relay_and_only_the_dashboard_may_read_it() {
    let env = Env::new();
    const LOCAL: &str = "127.0.0.1:40000";
    let body = r#"{"state":"relay-s1","code":"c-1"}"#;
    let post = |peer: &'static str, headers: &'static [(&'static str, &'static str)]| {
        relay(&env, Method::POST, "/api/oauth/relay", peer, headers, body)
    };
    // Refused: remote peer, forwarded by a proxy, or sent by a foreign page.
    assert_eq!(post("203.0.113.7:40000", &[]).await.0, 401);
    assert_eq!(post(LOCAL, &[("x-forwarded-for", "203.0.113.7")]).await.0, 401);
    assert_eq!(post(LOCAL, &[("x-real-ip", "203.0.113.7")]).await.0, 401);
    assert_eq!(post(LOCAL, &[("origin", "https://evil.example")]).await.0, 403);
    // Reading needs the dashboard even from loopback.
    let read = "/api/oauth/relay?state=relay-s1";
    assert_eq!(relay(&env, Method::GET, read, LOCAL, &[], "").await.0, 401);

    assert_eq!(post(LOCAL, &[("origin", "http://127.0.0.1:20128")]).await.0, 200);
    let key = format!("Bearer {}", env.api_key);
    assert_eq!(relay(&env, Method::GET, read, LOCAL, &[("authorization", &key)], "").await.0, 401, "a key is not the owner");
    let cli = [(busbar_auth::CLI_TOKEN_HEADER, env.state.auth.cli_token.as_ref())];
    let (status, got) = relay(&env, Method::GET, read, LOCAL, &cli, "").await;
    assert_eq!((status, &got), (200, &json!({"state": "relay-s1", "code": "c-1"})));
    let (_, again) = relay(&env, Method::GET, read, LOCAL, &cli, "").await;
    assert_eq!(again, json!({"pending": true}), "an entry is handed out once");

    let (status, _) = relay(&env, Method::POST, "/api/oauth/relay", LOCAL, &[], r#"{"state":"x"}"#).await;
    assert_eq!(status, 400, "a result is required");
}
