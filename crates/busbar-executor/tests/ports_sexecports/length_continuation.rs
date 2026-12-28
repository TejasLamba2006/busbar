//! `internal/handlers/chat/stream_recovery_lane_test.go::TestForwardRequest_LengthContinuationExtends`
//! and the opt-in / bounds around it, driven through `OpenAiExecutor`.

use std::{
    sync::{Arc, Mutex},
    time::Instant,
};

use axum::{Router, body::Bytes, extract::State, response::Response, routing::post};
use futures::StreamExt;
use busbar_core::ClientFormat;
use busbar_executor::{ExecBody, ExecRequest, Executor, OpenAiExecutor, Upstream};
use busbar_providers::registry::{AuthScheme, ProviderFormat};
use serde_json::{Map, Value, json};

type Seen = Arc<Mutex<Vec<Value>>>;

fn sse(frames: &[Value], done: bool) -> String {
    let mut out: String = frames.iter().map(|frame| format!("data: {frame}\n\n")).collect();
    if done {
        out.push_str("data: [DONE]\n\n");
    }
    out
}

fn delta(content: &str) -> Value {
    json!({"id":"c1","object":"chat.completion.chunk","model":"m","choices":[{"index":0,"delta":{"content":content}}]})
}

fn finish(reason: &str, usage: Value) -> Value {
    json!({"id":"c1","object":"chat.completion.chunk","model":"m","choices":[{"index":0,"delta":{},"finish_reason":reason}],"usage":usage})
}

/// Answers the first request with `first` and every later one with `second`.
async fn upstream(first: String, second: String) -> (String, Seen) {
    let seen: Seen = Arc::default();
    let replies = Arc::new((first, second));
    async fn handler(
        State((seen, replies)): State<(Seen, Arc<(String, String)>)>,
        body: Bytes,
    ) -> Response {
        let mut seen = seen.lock().unwrap();
        seen.push(serde_json::from_slice(&body).unwrap());
        let text = if seen.len() == 1 { &replies.0 } else { &replies.1 };
        Response::builder()
            .header("content-type", "text/event-stream")
            .body(axum::body::Body::from(text.clone()))
            .unwrap()
    }
    let app = Router::new()
        .route("/v1/chat/completions", post(handler))
        .with_state((seen.clone(), replies));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{address}/v1/chat/completions"), seen)
}

fn request(url: &str, body: Value, continuation: bool) -> ExecRequest {
    let mut conn_data = Map::new();
    conn_data.insert("allowPrivateNetworking".into(), Value::Bool(true));
    ExecRequest {
        provider: "openai".into(),
        model: "m".into(),
        upstream: Upstream {
            url: url.into(),
            format: ProviderFormat::OpenAi,
            auth_header: None,
            auth_scheme: AuthScheme::Bearer,
            headers: Vec::new(),
        },
        credential: "key".into(),
        body,
        stream: true,
        client_format: ClientFormat::Chat,
        stream_recovery_enabled: false,
        stream_length_continuation_enabled: continuation,
        connection_id: String::new(),
        auth_type: String::new(),
        api_key_id: String::new(),
        session_id: String::new(),
        conn_data,
        proxy_url: None,
        started: Instant::now(),
    }
}

async fn run(req: ExecRequest) -> String {
    let response = OpenAiExecutor.execute(req).await.expect("executor result");
    let ExecBody::Stream(mut stream) = response.body else {
        panic!("expected a stream");
    };
    let mut out = Vec::new();
    while let Some(chunk) = stream.next().await {
        out.extend_from_slice(&chunk.expect("stream chunk"));
    }
    String::from_utf8(out).unwrap()
}

fn frames(text: &str) -> Vec<Value> {
    text.split("\n\n")
        .filter_map(|event| event.trim().strip_prefix("data:"))
        .filter_map(|data| serde_json::from_str(data.trim()).ok())
        .collect()
}

fn content(text: &str) -> String {
    frames(text)
        .iter()
        .filter_map(|frame| frame.pointer("/choices/0/delta/content")?.as_str().map(str::to_owned))
        .collect()
}

fn reasons(text: &str) -> Vec<String> {
    frames(text)
        .iter()
        .filter_map(|frame| frame.pointer("/choices/0/finish_reason")?.as_str().map(str::to_owned))
        .collect()
}

fn mock_replies() -> (String, String) {
    let first = sse(
        &[
            delta("The quick brown fox jumps "),
            finish("length", json!({"prompt_tokens":10,"completion_tokens":6,"total_tokens":16})),
        ],
        true,
    );
    let second = sse(
        &[
            delta("brown fox jumps over the lazy dog."),
            finish("stop", json!({"prompt_tokens":14,"completion_tokens":8,"total_tokens":22})),
        ],
        true,
    );
    (first, second)
}

// go: internal/handlers/chat/stream_recovery_lane_test.go::TestForwardRequest_LengthContinuationExtends
#[tokio::test]
async fn a_length_stop_is_extended_once_and_settled_as_one_terminal() {
    let (first, second) = mock_replies();
    let (url, seen) = upstream(first, second).await;
    let body = json!({"model":"m","stream":true,"messages":[{"role":"user","content":"tell me"}]});
    let text = run(request(&url, body, true)).await;

    assert_eq!(content(&text), "The quick brown fox jumps over the lazy dog.");
    assert_eq!(reasons(&text), ["stop"], "{text}");
    assert_eq!(text.matches("[DONE]").count(), 1);
    let usage = frames(&text)
        .iter()
        .find_map(|frame| frame.get("usage").cloned())
        .expect("summed usage frame");
    assert_eq!(usage["completion_tokens"], 14);
    assert_eq!(usage["total_tokens"], 38);

    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    let messages = seen[1]["messages"].as_array().unwrap();
    assert_eq!(messages.last().unwrap()["role"], "assistant");
    assert_eq!(messages.last().unwrap()["content"], "The quick brown fox jumps ");
    assert_eq!(seen[1]["max_tokens"], 2048);
}

#[tokio::test]
async fn a_length_stop_passes_through_unchanged_when_the_switch_is_off() {
    let (first, second) = mock_replies();
    let (url, seen) = upstream(first, second).await;
    let body = json!({"model":"m","stream":true,"messages":[{"role":"user","content":"tell me"}]});
    let text = run(request(&url, body, false)).await;

    assert_eq!(content(&text), "The quick brown fox jumps ");
    assert_eq!(reasons(&text), ["length"]);
    assert_eq!(seen.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn an_extension_that_does_not_echo_the_seam_is_dropped_and_the_length_stop_delivered() {
    let first = sse(
        &[
            delta("The quick brown fox jumps "),
            finish("length", json!({"completion_tokens":6})),
        ],
        true,
    );
    let restart = sse(&[delta("Once upon a time"), finish("stop", json!({"completion_tokens":4}))], true);
    let (url, seen) = upstream(first, restart).await;
    let body = json!({"model":"m","stream":true,"messages":[{"role":"user","content":"tell me"}]});
    let text = run(request(&url, body, true)).await;

    assert_eq!(content(&text), "The quick brown fox jumps ");
    assert_eq!(reasons(&text), ["length"]);
    assert_eq!(seen.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn a_limit_the_client_already_spent_is_never_extended() {
    let (first, second) = mock_replies();
    let (url, seen) = upstream(first, second).await;
    let body = json!({"model":"m","stream":true,"max_tokens":6,"messages":[{"role":"user","content":"tell me"}]});
    let text = run(request(&url, body, true)).await;

    assert_eq!(reasons(&text), ["length"]);
    assert_eq!(seen.lock().unwrap().len(), 1);
}
