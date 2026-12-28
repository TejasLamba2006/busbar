mod common;

use axum::http::StatusCode;
use common::{Reply, fixture, spawn_mock};
use serde_json::{Value, json};

const HOPS: [[&str; 2]; 3] = [
    [
        r#"{"candidates":[{"content":{"role":"model","parts":[{"text":"part1 "}],"index":0}}],"usageMetadata":{"promptTokenCount":10,"candidatesTokenCount":1,"totalTokenCount":11}}"#,
        r#"{"candidates":[{"content":{"role":"model","parts":[{"text":"part2"}],"index":0},"finishReason":"CONTINUATION","continuationToken":"tok1"}],"usageMetadata":{"promptTokenCount":10,"candidatesTokenCount":2,"totalTokenCount":12}}"#,
    ],
    [
        r#"{"candidates":[{"content":{"role":"model","parts":[{"text":"part3"}],"index":0}}],"usageMetadata":{"promptTokenCount":10,"candidatesTokenCount":1,"totalTokenCount":11}}"#,
        r#"{"candidates":[{"content":{"role":"model","parts":[{"text":"part4"}],"index":0},"finishReason":"CONTINUATION","continuationToken":"tok2"}],"usageMetadata":{"promptTokenCount":10,"candidatesTokenCount":2,"totalTokenCount":12}}"#,
    ],
    [
        r#"{"candidates":[{"content":{"role":"model","parts":[{"text":"part5"}],"index":0}}],"usageMetadata":{"promptTokenCount":10,"candidatesTokenCount":1,"totalTokenCount":11}}"#,
        r#"{"candidates":[{"content":{"role":"model","parts":[{"text":"!"}],"index":0},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":10,"candidatesTokenCount":2,"totalTokenCount":12}}"#,
    ],
];

async fn run_stream(
    max_tokens: u64,
    fail_at: Option<usize>,
    hop_count: usize,
) -> (Vec<Value>, Vec<Value>) {
    let upstream = spawn_mock(move |n, _| {
        if fail_at == Some(n) {
            return Reply::json(400, r#"{"error":{"message":"bad continuation token"}}"#);
        }
        let hop = (n - 1).min(hop_count - 1);
        let body = format!("data: {}\n\ndata: {}\n\n", HOPS[hop][0], HOPS[hop][1]);
        Reply::json(200, &body).header("content-type", "text/event-stream")
    })
    .await;
    let f = fixture();
    f.insert_conn(
        "antigravity",
        "hydrogen",
        1,
        &json!({
            "accessToken":"hydrogen-token", "baseUrl":upstream.url, "projectId":"hydrogen-project",
            "providerSpecificData":{"projectId":"hydrogen-project"}
        })
        .to_string(),
    );
    let (status, _, body) = common::call(
        &f.app(),
        "/chat/completions",
        &json!({
            "model":"antigravity/gemini-4-hydrogen-high",
            "messages":[{"role":"user","content":"prove it"}],
            "stream":true,"max_tokens":max_tokens
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let frames = body
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .filter(|data| *data != "[DONE]")
        .filter_map(|data| serde_json::from_str::<Value>(data).ok())
        .collect();
    (frames, upstream.bodies.lock().clone())
}

fn deltas(frames: &[Value]) -> (String, Vec<String>) {
    let mut text = String::new();
    let mut reasons = Vec::new();
    for frame in frames {
        if let Some(choices) = frame["choices"].as_array() {
            for choice in choices {
                text.push_str(
                    choice
                        .pointer("/delta/content")
                        .and_then(Value::as_str)
                        .unwrap_or_default(),
                );
                if let Some(reason) = choice["finish_reason"]
                    .as_str()
                    .filter(|reason| !reason.is_empty())
                {
                    reasons.push(reason.to_owned());
                }
            }
        }
    }
    (text, reasons)
}

// go: internal/handlers/chat/gemini_long_decode_stream_test.go::TestE2E_GeminiHydrogen_LongDecodeStreamHops
#[tokio::test]
async fn e2e_hydrogen_stream_hops_replay_and_sum_usage() {
    let (frames, wire) = run_stream(262_144, None, 3).await;
    let (text, reasons) = deltas(&frames);
    assert_eq!(text, "part1 part2part3part4part5!");
    assert_eq!(reasons, ["stop"]);
    assert_eq!(wire.len(), 3);
    for (index, expected) in [None, Some("tok1"), Some("tok2")].into_iter().enumerate() {
        let envelope = &wire[index];
        let actual = envelope
            .pointer("/request/continuationToken")
            .and_then(Value::as_str);
        assert_eq!(actual, expected, "hop {} body: {envelope}", index + 1);
        assert_eq!(envelope["model"], "gemini-4-hydrogen-high");
    }
    let usage = frames
        .iter()
        .rev()
        .find_map(|frame| frame.get("usage"))
        .expect("final usage");
    assert_eq!(usage["completion_tokens"], 6);
    assert_eq!(usage["prompt_tokens"], 30);
}

// go: internal/handlers/chat/gemini_long_decode_stream_test.go::TestE2E_GeminiHydrogen_LongDecodeStreamHopFails
#[tokio::test]
async fn e2e_hydrogen_stream_hop_failure_truncates() {
    let (frames, wire) = run_stream(262_144, Some(3), 3).await;
    let (text, reasons) = deltas(&frames);
    assert_eq!(text, "part1 part2part3part4");
    assert_eq!(reasons, ["length"]);
    assert_eq!(wire.len(), 3);
    assert!(
        !frames
            .iter()
            .any(|frame| frame.to_string().contains("continuationToken"))
    );
}

// go: internal/handlers/chat/gemini_long_decode_stream_test.go::TestE2E_GeminiHydrogen_ShortStreamUntouched
#[tokio::test]
async fn e2e_hydrogen_short_stream_does_not_follow_token() {
    let (frames, wire) = run_stream(8192, None, 1).await;
    let (text, reasons) = deltas(&frames);
    assert_eq!(text, "part1 part2");
    assert_eq!(reasons, ["stop"]);
    assert_eq!(wire.len(), 1);
}
