//! OpenAI/Anthropic/Responses-compatible mock upstream, a port of
//! 9router-go `benchmark/mock_upstream.go` (same payloads, same 5 ms latency).

use std::time::Duration;

use axum::{
    Router,
    body::{Body, Bytes},
    http::{HeaderMap, StatusCode, header},
    response::Response,
    routing::post,
};
use serde_json::Value;

const LATENCY: Duration = Duration::from_millis(5);

fn sse(frames: &[(&str, &str)]) -> Response {
    let mut out = String::new();
    for (event, data) in frames {
        if !event.is_empty() {
            out.push_str("event: ");
            out.push_str(event);
            out.push('\n');
        }
        out.push_str("data: ");
        out.push_str(data);
        out.push_str("\n\n");
    }
    Response::builder()
        .header(header::CONTENT_TYPE, "text/event-stream")
        .header(header::CACHE_CONTROL, "no-cache")
        .body(Body::from(out))
        .expect("static response")
}

fn json(body: String) -> Response {
    Response::builder()
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body))
        .expect("static response")
}

fn bad() -> Response {
    Response::builder()
        .status(StatusCode::BAD_REQUEST)
        .body(Body::from("invalid mock request"))
        .expect("static response")
}

fn wants_stream(body: &Value, headers: &HeaderMap, query: Option<&str>) -> bool {
    body.get("stream").and_then(Value::as_bool).unwrap_or(false)
        || query.is_some_and(|q| q.split('&').any(|kv| kv == "stream=true"))
        || headers.get(header::ACCEPT).is_some_and(|v| v == "text/event-stream")
}

fn has_tools(body: &Value) -> bool {
    body.get("tools").and_then(Value::as_array).is_some_and(|t| !t.is_empty())
}

fn reasoning(body: &Value) -> bool {
    body.get("reasoning_effort").is_some() || body.get("reasoning").is_some() || body.get("thinking").is_some()
}

