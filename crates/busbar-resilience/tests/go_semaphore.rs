// Every test owns a distinct key, so none resets the shared registry under another.
use busbar_resilience::resilience::{Permit, Registry, SemaphoreCapacity, SemaphoreOptions};
use std::{sync::LazyLock, time::{Duration, Instant}};
use tokio::time::timeout;

fn options(max_queue_size: usize, timeout: Duration) -> SemaphoreOptions {
    SemaphoreOptions {
        max_concurrency: 1,
        max_queue_size,
        timeout,
    }
}
static REGISTRY: LazyLock<Registry> = LazyLock::new(Registry::default);
async fn acquire(key: &str, opts: SemaphoreOptions) -> Result<Permit, SemaphoreCapacity> {
    REGISTRY.acquire(key, opts).await
}
fn block(key: &str, duration: Duration) {
    REGISTRY.block(key, duration)
}
fn semaphore_stats() -> Vec<busbar_resilience::resilience::SemaphoreSnapshot> {
    REGISTRY.semaphore_stats()
}
fn snapshot(key: &str) -> Option<busbar_resilience::resilience::SemaphoreSnapshot> {
    semaphore_stats().into_iter().find(|entry| entry.key == key)
}

// go: internal/resilience/semaphore_test.go::TestAcquireReleasesSlot
#[tokio::test]
async fn go_acquire_releases_slot() {
    let permit = acquire("k1", options(0, Duration::from_secs(1)))
        .await
        .unwrap();
    assert_eq!(snapshot("k1").unwrap().running, 1);
    drop(permit);
    assert!(snapshot("k1").is_none());
}

// go: internal/resilience/semaphore_test.go::TestAcquireIsIdempotent
#[tokio::test]
async fn go_acquire_is_idempotent() {
    let permit = acquire("k2", options(0, Duration::from_secs(1)))
        .await
        .unwrap();
    drop(permit);
    assert!(snapshot("k2").is_none());
}

// go: internal/resilience/semaphore_test.go::TestAcquireZeroConcurrencyBypasses
#[tokio::test]
async fn go_acquire_zero_concurrency_bypasses() {
    let permit = acquire(
        "k3",
        SemaphoreOptions {
            max_concurrency: 0,
            ..options(0, Duration::from_secs(1))
        },
    )
    .await
    .unwrap();
    drop(permit);
    assert!(snapshot("k3").is_none());
}

// go: internal/resilience/semaphore_test.go::TestAcquireQueuesBeyondCap
#[tokio::test]
async fn go_acquire_queues_beyond_cap() {
    let first = acquire("k4", options(1, Duration::from_secs(3)))
        .await
        .unwrap();
    let task = tokio::spawn(async { acquire("k4", options(1, Duration::from_secs(3))).await });
    tokio::time::timeout(Duration::from_secs(1), async {
        while snapshot("k4").is_none_or(|entry| entry.queued != 1) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(snapshot("k4").unwrap().running, 1);
    drop(first);
    let second = task.await.unwrap().unwrap();
    drop(second);
}

// go: internal/resilience/semaphore_test.go::TestAcquireFullQueueRefused
#[tokio::test]
async fn go_acquire_full_queue_refused() {
    let held = acquire("k5", options(1, Duration::from_millis(300)))
        .await
        .unwrap();
    let waiting =
        tokio::spawn(async { acquire("k5", options(1, Duration::from_millis(300))).await });
    tokio::time::timeout(Duration::from_secs(1), async {
        while snapshot("k5").is_none_or(|entry| entry.queued != 1) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(
        acquire("k5", options(1, Duration::from_millis(10)))
            .await
            .is_err()
    );
    drop(held);
    let _ = waiting.await.unwrap();
}

// go: internal/resilience/semaphore_test.go::TestAcquireTimeout
#[tokio::test]
async fn go_acquire_timeout() {
    let held = acquire("k6", options(0, Duration::from_secs(1)))
        .await
        .unwrap();
    let start = Instant::now();
    assert!(
        timeout(
            Duration::from_secs(1),
            acquire("k6", options(1, Duration::from_millis(150)))
        )
        .await
        .unwrap()
        .is_err()
    );
    assert!(start.elapsed() >= Duration::from_millis(100));
    drop(held);
}

// go: internal/resilience/semaphore_test.go::TestAcquireContextCancel
// Rust cancels by dropping the future: the waiter must leave the queue.
#[tokio::test]
async fn go_acquire_context_cancel() {
    let held = acquire("k7", options(0, Duration::from_secs(5)))
        .await
        .unwrap();
    let waiting =
        tokio::spawn(async move { acquire("k7", options(1, Duration::from_secs(5))).await });
    tokio::time::timeout(Duration::from_secs(1), async {
        while snapshot("k7").is_none_or(|entry| entry.queued != 1) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    waiting.abort();
    assert!(waiting.await.is_err_and(|error| error.is_cancelled()));
    tokio::time::timeout(Duration::from_secs(1), async {
        while snapshot("k7").is_none_or(|entry| entry.queued != 0) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    drop(held);
}

// go: internal/resilience/semaphore_test.go::TestBlockHoldsRequests
#[tokio::test]
async fn go_block_holds_requests() {
    block("k8", Duration::from_millis(300));
    let start = Instant::now();
    let permit = acquire("k8", options(0, Duration::from_secs(2)))
        .await
        .unwrap();
    assert!(start.elapsed() >= Duration::from_millis(200));
    drop(permit);
}

// go: internal/resilience/semaphore_test.go::TestBlockExtendsRatherThanShortens
#[tokio::test]
async fn go_block_extends_rather_than_shortens() {
    block("k9", Duration::from_millis(100));
    tokio::time::sleep(Duration::from_millis(20)).await;
    block("k9", Duration::from_millis(400));
    tokio::time::sleep(Duration::from_millis(150)).await;
    let start = Instant::now();
    let permit = acquire("k9", options(0, Duration::from_secs(2)))
        .await
        .unwrap();
    assert!(start.elapsed() >= Duration::from_millis(100));
    drop(permit);
}

// go: internal/resilience/semaphore_test.go::TestBlockZeroIsNoOp
#[tokio::test]
async fn go_block_zero_is_no_op() {
    block("k10", Duration::ZERO);
    let permit = acquire("k10", options(0, Duration::from_secs(1)))
        .await
        .unwrap();
    drop(permit);
}

// go: internal/resilience/semaphore_test.go::TestSemaphoreStatsReportsBlock
#[test]
fn go_semaphore_stats_reports_block() {
    block("k11", Duration::from_millis(500));
    assert!(snapshot("k11").unwrap().blocked_until.is_some());
}
