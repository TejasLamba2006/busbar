mod common;

use common::{Reply, call, chat, fixture, spawn_mock};
use serde_json::json;
use std::time::Duration;

fn settings_timeout(f: &common::Fixture, combo: &str, millis: i64) {
    f.raw_settings(&serde_json::json!({"comboStrategies": {combo: {"strategy": "fallback", "firstTokenTimeoutMs": millis}}}).to_string());
}

fn stream_reply(content: &'static str) -> Reply {
    Reply::json(200, &format!("data: {{\"choices\":[{{\"delta\":{{\"content\":\"{content}\"}}}}]}}\n\ndata: [DONE]\n\n")).header("content-type", "text/event-stream")
}

// go: internal/handlers/chat/combo_first_response_failover_test.go::TestComboChat_FirstResponseWindowHeaderFirstPassCompletes
#[tokio::test]
async fn healthy_first_stream_is_not_abandoned_after_first_content() {
    let first =
        spawn_mock(|_, _| stream_reply("start finish").after(Duration::from_millis(300))).await;
    let second = spawn_mock(|_, _| Reply::json(500, "must not reach second member")).await;
    let f = fixture();
    f.upstream_conn("openai", "conn-first", 0, &first.url);
    f.upstream_conn("openai", "conn-second", 1, &second.url);
    f.combo(
        "first-response",
        &["openai/gpt-4o", "openai/gpt-4o-mini"],
        "fallback",
    );
    settings_timeout(&f, "first-response", 50);
    let (status, _, body) = call(&f.app(), "/chat/completions", &json!({"model":"first-response","stream":true,"messages":[{"role":"user","content":"hi"}]})).await;
    assert_eq!(status, 200, "{body}");
    assert!(
        body.contains("start finish") && body.contains("[DONE]"),
        "{body}"
    );
    assert_eq!(second.hits(), 0);
}

// go: internal/handlers/chat/combo_first_response_failover_test.go::TestComboChat_FirstResponseWindowStallSwitchesToNextMember
#[tokio::test]
async fn first_stream_stall_advances_to_next_member() {
    let first =
        spawn_mock(|_, _| stream_reply("slow answer").after(Duration::from_millis(300))).await;
    let second = spawn_mock(|_, _| stream_reply("fast answer")).await;
    let f = fixture();
    f.upstream_conn("openai", "conn-first", 0, &first.url);
    f.upstream_conn("openai", "conn-second", 1, &second.url);
    f.repo
        .lock_connection_model("conn-first", "gpt-4o-mini", 600, 0)
        .expect("lock first account for sibling model");
    f.combo(
        "stall-next",
        &["openai/gpt-4o", "openai/gpt-4o-mini"],
        "fallback",
    );
    settings_timeout(&f, "stall-next", 50);
    let (status, _, body) = call(
        &f.app(),
        "/chat/completions",
        &json!({"model":"stall-next","stream":true,"messages":[{"role":"user","content":"hi"}]}),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("fast answer"), "{body}");
    assert!(!body.contains("slow answer"), "{body}");
}

// go: internal/handlers/chat/combo_first_response_failover_test.go::TestComboChat_FirstResponseWindowAllMembersStalledNoDeadlock
#[tokio::test]
async fn stalled_first_and_last_member_eventually_return_last_answer() {
    let first =
        spawn_mock(|_, _| stream_reply("stalled answer").after(Duration::from_millis(300))).await;
    let last =
        spawn_mock(|_, _| stream_reply("last member answer").after(Duration::from_millis(100)))
            .await;
    let f = fixture();
    f.upstream_conn("openai", "conn-first", 0, &first.url);
    f.upstream_conn("deepseek", "conn-last", 1, &last.url);
    f.combo(
        "last-answer",
        &["openai/gpt-4o", "deepseek/deepseek-chat"],
        "fallback",
    );
    settings_timeout(&f, "last-answer", 50);
    let (status, _, body) = call(
        &f.app(),
        "/chat/completions",
        &json!({"model":"last-answer","stream":true,"messages":[{"role":"user","content":"hi"}]}),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("last member answer"), "{body}");
    assert!(!body.contains("stalled answer"), "{body}");
}

// go: internal/handlers/chat/combo_first_response_failover_test.go::TestComboChat_FirstResponseWindowLastMemberNotAbandoned
#[tokio::test]
async fn single_streaming_combo_member_keeps_global_deadline() {
    let only =
        spawn_mock(|_, _| stream_reply("single member answer").after(Duration::from_millis(120)))
            .await;
    let f = fixture();
    f.upstream_conn("openai", "conn-only", 0, &only.url);
    f.combo("only-member", &["openai/gpt-4o"], "fallback");
    settings_timeout(&f, "only-member", 50);
    let (status, _, body) = call(
        &f.app(),
        "/chat/completions",
        &json!({"model":"only-member","stream":true,"messages":[{"role":"user","content":"hi"}]}),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("single member answer"), "{body}");
}

// go: internal/handlers/chat/combo_first_response_failover_test.go::TestComboChat_FirstResponseWindowNonStreamUnchanged
#[tokio::test]
async fn nonstreaming_member_is_not_cut_off_by_first_token_timeout() {
    let first =
        spawn_mock(|_, _| Reply::ok("nonstream answer").after(Duration::from_millis(120))).await;
    let second = spawn_mock(|_, _| Reply::json(500, "must not reach second member")).await;
    let f = fixture();
    f.upstream_conn("openai", "conn-first", 0, &first.url);
    f.upstream_conn("openai", "conn-second", 1, &second.url);
    f.combo(
        "nonstream",
        &["openai/gpt-4o", "openai/gpt-4o-mini"],
        "fallback",
    );
    settings_timeout(&f, "nonstream", 50);
    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("nonstream")).await;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("nonstream answer"), "{body}");
    assert_eq!(second.hits(), 0);
}
