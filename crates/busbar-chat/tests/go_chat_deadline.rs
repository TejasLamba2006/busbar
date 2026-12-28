mod common;

use std::time::{Duration, Instant};

use common::{Reply, call, chat, fixture, spawn_mock};
use serde_json::json;

// go: internal/handlers/chat/deadline_test.go::TestTotalRequestTimeoutReadsSetting
#[test]
fn total_request_timeout_reads_setting() {
    let f = fixture();
    assert_eq!(
        f.state.total_request_timeout(&busbar_db::repo::RequestMemo::new()),
        None,
        "unset setting resolved to a bound"
    );
    f.raw_settings(r#"{"totalRequestTimeoutMs":1500}"#);
    assert_eq!(
        f.state.total_request_timeout(&busbar_db::repo::RequestMemo::new()),
        Some(Duration::from_millis(1500))
    );
    f.raw_settings(r#"{"totalRequestTimeoutMs":0}"#);
    assert_eq!(
        f.state.total_request_timeout(&busbar_db::repo::RequestMemo::new()),
        None,
        "an explicit zero resolved to a bound"
    );
}

// go: internal/handlers/chat/deadline_behaviour_test.go::TestTotalRequestTimeoutCutsHungUpstream
// go: internal/handlers/chat/deadline_test.go::TestWithTotalRequestDeadline
#[tokio::test]
async fn total_request_timeout_cuts_hung_upstream() {
    let hung = spawn_mock(|_, _| Reply::ok("never").after(Duration::from_secs(30))).await;
    let f = fixture();
    f.upstream_conn("deepseek", "conn-1", 0, &hung.url);
    f.raw_settings(r#"{"totalRequestTimeoutMs":300}"#);
    let start = Instant::now();
    let (status, _, body) = call(
        &f.app(),
        "/chat/completions",
        &chat("deepseek/deepseek-chat"),
    )
    .await;
    assert!(
        start.elapsed() < Duration::from_secs(10),
        "the 300ms bound never fired"
    );
    assert_eq!(status, 504, "{body}");
    assert!(body.contains("total request timeout"), "{body}");
}

// go: internal/handlers/chat/deadline_behaviour_test.go::TestTotalRequestTimeoutLeavesPromptAnswerAlone
#[tokio::test]
async fn total_request_timeout_leaves_prompt_answer_alone() {
    let upstream = spawn_mock(|_, _| Reply::ok("answered in time")).await;
    let f = fixture();
    f.upstream_conn("deepseek", "conn-1", 0, &upstream.url);
    f.raw_settings(r#"{"totalRequestTimeoutMs":30000}"#);
    let (status, _, body) = call(
        &f.app(),
        "/chat/completions",
        &chat("deepseek/deepseek-chat"),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("answered in time"), "{body}");
}

// go: internal/handlers/chat/deadline_behaviour_test.go::TestTotalRequestTimeoutUnsetDoesNotCut
// go: internal/handlers/chat/deadline_test.go::TestWithTotalRequestDeadline
#[tokio::test]
async fn total_request_timeout_unset_does_not_cut() {
    let slow =
        spawn_mock(|_, _| Reply::ok("slow but complete").after(Duration::from_millis(1200))).await;
    let f = fixture();
    f.upstream_conn("deepseek", "conn-1", 0, &slow.url);
    let (status, _, body) = call(
        &f.app(),
        "/chat/completions",
        &chat("deepseek/deepseek-chat"),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(slow.hits(), 1);
    assert!(body.contains("slow but complete"), "{body}");
}

// go: internal/handlers/chat/deadline_lock_test.go::TestRequestDeadlineDoesNotLockTheConnection
#[tokio::test]
async fn request_deadline_does_not_lock_the_connection() {
    let hung = spawn_mock(|_, _| Reply::ok("never").after(Duration::from_secs(30))).await;
    let f = fixture();
    f.upstream_conn("deepseek", "conn-1", 0, &hung.url);
    f.raw_settings(r#"{"totalRequestTimeoutMs":300}"#);
    let (status, _, body) = call(
        &f.app(),
        "/chat/completions",
        &chat("deepseek/deepseek-chat"),
    )
    .await;
    assert_eq!(status, 504, "{body}");
    let data: serde_json::Value = serde_json::from_str(&f.connection_data("conn-1")).expect("data");
    assert!(
        data.get("modelLock_deepseek-chat")
            .is_none_or(|v| v.is_null()),
        "the deadline parked a connection it never dialled to completion: {data}"
    );
    let _ = json!(null);
}
