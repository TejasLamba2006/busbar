mod common;

use common::{Reply, call, fixture, spawn_mock};
use serde_json::json;

// go: internal/handlers/chat/combo_stream_frame_test.go::TestStreamingComboFailureFramesUseRealNewlines
#[tokio::test]
async fn combo_failure_stream_uses_parseable_sse_frames() {
    let upstream = spawn_mock(|_, _| Reply::json(503, r#"{"error":{"code":"upstream_unavailable","message":"Provider unavailable. Try again."}}"#)).await;
    let f = fixture();
    f.upstream_conn("openai", "conn-fail", 0, &upstream.url);
    f.upstream_conn("deepseek", "conn-fail-2", 1, &upstream.url);
    f.combo(
        "stream-failure",
        &["openai/gpt-4o", "deepseek/deepseek-chat"],
        "fallback",
    );
    let (_, headers, body) = call(&f.app(), "/chat/completions", &json!({"model":"stream-failure","stream":true,"messages":[{"role":"user","content":"hi"}]})).await;
    assert!(!body.is_empty());
    assert!(
        !body.contains(r#"\n"#),
        "literal escaped newlines in {body:?}"
    );
    assert!(
        body.contains("\n\n"),
        "missing real SSE separator: {body:?}"
    );
    for event in body.split("\n\n").filter(|event| !event.trim().is_empty()) {
        assert!(event.starts_with("data: "), "invalid event {event:?}");
    }
    assert!(
        body.trim_end().is_empty() || body.ends_with("\n\n"),
        "unterminated stream {body:?}"
    );
    assert!(
        body.contains("upstream_unavailable") || body.contains("upstream_error"),
        "{body:?}"
    );
    assert!(headers.get("content-type").is_some());
}
