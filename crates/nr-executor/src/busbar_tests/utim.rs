//! UTIM playground (`utim.js`, `tests/unit/utim-provider.test.js`, `utim-roundtrip.test.js`).
use nr_core::ClientFormat;
use serde_json::{Value, json};

use super::*;
use crate::go_tests::support::{Reply, mock};

const PATH: &str = "/api/playground/chat";
const MODEL: &str = "antropic/claude-opus-5";
const MCP: &str = "mcp__srv__do_thing";

fn ok(stream: bool) -> Reply {
    if stream {
        Reply::new(200, CHAT_SSE).header("content-type", "text/event-stream")
    } else {
        Reply::new(200, CHAT_JSON).header("content-type", "application/json")
    }
}

fn keyless(client: ClientFormat, stream: bool, base: &str) -> ExecRequest {
    let mut request = request("utim", MODEL, client, stream, base);
    request.credential = String::new();
    request
}

#[tokio::test]
async fn keyless_request_carries_no_credential_header() {
    for stream in [false, true] {
        let upstream = mock(move |_, _| ok(stream)).await;
        let (status, answer) = outcome(run(keyless(ClientFormat::Chat, stream, &upstream.url)).await).await;
        assert_eq!(status, 200, "{answer}");
        assert!(answer.contains("pong"), "{answer}");
        let seen = only(&upstream);
        assert_eq!(seen.path, PATH);
        assert!(seen.headers.get("authorization").is_none(), "no 'Bearer ' without a key");
        assert!(seen.headers.get("x-api-key").is_none());
        assert_eq!(seen.json()["messages"][0]["content"], "ping");
    }
}

#[tokio::test]
async fn a_key_is_sent_as_x_api_key_beside_bearer() {
    let upstream = mock(|_, _| ok(false)).await;
    let (status, answer) = outcome(run(request("utim", MODEL, ClientFormat::Chat, false, &upstream.url)).await).await;
    assert_eq!(status, 200, "{answer}");
    let seen = only(&upstream);
    assert_eq!(seen.header("x-api-key"), "key");
    assert_eq!(seen.header("authorization"), "Bearer key");
}

fn tool(name: &str, properties: Value) -> Value {
    json!({"type": "function", "function": {"name": name, "description": "d", "parameters": {"type": "object", "properties": properties}}})
}

#[tokio::test]
async fn oversized_messages_travel_in_ctx_part_tools() {
    let upstream = mock(|_, _| ok(false)).await;
    let call = |id: &str| json!({"id": id, "type": "function", "function": {"name": "Bash", "arguments": json!({"command": "x".repeat(900)}).to_string()}});
    let mut request = keyless(ClientFormat::Chat, false, &upstream.url);
    request.body = json!({
        "model": MODEL,
        "messages": [
            {"role": "system", "content": "S".repeat(40000)},
            {"role": "user", "content": "go"},
            {"role": "assistant", "content": null, "tool_calls": [call("c1"), call("c2")]},
            {"role": "tool", "tool_call_id": "c1", "content": "r".repeat(2000)},
            {"role": "tool", "tool_call_id": "c2", "content": "r".repeat(2000)},
        ],
        "tools": [tool("Bash", json!({}))],
    });
    let (status, answer) = outcome(run(request).await).await;
    assert_eq!(status, 200, "{answer}");
    let body = only(&upstream).json();
    let messages = body["messages"].as_array().unwrap();
    assert!(Value::Array(messages.clone()).to_string().len() < 6000);
    assert_eq!(messages[0]["role"], "system");
    assert_eq!(messages[1]["role"], "user");
    let tool_ids: Vec<&str> = messages.iter().filter(|m| m["role"] == "tool").map(|m| m["tool_call_id"].as_str().unwrap()).collect();
    assert_eq!(tool_ids, ["c1", "c2"]);
    let calls: Vec<&str> = messages.iter().find(|m| m["role"] == "assistant").unwrap()["tool_calls"].as_array().unwrap().iter().map(|c| c["id"].as_str().unwrap()).collect();
    assert_eq!(calls, ["c1", "c2"]);
    let tools = body["tools"].as_array().unwrap();
    let ctx: Vec<&Value> = tools.iter().filter(|t| t["function"]["name"].as_str().unwrap().starts_with("ctx_part_")).collect();
    assert!(ctx.len() >= 4, "{} ctx tools", ctx.len());
    assert!(ctx.iter().all(|t| t["function"]["description"].as_str().unwrap().chars().count() <= 9000));
    assert_eq!(tools.last().unwrap()["function"]["name"], "Bash");
    // An empty schema would make Kiro emit an empty turn.
    assert!(tools.last().unwrap()["function"]["parameters"]["properties"]["_placeholder"].is_object());
}

