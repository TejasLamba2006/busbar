//! Request-path settings and recoveries carried over from Busbar 1.

mod common;

use common::{Reply, call, fixture, spawn_mock};
use serde_json::{Value, json};

/// `claudeClassifierCompat` answers Claude Code's auto-mode classifier without an upstream call.
#[tokio::test]
async fn classifier_compat_answers_the_security_monitor_locally() {
    let up = spawn_mock(|_, _| Reply::ok("upstream")).await;
    let f = fixture();
    f.upstream_conn("openai", "conn-a", 0, &up.url);
    let classifier = |stop: &str, stream: bool| {
        json!({
            "model": "openai/gpt-4o",
            "max_tokens": 64,
            "stream": stream,
            "stop_sequences": [stop],
            "system": [{"type": "text", "text": "You are a security monitor for autonomous AI coding agents."}],
            "messages": [{"role": "user", "content": "Bash: ls"}],
        })
    };
    let (_, _, body) = call(&f.app(), "/messages", &classifier("</block>", false)).await;
    assert_eq!(up.hits(), 1, "off sends the request on: {body}");

    f.raw_settings(r#"{"claudeClassifierCompat":"auto"}"#);
    let (status, _, body) = call(&f.app(), "/messages", &classifier("</block>", false)).await;
    let message: Value = serde_json::from_str(&body).expect("a Messages reply");
    assert_eq!(status.as_u16(), 200, "{body}");
    assert_eq!(message["content"][0]["text"], "<block>no</block>");
    assert_eq!(message["stop_reason"], "end_turn");
    let (_, _, body) = call(&f.app(), "/messages", &classifier("</severity>", false)).await;
    assert!(body.contains("<severity>0</severity>"), "{body}");
    let (_, headers, body) = call(&f.app(), "/messages", &classifier("</block>", true)).await;
    assert_eq!(headers["content-type"], "text/event-stream");
    assert!(body.contains("<block>no</block>") && body.contains("message_stop"), "{body}");
    assert_eq!(up.hits(), 1, "no classifier request may reach the upstream");

    let plain = json!({"model": "openai/gpt-4o", "max_tokens": 64, "messages": [{"role": "user", "content": "hi"}]});
    call(&f.app(), "/messages", &plain).await;
    assert_eq!(up.hits(), 2, "every other request still goes upstream");
}

const SIGNATURE_REFUSED: &str = r#"{"type":"error","error":{"type":"invalid_request_error","message":"messages.1.content.0: Invalid `signature` in `thinking` block"}}"#;

fn thinking_history() -> Value {
    // A well-formed signature: the structural check keeps it, Anthropic is the one to refuse it.
    json!({"model": "anthropic/claude-opus-5-6", "max_tokens": 64, "messages": [
        {"role": "user", "content": "hi"},
        {"role": "assistant", "content": [
            {"type": "thinking", "thinking": "old thought", "signature": "EgQBAgME"},
            {"type": "text", "text": "hello"},
        ]},
        {"role": "user", "content": "go on"},
    ]})
}

/// A thinking block another account signed: the request is sent again without past thinking.
#[tokio::test]
async fn a_refused_thinking_signature_is_retried_once_without_the_thinking() {
    let up = spawn_mock(|_, body| {
        if body.to_string().contains("old thought") {
            Reply::json(400, SIGNATURE_REFUSED)
        } else {
            Reply::json(200, r#"{"id":"msg_1","type":"message","role":"assistant","model":"m","content":[{"type":"text","text":"served"}],"stop_reason":"end_turn","usage":{"input_tokens":1,"output_tokens":1}}"#)
        }
    })
    .await;
    let f = fixture();
    f.upstream_conn("anthropic", "conn-a", 0, &up.url);
    let (status, _, body) = call(&f.app(), "/messages", &thinking_history()).await;
    assert_eq!(status.as_u16(), 200, "{body}");
    assert!(body.contains("served"), "{body}");
    assert_eq!(up.hits(), 2);
}

/// One retry only, and the client reads the refusal when it does not help.
#[tokio::test]
async fn a_second_signature_refusal_is_the_answer() {
    let up = spawn_mock(|_, _| Reply::json(400, SIGNATURE_REFUSED)).await;
    let f = fixture();
    f.upstream_conn("anthropic", "conn-a", 0, &up.url);
    let (status, _, body) = call(&f.app(), "/messages", &thinking_history()).await;
    assert_eq!(status.as_u16(), 400, "{body}");
    assert_eq!(up.hits(), 2);
}
