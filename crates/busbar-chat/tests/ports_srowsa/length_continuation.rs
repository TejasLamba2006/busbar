//! `streamLengthContinuationEnabled` in the settings row reaches the executor through the chat route.

use serde_json::{Value, json};

use crate::common::{Reply, call, fixture, spawn_mock};

fn sse(frames: &[Value]) -> Reply {
    let mut body: String = frames.iter().map(|frame| format!("data: {frame}\n\n")).collect();
    body.push_str("data: [DONE]\n\n");
    Reply::json(200, &body).header("content-type", "text/event-stream")
}

fn delta(content: &str) -> Value {
    json!({"id":"c1","object":"chat.completion.chunk","model":"m","choices":[{"index":0,"delta":{"content":content}}]})
}

fn finish(reason: &str) -> Value {
    json!({"id":"c1","object":"chat.completion.chunk","model":"m","choices":[{"index":0,"delta":{},"finish_reason":reason}]})
}

async fn run(setting: &str) -> (usize, String) {
    let up = spawn_mock(|hit, _| {
        if hit == 1 {
            sse(&[delta("The quick brown fox jumps "), finish("length")])
        } else {
            sse(&[delta("brown fox jumps over the lazy dog."), finish("stop")])
        }
    })
    .await;
    let f = fixture();
    f.upstream_conn("openai", "conn-1", 1, &up.url);
    f.raw_settings(setting);
    let body = json!({"model":"openai/gpt-4o","stream":true,"messages":[{"role":"user","content":"tell me"}]});
    let (status, _, text) = call(&f.app(), "/chat/completions", &body).await;
    assert_eq!(status, 200, "{text}");
    (up.hits(), text)
}

#[tokio::test]
async fn the_settings_row_switches_length_continuation_on() {
    let (hits, text) = run(r#"{"streamLengthContinuationEnabled":true}"#).await;
    assert_eq!(hits, 2, "{text}");
    assert!(text.contains("lazy dog."), "{text}");
    assert!(!text.contains(r#""finish_reason":"length""#), "{text}");
}

#[tokio::test]
async fn a_length_stop_is_delivered_as_is_while_the_setting_is_off() {
    let (hits, text) = run("{}").await;
    assert_eq!(hits, 1, "{text}");
    assert!(text.contains(r#""finish_reason":"length""#), "{text}");
}
