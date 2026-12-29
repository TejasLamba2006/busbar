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