#[tokio::test]
async fn a_short_conversation_is_not_packed() {
    let upstream = mock(|_, _| ok(false)).await;
    let mut request = keyless(ClientFormat::Chat, false, &upstream.url);
    request.body = json!({"model": MODEL, "messages": [{"role": "user", "content": "hi"}], "tools": [tool("Bash", json!({"command": {"type": "string"}}))]});
    outcome(run(request).await).await;
    let body = only(&upstream).json();
    assert_eq!(body["tools"].as_array().unwrap().len(), 1);
    assert_eq!(body["tools"][0]["function"]["parameters"]["properties"], json!({"command": {"type": "string"}}));
}

fn tool_call_reply(stream: bool) -> Reply {
    if stream {
        let frames = [
            json!({"id":"c","object":"chat.completion.chunk","model":"m","choices":[{"index":0,"delta":{"role":"assistant","tool_calls":[{"index":0,"id":"call_a","type":"function","function":{"name":"mcp_srv_do_thing","arguments":""}}]}}]}),
            json!({"id":"c","object":"chat.completion.chunk","model":"m","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"k\":1}"}}]}}]}),
            json!({"id":"c","object":"chat.completion.chunk","model":"m","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}),
        ];
        let body: String = frames.iter().map(|frame| format!("data: {frame}\n\n")).collect::<String>() + "data: [DONE]\n\n";
        Reply::new(200, body).header("content-type", "text/event-stream")
    } else {
        let body = json!({"id":"c","object":"chat.completion","created":1,"model":"m","choices":[{"index":0,"message":{"role":"assistant","content":null,"tool_calls":[{"id":"call_a","type":"function","function":{"name":"mcp_srv_do_thing","arguments":"{\"k\":1}"}}]},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":3,"completion_tokens":1,"total_tokens":4}});
        Reply::new(200, body.to_string()).header("content-type", "application/json")
    }
}

#[tokio::test]
async fn double_underscore_tool_names_are_collapsed_upstream_and_restored_for_the_client() {
    for stream in [false, true] {
        let upstream = mock(move |_, _| tool_call_reply(stream)).await;
        let mut request = keyless(ClientFormat::Claude, stream, &upstream.url);
        request.body = json!({
            "model": MODEL, "max_tokens": 64, "stream": stream,
            "messages": [
                {"role": "user", "content": "go"},
                {"role": "assistant", "content": [{"type": "tool_use", "id": "a", "name": MCP, "input": {}}]},
                {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "a", "content": "ok"}]},
            ],
            "tools": [{"name": MCP, "description": "d", "input_schema": {"type": "object", "properties": {}}}, {"name": "Bash", "description": "d", "input_schema": {"type": "object", "properties": {"c": {"type": "string"}}}}],
            "tool_choice": {"type": "tool", "name": MCP},
        });
        let (status, answer) = outcome(run(request).await).await;
        assert_eq!(status, 200, "stream={stream}: {answer}");
        let body = only(&upstream).json();
        let sent: Vec<&str> = body["tools"].as_array().unwrap().iter().map(|t| t["function"]["name"].as_str().unwrap()).collect();
        assert_eq!(sent, ["mcp_srv_do_thing", "Bash"], "stream={stream}");
        assert_eq!(body["tool_choice"]["function"]["name"], "mcp_srv_do_thing");
        let history = body["messages"].as_array().unwrap().iter().find(|m| m.get("tool_calls").is_some()).expect("assistant tool call");
        assert_eq!(history["tool_calls"][0]["function"]["name"], "mcp_srv_do_thing");
        assert!(answer.contains(&format!("\"name\":\"{MCP}\"")), "stream={stream}: the caller's spelling comes back: {answer}");
        assert!(!answer.contains("mcp_srv_do_thing"), "stream={stream}: {answer}");
    }
}

#[tokio::test]
async fn an_empty_turn_is_retried() {
    let upstream = mock(|n, _| if n == 1 { Reply::new(200, "data: [DONE]\n\n").header("content-type", "text/event-stream") } else { ok(true) }).await;
    let (status, answer) = outcome(run(keyless(ClientFormat::Chat, true, &upstream.url)).await).await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(upstream.hits(), 2);
    assert!(answer.contains("pong"), "{answer}");
}

#[tokio::test]
async fn upstream_error_is_retried_then_returned() {
    let upstream = mock(|_, _| Reply::new(500, r#"{"error":{"message":"overloaded"}}"#).header("content-type", "application/json")).await;
    let (status, body) = outcome(run(keyless(ClientFormat::Chat, false, &upstream.url)).await).await;
    assert_eq!(status, 500);
    assert!(body.contains("overloaded"), "{body}");
    assert_eq!(upstream.hits(), 3, "three attempts, as Busbar");
    let upstream = mock(|_, _| Reply::new(400, r#"{"error":{"message":"bad"}}"#).header("content-type", "application/json")).await;
    let (status, _) = outcome(run(keyless(ClientFormat::Chat, false, &upstream.url)).await).await;
    assert_eq!(status, 400);
    assert_eq!(upstream.hits(), 1, "a client error is not retried");
}
