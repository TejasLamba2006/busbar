use std::time::Duration;

use busbar_chat::lanes::antigravity::{
    AdmitError, QUEUE_DEPTH, SlotError, acquire_slot, admit, is_local_queue_refusal, limiter,
};
use busbar_chat::retry::UpstreamFailure;
use busbar_resilience::connlimit::DEFAULT_FAILURE_THRESHOLD;
use tokio::time::timeout;

const FIFTY_MS: Duration = Duration::from_millis(50);

// go: internal/handlers/chat/antigravity_connlimit_test.go::TestAcquireAntigravitySlot_Serialises
#[tokio::test]
async fn acquire_antigravity_slot_serialises() {
    let conn = "ag-test-serial";
    let first = acquire_slot(conn).await.expect("first acquire");
    assert!(
        timeout(FIFTY_MS, acquire_slot(conn)).await.is_err(),
        "a second call must wait while the first is in flight"
    );
    drop(first);

    drop(acquire_slot(conn).await.expect("acquire after release"));

    // Different connections do not serialise against each other.
    let _a = acquire_slot(&format!("{conn}a")).await.expect("acquire a");
    timeout(FIFTY_MS, acquire_slot(&format!("{conn}b")))
        .await
        .expect("another connection must not wait")
        .expect("acquire b");
}

// go: internal/handlers/chat/antigravity_connlimit_test.go::TestAdmitAntigravity_ReleaseDoesNotRecurse
#[tokio::test]
async fn admit_antigravity_release_does_not_recurse() {
    let conn = "ag-test-release";
    drop(admit(conn).await.expect("admit"));
    // Both handles came back: a second admit must not wait on a leaked slot or permit.
    let again = timeout(FIFTY_MS, admit(conn))
        .await
        .expect("re-admit blocked")
        .expect("re-admit after release");
    drop(again);
}

// go: internal/handlers/chat/antigravity_connlimit_test.go::TestAdmitAntigravity_RefusesWhenBreakerOpensWhileQueued
#[tokio::test]
async fn admit_antigravity_refuses_when_breaker_opens_while_queued() {
    let conn = "ag-test-breaker-queue";
    for _ in 0..DEFAULT_FAILURE_THRESHOLD {
        limiter().record_failure(conn, 429, b"");
    }
    match admit(conn).await {
        Err(AdmitError::Refused(failure)) => assert_eq!(failure.status, 503),
        _ => panic!("an open breaker must refuse the request"),
    }
    // The refusal handed the serial slot back.
    let slot = timeout(FIFTY_MS, acquire_slot(conn))
        .await
        .expect("the refused request leaked its serial slot");
    drop(slot.expect("slot"));
}

// go: internal/handlers/chat/antigravity_connlimit_test.go::TestAcquireAntigravitySlot_QueueIsBounded
#[tokio::test]
async fn acquire_antigravity_slot_queue_is_bounded() {
    let conn = "ag-test-queue-depth";
    let _held = acquire_slot(conn).await.expect("first acquire");

    // Fill the queue with waiters that stay parked.
    let waiters: Vec<_> = (0..QUEUE_DEPTH)
        .map(|_| tokio::spawn(async move { acquire_slot(conn).await }))
        .collect();
    tokio::time::sleep(Duration::from_millis(50)).await;

    // A queue at depth refuses immediately instead of blocking.
    let refused = timeout(Duration::from_millis(20), acquire_slot(conn))
        .await
        .expect("a queue at depth must refuse rather than block");
    assert_eq!(refused.err(), Some(SlotError::QueueFull));

    // Waiters that give up free their places again.
    for waiter in waiters {
        waiter.abort();
    }
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(
        timeout(Duration::from_millis(20), acquire_slot(conn))
            .await
            .is_err(),
        "queue accepts a waiter again (and waits on the held slot)"
    );
}

// go: internal/handlers/chat/antigravity_connlimit_test.go::TestIsLocalQueueRefusal
#[test]
fn is_local_queue_refusal_reads_only_the_local_flag() {
    let upstream_429 = UpstreamFailure::new(
        429,
        r#"{"error":{"message":"Resource has been exhausted","status":"RESOURCE_EXHAUSTED"}}"#,
    );
    assert!(
        !is_local_queue_refusal(Some(&upstream_429)),
        "an upstream 429 must stay an upstream verdict"
    );

    let mut local_429 = UpstreamFailure::new(
        429,
        r#"{"error":{"message":"antigravity connection queue is full","type":"queue_full","code":429}}"#,
    );
    local_429.local = true;
    assert!(
        is_local_queue_refusal(Some(&local_429)),
        "our own queue refusal must be recognised"
    );

    // An upstream that echoes the same payload must still take its cooldown.
    let echoed = UpstreamFailure::new(429, local_429.body.clone());
    assert!(
        !is_local_queue_refusal(Some(&echoed)),
        "the body must not be trusted as proof of local origin"
    );
    assert!(!is_local_queue_refusal(None), "nil must not match");
}
