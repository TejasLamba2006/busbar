mod common;

use common::{Reply, call, fixture, spawn_mock};
use serde_json::json;
use std::time::Duration;

fn set_first_token_timeout(f: &common::Fixture, name: &str, millis: i64) {
    f.raw_settings(&serde_json::json!({"comboStrategies": {name: {"strategy": "fallback", "firstTokenTimeoutMs": millis}}}).to_string());
}

fn sse(content: &'static str) -> Reply {
    Reply::json(200, &format!("data: {{\"choices\":[{{\"delta\":{{\"content\":\"{content}\"}}}}]}}\n\ndata: [DONE]\n\n")).header("content-type", "text/event-stream")
}

// go: internal/handlers/chat/combo_first_token_timeout_test.go::TestComboChat_FirstTokenTimeoutAdvancesToNextModel
#[tokio::test]
async fn first_token_timeout_advances_to_next_member() {
    let slow = spawn_mock(|_, _| sse("slow").after(Duration::from_millis(250))).await;
    let fast = spawn_mock(|_, _| sse("fast answer")).await;
    let f = fixture();
    f.upstream_conn("openai", "conn-slow", 0, &slow.url);
    f.upstream_conn("deepseek", "conn-fast", 1, &fast.url);
    f.combo(
        "token-timeout",
        &["openai/gpt-4o", "deepseek/deepseek-chat"],
        "fallback",
    );
    set_first_token_timeout(&f, "token-timeout", 50);
    let (status, _, body) = call(
        &f.app(),
        "/chat/completions",
        &json!({"model":"token-timeout","stream":true,"messages":[{"role":"user","content":"hi"}]}),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("fast answer"), "{body}");
    assert!(!body.contains("slow"), "{body}");
}

// go: internal/handlers/chat/combo_first_token_timeout_test.go::TestComboChat_FirstTokenTimeoutIgnoredOnLastMember
#[tokio::test]
async fn first_token_timeout_does_not_cancel_last_member() {
    let last = spawn_mock(|_, _| sse("last member answer").after(Duration::from_millis(120))).await;
    let f = fixture();
    f.upstream_conn("openai", "conn-only", 0, &last.url);
    f.combo("only", &["openai/gpt-4o"], "fallback");
    set_first_token_timeout(&f, "only", 50);
    let (status, _, body) = call(
        &f.app(),
        "/chat/completions",
        &json!({"model":"only","stream":true,"messages":[{"role":"user","content":"hi"}]}),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("last member answer"), "{body}");
}

// go: internal/handlers/chat/combo_first_token_timeout_test.go::TestComboChat_FirstTokenArrivesBeforeTimeoutLetsStreamComplete
#[tokio::test]
async fn first_token_before_timeout_completes_stream() {
    let first = spawn_mock(|_, _| sse("start finish")).await;
    let unreachable = spawn_mock(|_, _| Reply::json(500, "must not be used")).await;
    let f = fixture();
    f.upstream_conn("openai", "conn-first", 0, &first.url);
    f.upstream_conn("deepseek", "conn-unused", 1, &unreachable.url);
    f.combo(
        "token-ready",
        &["openai/gpt-4o", "deepseek/deepseek-chat"],
        "fallback",
    );
    // Far above the mock's answer time, so a busy machine cannot run into it.
    set_first_token_timeout(&f, "token-ready", 10_000);
    let (status, _, body) = call(
        &f.app(),
        "/chat/completions",
        &json!({"model":"token-ready","stream":true,"messages":[{"role":"user","content":"hi"}]}),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert!(
        body.contains("start finish") && body.contains("[DONE]"),
        "{body}"
    );
    assert_eq!(unreachable.hits(), 0);
}