async fn chat(uri: axum::http::Uri, headers: HeaderMap, raw: Bytes) -> Response {
    let Ok(body) = serde_json::from_slice::<Value>(&raw) else { return bad() };
    let (tools, think) = (has_tools(&body), reasoning(&body));
    tokio::time::sleep(LATENCY).await;
    if wants_stream(&body, &headers, uri.query()) {
        let mut frames = Vec::new();
        if think {
            frames.push(("", r#"{"id":"mock-1","choices":[{"delta":{"reasoning_content":"thinking..."},"index":0}],"model":"mock-model"}"#));
        }
        frames.push(("", r#"{"id":"mock-1","choices":[{"delta":{"role":"assistant","content":""},"index":0}],"model":"mock-model"}"#));
        if tools {
            frames.push(("", r#"{"id":"mock-1","choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_mock_1","type":"function","function":{"name":"mock_tool","arguments":"{\"city\":\"Paris\"}"}}]},"index":0}],"model":"mock-model"}"#));
            frames.push(("", r#"{"id":"mock-1","choices":[{"delta":{},"finish_reason":"tool_calls","index":0}],"model":"mock-model"}"#));
        } else {
            frames.push(("", r#"{"id":"mock-1","choices":[{"delta":{"content":"Hello"},"index":0}],"model":"mock-model"}"#));
            frames.push(("", r#"{"id":"mock-1","choices":[{"delta":{"content":" world"},"index":0}],"model":"mock-model"}"#));
            frames.push(("", r#"{"id":"mock-1","choices":[{"delta":{},"finish_reason":"stop","index":0}],"model":"mock-model"}"#));
        }
        frames.push(("", "[DONE]"));
        return sse(&frames);
    }
    let message = if think {
        r#"{"role":"assistant","content":"Hello world","reasoning_content":"thinking..."}"#
    } else {
        r#"{"role":"assistant","content":"Hello world"}"#
    };
    let (finish, calls) = if tools {
        ("tool_calls", r#","tool_calls":[{"id":"call_mock_1","type":"function","function":{"name":"mock_tool","arguments":"{\"city\":\"Paris\"}"}}]"#)
    } else {
        ("stop", "")
    };
    let message = format!("{}{calls}}}", &message[..message.len() - 1]);
    json(format!(
        r#"{{"id":"mock-1","object":"chat.completion","choices":[{{"message":{message},"finish_reason":"{finish}","index":0}}],"model":"mock-model","usage":{{"prompt_tokens":10,"completion_tokens":2,"total_tokens":12}}}}"#
    ))
}

async fn messages(raw: Bytes) -> Response {
    let Ok(body) = serde_json::from_slice::<Value>(&raw) else { return bad() };
    let tools = has_tools(&body);
    tokio::time::sleep(LATENCY).await;
    if body.get("stream").and_then(Value::as_bool).unwrap_or(false) {
        let mut frames = vec![(
            "message_start",
            r#"{"type":"message_start","message":{"id":"mock-msg-1","type":"message","role":"assistant","model":"mock-model","content":[],"stop_reason":null,"stop_sequence":null,"usage":{"input_tokens":10,"output_tokens":0}}}"#,
        )];
        if tools {
            frames.push(("content_block_start", r#"{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_mock_1","name":"mock_tool","input":{}}}"#));
            frames.push(("content_block_delta", r#"{"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"city\":\"Paris\"}"}}"#));
        } else {
            frames.push(("content_block_start", r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#));
            frames.push(("content_block_delta", r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hello world"}}"#));
        }
        frames.push(("content_block_stop", r#"{"type":"content_block_stop","index":0}"#));
        frames.push(("message_delta", r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":2}}"#));
        frames.push(("message_stop", r#"{"type":"message_stop"}"#));
        return sse(&frames);
    }
    let content = if tools {
        r#"[{"type":"tool_use","id":"toolu_mock_1","name":"mock_tool","input":{"city":"Paris"}}]"#
    } else {
        r#"[{"type":"text","text":"Hello world"}]"#
    };
    json(format!(
        r#"{{"id":"mock-msg-1","type":"message","role":"assistant","content":{content},"model":"mock-model","stop_reason":"end_turn","usage":{{"input_tokens":10,"output_tokens":2}}}}"#
    ))
}

async fn responses(uri: axum::http::Uri, headers: HeaderMap, raw: Bytes) -> Response {
    let Ok(body) = serde_json::from_slice::<Value>(&raw) else { return bad() };
    tokio::time::sleep(LATENCY).await;
    if wants_stream(&body, &headers, uri.query()) {
        return sse(&[
            ("response.created", r#"{"type":"response.created","response":{"id":"resp_mock-1","object":"response","status":"in_progress","model":"mock-model","output":[]}}"#),
            ("response.output_text.delta", r#"{"type":"response.output_text.delta","delta":"Hello world"}"#),
            ("response.completed", r#"{"type":"response.completed","response":{"id":"resp_mock-1","object":"response","status":"completed","model":"mock-model","output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Hello world"}]}],"usage":{"input_tokens":10,"output_tokens":2,"total_tokens":12}}}"#),
        ]);
    }
    json(r#"{"id":"resp_mock-1","object":"response","status":"completed","model":"mock-model","output":[{"id":"msg_mock_1","type":"message","role":"assistant","content":[{"type":"output_text","text":"Hello world"}]}],"usage":{"input_tokens":10,"output_tokens":2,"total_tokens":12}}"#.to_owned())
}

async fn models() -> Response {
    json(r#"{"object":"list","data":[{"id":"mock-model","object":"model","owned_by":"mock"}]}"#.to_owned())
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let port: u16 = std::env::var("MOCK_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(20199);
    let app = Router::new()
        .route("/v1/chat/completions", post(chat))
        .route("/chat/completions", post(chat))
        .route("/v1/messages", post(messages))
        .route("/v1/responses", post(responses))
        .route("/v1/models", axum::routing::get(models))
        .route("/models", axum::routing::get(models));
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;
    println!("Mock upstream listening on 127.0.0.1:{port}");
    axum::serve(listener, app).await
}
