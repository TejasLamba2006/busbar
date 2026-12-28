//! Go `parity_cancel_test.go`: only a client that went away is a client abort.

use std::time::Duration;

use crate::common::{Reply, call, chat, fixture, spawn_mock};

// go: internal/handlers/chat/parity_cancel_test.go::TestParityUpstreamCancelIsNotClientAbort
#[tokio::test]
async fn an_upstream_failure_is_not_a_client_abort_but_a_client_hangup_is() {
    // An upstream that is closed, broken or timed out is the upstream's failure, whatever it says.
    for body in [
        r#"{"error":"upstream: client closed"}"#,
        r#"{"error":"upstream: broken pipe"}"#,
        r#"{"error":"context canceled"}"#,
        r#"{"error":"context deadline exceeded"}"#,
    ] {
        let down = spawn_mock(move |_, _| Reply::json(502, body)).await;
        let f = fixture();
        f.upstream_conn("deepseek", "conn-cancel-up", 1, &down.url);
        let (status, _, _) = call(&f.app(), "/chat/completions", &chat("deepseek/deepseek-chat")).await;
        assert_eq!(status, 502, "{body}");
        let detail = f.last_detail();
        assert_ne!(detail["response"]["status"], 499, "misclassified {body}: {detail}");
    }

    // The client hanging up mid-flight is detected.
    let slow = spawn_mock(|_, _| Reply::ok("late").after(Duration::from_millis(80))).await;
    let f = fixture();
    f.upstream_conn("deepseek", "conn-cancel-client", 1, &slow.url);
    let app = f.app();
    let aborted = tokio::time::timeout(
        Duration::from_millis(20),
        call(&app, "/chat/completions", &chat("deepseek/deepseek-chat")),
    )
    .await;
    assert!(aborted.is_err(), "the request should still be in flight when the client leaves");
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(f.last_detail()["response"]["status"], 499, "client abort not detected");
}
