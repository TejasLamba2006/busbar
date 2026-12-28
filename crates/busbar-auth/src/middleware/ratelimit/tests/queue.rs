//! Concurrency slots, the FIFO wait queue, eviction and window wake-ups.

use super::*;
use std::sync::atomic::{AtomicI64, Ordering};
use tokio::time::{sleep, timeout};

async fn take(limiter: &Arc<RateLimiter>, key: &str, rpm: i64, conc: i64) -> bool {
    limiter.acquire(key, rpm, conc, Duration::ZERO).await.1
}

fn spawn_acquire(
    limiter: &Arc<RateLimiter>,
    key: &'static str,
    rpm: i64,
    conc: i64,
    wait: Duration,
) -> tokio::task::JoinHandle<bool> {
    let limiter = Arc::clone(limiter);
    tokio::spawn(async move { limiter.acquire(key, rpm, conc, wait).await.1 })
}

// go: internal/middleware/ratelimit_queue_quota_test.go::TestAcquireQueuesUntilSlotFrees
#[tokio::test]
async fn acquire_queues_until_slot_frees() {
    let limiter = RateLimiter::new(MINUTE);
    assert!(
        take(&limiter, "k", 0, 1).await,
        "first acquire should win the only slot"
    );
    let queued = spawn_acquire(&limiter, "k", 0, 1, secs(2));
    sleep(ms(20)).await;
    limiter.release_concurrency("k");
    let granted = timeout(secs(2), queued)
        .await
        .expect("queued acquire never returned");
    assert!(
        granted.unwrap(),
        "queued acquire failed after the slot was released"
    );
}

// go: internal/middleware/ratelimit_queue_quota_test.go::TestAcquireTimesOutWhenNoSlotFrees
#[tokio::test]
async fn acquire_times_out_when_no_slot_frees() {
    let limiter = RateLimiter::new(MINUTE);
    assert!(take(&limiter, "k", 0, 1).await);
    let start = std::time::Instant::now();
    let (_, ok) = limiter.acquire("k", 0, 1, ms(60)).await;
    let elapsed = start.elapsed();
    assert!(!ok, "acquire succeeded with no free slot");
    assert!(
        elapsed >= ms(50),
        "acquire returned in {elapsed:?}, before its own timeout"
    );
    assert!(
        elapsed <= secs(1),
        "acquire waited {elapsed:?}, well past its 60ms timeout"
    );
}

// go: internal/middleware/ratelimit_queue_quota_test.go::TestAcquireZeroTimeoutIsImmediate
#[tokio::test]
async fn acquire_zero_timeout_is_immediate() {
    let limiter = RateLimiter::new(MINUTE);
    assert!(take(&limiter, "k", 0, 1).await);
    let start = std::time::Instant::now();
    assert!(
        !take(&limiter, "k", 0, 1).await,
        "second acquire should not have succeeded"
    );
    assert!(start.elapsed() <= ms(50), "zero-timeout acquire blocked");
}

// go: internal/middleware/ratelimit_queue_quota_test.go::TestAcquireUnlimitedSkipsQueue
#[tokio::test]
async fn acquire_unlimited_skips_queue() {
    let limiter = RateLimiter::new(MINUTE);
    for index in 0..50 {
        assert!(
            limiter.acquire("k", 0, 0, secs(5)).await.1,
            "acquire {index} failed despite no concurrency cap"
        );
    }
}

// go: internal/middleware/ratelimit_queue_quota_test.go::TestAcquireNeverExceedsCapUnderLoad
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acquire_never_exceeds_cap_under_load() {
    const CAP: i64 = 4;
    const WORKERS: usize = 64;
    let limiter = RateLimiter::new(MINUTE);
    let in_flight = Arc::new(AtomicI64::new(0));
    let peak = Arc::new(AtomicI64::new(0));
    let acquired = Arc::new(AtomicI64::new(0));
    let mut tasks = Vec::new();
    for index in 0..WORKERS {
        let (limiter, in_flight, peak, acquired) = (
            Arc::clone(&limiter),
            Arc::clone(&in_flight),
            Arc::clone(&peak),
            Arc::clone(&acquired),
        );
        tasks.push(tokio::spawn(async move {
            let (_, ok) = limiter.acquire("stress", 0, CAP, secs(20)).await;
            assert!(
                ok,
                "acquire timed out under load despite a generous deadline"
            );
            let now = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            acquired.fetch_add(1, Ordering::SeqCst);
            peak.fetch_max(now, Ordering::SeqCst);
            assert!(now <= CAP, "in-flight = {now}, exceeds cap {CAP}");
            sleep(ms(1 + (index as u64 % 5))).await;
            in_flight.fetch_sub(1, Ordering::SeqCst);
            limiter.release_concurrency("stress");
        }));
    }
    timeout(secs(20), async {
        for task in tasks {
            task.await.unwrap();
        }
    })
    .await
    .expect("stress run did not finish; a slot was likely lost");
    assert_eq!(
        acquired.load(Ordering::SeqCst),
        WORKERS as i64,
        "a slot was lost"
    );
    assert!(peak.load(Ordering::SeqCst) <= CAP);
    assert_eq!(in_flight.load(Ordering::SeqCst), 0);
}

// go: internal/middleware/ratelimit_review_fixes_test.go::TestAcquireLeavesQueueOnContextCancel
#[tokio::test]
async fn acquire_leaves_queue_on_cancel() {
    let limiter = RateLimiter::new(MINUTE);
    assert!(
        take(&limiter, "ctx-cancel", 0, 1).await,
        "failed to take the only slot"
    );
    let (cancel, cancelled) = tokio::sync::oneshot::channel::<()>();
    let waiting = {
        let limiter = Arc::clone(&limiter);
        tokio::spawn(async move {
            limiter
                .acquire_with_windows("ctx-cancel", 0, 0, 0, 1, secs(5), async {
                    let _ = cancelled.await;
                })
                .await
                .1
        })
    };
    sleep(ms(20)).await;
    cancel.send(()).unwrap();
    let granted = timeout(secs(1), waiting)
        .await
        .expect("acquire did not return after the context was cancelled");
    assert!(
        !granted.unwrap(),
        "acquire returned true for a cancelled caller"
    );
    let inner = limiter.lock();
    assert_eq!(
        inner
            .queues
            .get("ctx-cancel")
            .map_or(0, |queue| queue.waiters.len()),
        0
    );
    assert_eq!(
        inner.active.get("ctx-cancel"),
        Some(&1),
        "the cancelled caller leaked a slot"
    );
}

// go: internal/middleware/ratelimit_review_fixes_test.go::TestAcquireAlreadyCancelledContextDoesNotPark
#[tokio::test]
async fn acquire_already_cancelled_does_not_park() {
    let limiter = RateLimiter::new(MINUTE);
    assert!(take(&limiter, "ctx-pre", 0, 1).await);
    let start = std::time::Instant::now();
    let (_, ok) = limiter
        .acquire_with_windows("ctx-pre", 0, 0, 0, 1, secs(5), async {})
        .await;
    assert!(
        !ok,
        "acquire admitted a caller whose context was already cancelled"
    );
    assert!(
        start.elapsed() <= secs(1),
        "a done context must refuse at once, not park"
    );
    assert!(
        !limiter.lock().queues.contains_key("ctx-pre"),
        "a done context must not park"
    );
}

// go: internal/middleware/ratelimit_review_fixes_test.go::TestQueueDepthCapRefuses
#[tokio::test]
async fn queue_depth_cap_refuses() {
    let limiter = RateLimiter::new(MINUTE);
    limiter.lock().max_queue_depth = 3;
    assert!(take(&limiter, "depth", 0, 1).await);
    for _ in 0..3 {
        spawn_acquire(&limiter, "depth", 0, 1, secs(3));
    }
    wait_for_queue_len(&limiter, "depth", 3).await;
    let start = std::time::Instant::now();
    let (_, ok) = limiter.acquire("depth", 0, 1, secs(3)).await;
    assert!(!ok, "acquire succeeded past the depth cap");
    assert!(
        start.elapsed() <= ms(200),
        "a full queue must refuse at once, not park"
    );
}

// go: internal/middleware/ratelimit_review_fixes_test.go::TestEvictionSparesAdmittingKey
#[test]
fn eviction_spares_admitting_key() {
    let limiter = RateLimiter::new(MINUTE);
    let mut inner = limiter.lock();
    inner.max_keys = 4;
    for name in ["admitting-key", "idle-1", "idle-2", "idle-3"] {
        inner.windows.entry(name.into()).or_default();
    }
    let before = inner.windows.len();
    inner.evict_if_needed("admitting-key");
    assert!(
        inner.windows.contains_key("admitting-key"),
        "the admitting key was evicted by its own sweep"
    );
    assert!(
        inner.windows.len() < before,
        "sweep did not reclaim anything"
    );
    assert!(inner.windows.len() <= inner.max_keys * 9 / 10);
}

// go: internal/middleware/ratelimit_review_fixes_test.go::TestQueueDepthCapExactBoundary
#[tokio::test]
async fn queue_depth_cap_exact_boundary() {
    let limiter = RateLimiter::new(MINUTE);
    limiter.lock().max_queue_depth = 2;
    assert!(take(&limiter, "depth-exact", 0, 1).await);
    spawn_acquire(&limiter, "depth-exact", 0, 1, secs(3));
    wait_for_queue_len(&limiter, "depth-exact", 1).await;
    spawn_acquire(&limiter, "depth-exact", 0, 1, secs(3));
    wait_for_queue_len(&limiter, "depth-exact", 2).await;
    assert_eq!(
        limiter.lock().queues["depth-exact"].waiters.len(),
        2,
        "queue at the cap"
    );
    assert!(
        !limiter.acquire("depth-exact", 0, 1, ms(100)).await.1,
        "admitted past the exact cap"
    );
}

// go: internal/middleware/ratelimit_review_fixes_test.go::TestQueueDepthZeroFallsBackToDefault
#[tokio::test]
async fn queue_depth_zero_falls_back_to_default() {
    let limiter = RateLimiter::new(MINUTE);
    {
        let mut inner = limiter.lock();
        inner.max_queue_depth = 0;
        inner.max_keys = 10;
    }
    assert!(take(&limiter, "zero-cap", 0, 1).await);
    spawn_acquire(&limiter, "zero-cap", 0, 1, secs(3));
    wait_for_queue_len(&limiter, "zero-cap", 1).await;
}

// go: internal/middleware/ratelimit_review_fixes_test.go::TestCancelledWaiterFreesItsQueueSlot
#[tokio::test]
async fn cancelled_waiter_frees_its_queue_slot() {
    let limiter = RateLimiter::new(MINUTE);
    limiter.lock().max_queue_depth = 1;
    assert!(take(&limiter, "cancel-free", 0, 1).await);
    let parked = spawn_acquire(&limiter, "cancel-free", 0, 1, secs(5));
    wait_for_queue_len(&limiter, "cancel-free", 1).await;
    assert!(
        !limiter.acquire("cancel-free", 0, 1, ms(50)).await.1,
        "queue was not full despite one parked waiter"
    );
    parked.abort();
    let _ = parked.await;
    let deadline = std::time::Instant::now() + secs(1);
    while limiter.lock().queues.contains_key("cancel-free") {
        assert!(
            std::time::Instant::now() < deadline,
            "cancelled waiter did not leave the queue"
        );
        sleep(ms(1)).await;
    }
    spawn_acquire(&limiter, "cancel-free", 0, 1, secs(2));
    wait_for_queue_len(&limiter, "cancel-free", 1).await;
}

// go: internal/middleware/ratelimit_fifo_test.go::TestQueueIsFIFO
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn queue_is_fifo() {
    let limiter = RateLimiter::new(MINUTE);
    assert!(take(&limiter, "fifo", 0, 1).await);
    const N: usize = 8;
    let order = Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut tasks = Vec::new();
    for index in 0..N {
        let (waiting, order) = (Arc::clone(&limiter), Arc::clone(&order));
        tasks.push(tokio::spawn(async move {
            assert!(
                waiting.acquire("fifo", 0, 1, secs(3)).await.1,
                "waiter {index} timed out"
            );
            order.lock().unwrap().push(index);
            waiting.release_concurrency("fifo");
        }));
        wait_for_queue_len(&limiter, "fifo", index + 1).await;
    }
    limiter.release_concurrency("fifo");
    for task in tasks {
        task.await.unwrap();
    }
    assert_eq!(
        *order.lock().unwrap(),
        (0..N).collect::<Vec<_>>(),
        "FIFO violated"
    );
}

// go: internal/middleware/ratelimit_fifo_test.go::TestQueueWaitsForRPMWindow
#[tokio::test]
async fn queue_waits_for_rpm_window() {
    let limiter = RateLimiter::new(ms(120));
    assert!(
        take(&limiter, "rpm-queue", 1, 0).await,
        "first request refused"
    );
    let start = std::time::Instant::now();
    let (waited, ok) = limiter.acquire("rpm-queue", 1, 0, secs(2)).await;
    assert!(ok, "second request timed out waiting for the RPM window");
    assert!(
        waited >= ms(50),
        "waited only {waited:?}; expected to wait for the window to roll"
    );
    assert!(
        start.elapsed() <= secs(1),
        "waited far longer than the window"
    );
}

// go: internal/middleware/ratelimit_fifo_test.go::TestQueueRPMTimeoutRefuses
#[tokio::test]
async fn queue_rpm_timeout_refuses() {
    let limiter = RateLimiter::new(MINUTE);
    assert!(take(&limiter, "rpm-timeout", 1, 0).await);
    let start = std::time::Instant::now();
    assert!(
        !limiter.acquire("rpm-timeout", 1, 0, ms(40)).await.1,
        "admitted despite a full 60s window"
    );
    assert!(start.elapsed() >= ms(30), "refused before its own timeout");
}

// go: internal/middleware/ratelimit_fifo_test.go::TestQueueAdmitIsAtomicOnBothAxes
#[tokio::test]
async fn queue_admit_is_atomic_on_both_axes() {
    let limiter = RateLimiter::new(MINUTE);
    assert!(take(&limiter, "atomic", 5, 1).await);
    for _ in 0..10 {
        assert!(
            !take(&limiter, "atomic", 5, 1).await,
            "admitted despite the slot being held"
        );
    }
    assert_eq!(
        limiter.lock().windows["atomic"].stamps.len(),
        1,
        "refused requests must not consume RPM"
    );
}

// go: internal/middleware/ratelimit_fifo_test.go::TestQueueSoakNoQueueLeak
#[tokio::test]
async fn queue_soak_no_queue_leak() {
    let limiter = RateLimiter::new(MINUTE);
    for index in 0..500 {
        let key = key_name(index);
        assert!(
            take(&limiter, &key, 0, 1).await,
            "iteration {index}: slot not taken"
        );
        limiter.acquire(&key, 0, 1, ms(1)).await;
        limiter.release_concurrency(&key);
    }
    assert!(
        limiter.lock().queues.is_empty(),
        "queue map holds entries after all waiters drained"
    );
}

// go: internal/middleware/ratelimit_queue_fifo_contention_test.go::TestQueueFIFOUnderContention
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn queue_fifo_under_contention() {
    const WAITERS: usize = 12;
    for round in 0..30 {
        let limiter = RateLimiter::new(MINUTE);
        assert!(take(&limiter, "fifo-contended", 0, 1).await);
        let granted = Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut tasks = Vec::new();
        for id in 0..WAITERS {
            let (waiting, granted) = (Arc::clone(&limiter), Arc::clone(&granted));
            tasks.push(tokio::spawn(async move {
                assert!(
                    waiting.acquire("fifo-contended", 0, 1, secs(5)).await.1,
                    "round {round}: waiter {id} timed out"
                );
                granted.lock().unwrap().push(id);
                waiting.release_concurrency("fifo-contended");
            }));
            wait_for_queue_len(&limiter, "fifo-contended", id + 1).await;
        }
        limiter.release_concurrency("fifo-contended");
        for task in tasks {
            task.await.unwrap();
        }
        assert_eq!(
            *granted.lock().unwrap(),
            (0..WAITERS).collect::<Vec<_>>(),
            "round {round}"
        );
    }
}

// go: internal/middleware/ratelimit_queue_fifo_contention_test.go::TestQueueMixedAxisAdmitsCorrectly
#[tokio::test]
async fn queue_mixed_axis_admits_correctly() {
    let limiter = RateLimiter::new(ms(150));
    assert!(take(&limiter, "mixed", 1, 1).await, "first request refused");
    let second = spawn_acquire(&limiter, "mixed", 1, 1, secs(2));
    limiter.release_concurrency("mixed");
    let start = std::time::Instant::now();
    let admitted = timeout(secs(3), second)
        .await
        .expect("second request never resolved");
    assert!(
        admitted.unwrap(),
        "second request was refused instead of waiting for the RPM window"
    );
    assert!(
        start.elapsed() >= ms(50),
        "RPM window should still have blocked it"
    );
}

// go: internal/middleware/ratelimit_queue_fifo_contention_test.go::TestQueueDrainsWithMultipleSlots
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn queue_drains_with_multiple_slots() {
    const SLOTS: i64 = 3;
    const WAITERS: usize = 10;
    let limiter = RateLimiter::new(MINUTE);
    for slot in 0..SLOTS {
        assert!(
            take(&limiter, "drain", 0, SLOTS).await,
            "slot {slot} not taken"
        );
    }
    let mut tasks = Vec::new();
    for _ in 0..WAITERS {
        let limiter = Arc::clone(&limiter);
        tasks.push(tokio::spawn(async move {
            let (_, ok) = limiter.acquire("drain", 0, SLOTS, secs(5)).await;
            if ok {
                sleep(ms(5)).await;
                limiter.release_concurrency("drain");
            }
            ok
        }));
    }
    for _ in 0..SLOTS {
        limiter.release_concurrency("drain");
    }
    for (index, task) in tasks.into_iter().enumerate() {
        assert!(
            task.await.unwrap(),
            "waiter {index} never admitted; the queue did not drain"
        );
    }
}

// go: internal/middleware/ratelimit_queue_fifo_contention_test.go::TestQueueWindowTimersAreCleanedUp
#[tokio::test]
async fn queue_window_timers_are_cleaned_up() {
    let limiter = RateLimiter::new(ms(60));
    assert!(take(&limiter, "timers", 1, 0).await);
    assert!(
        limiter.acquire("timers", 1, 0, secs(1)).await.1,
        "queued request refused"
    );
    sleep(ms(80)).await;
    let inner = limiter.lock();
    assert!(
        inner.window_timers.is_empty(),
        "windowTimers holds entries after the window rolled"
    );
    assert!(
        inner.queues.is_empty(),
        "queues holds entries after draining"
    );
}

// go: internal/middleware/ratelimit_queue_fifo_contention_test.go::TestEvictionNeverStrandsParkedWaiter
#[tokio::test]
async fn eviction_never_strands_parked_waiter() {
    let limiter = RateLimiter::new(MINUTE);
    assert!(take(&limiter, "parked", 1, 0).await, "seed request refused");
    let waiter = spawn_acquire(&limiter, "parked", 1, 0, ms(700));
    sleep(ms(20)).await;
    assert!(
        limiter.lock().queues.contains_key("parked"),
        "waiter did not park on the key"
    );
    let max_keys = limiter.lock().max_keys;
    for index in 0..max_keys + 500 {
        let _ = limiter.check(&key_name(index), 10, 0, 0, 0);
    }
    assert!(
        limiter.lock().queues.contains_key("parked"),
        "eviction dropped the queue of a key with a parked waiter, stranding it"
    );
    timeout(secs(3), waiter)
        .await
        .expect("parked waiter never resolved")
        .unwrap();
}

// go: internal/middleware/ratelimit_eviction_isolation_test.go::TestEvictionPrunesEveryMap
#[tokio::test]
async fn eviction_prunes_every_map() {
    let limiter = RateLimiter::new(MINUTE);
    for index in 0..12_000 {
        let key = key_name(index);
        let _ = limiter.check(&key, 10, 1000, 0, 1);
        limiter.lock().tokens.insert(
            key.clone(),
            TokenBucket {
                tokens: 1.0,
                last_refill: std::time::Instant::now(),
            },
        );
        if index < 200 && limiter.acquire(&key, 1, 1, Duration::ZERO).await.1 {
            limiter.acquire(&key, 1, 1, ms(1)).await;
            limiter.release_concurrency(&key);
        }
    }
    let inner = limiter.lock();
    assert!(
        inner.windows.len() <= inner.max_keys,
        "windows map = {}",
        inner.windows.len()
    );
    assert!(
        inner.tokens.len() <= inner.max_keys,
        "tokens map = {}",
        inner.tokens.len()
    );
    assert!(
        inner.queues.len() <= inner.max_keys,
        "queues map = {}",
        inner.queues.len()
    );
}

// go: internal/middleware/ratelimit_eviction_isolation_test.go::TestEvictionNeverDropsBusyKey
#[tokio::test]
async fn eviction_never_drops_busy_key() {
    let limiter = RateLimiter::new(MINUTE);
    assert!(
        take(&limiter, "busy-key", 0, 1).await,
        "busy key failed to acquire its slot"
    );
    let max_keys = limiter.lock().max_keys;
    for index in 0..max_keys + 100 {
        let _ = limiter.check(&key_name(index), 10, 0, 0, 0);
    }
    assert_eq!(
        limiter.lock().active.get("busy-key"),
        Some(&1),
        "eviction dropped the active counter of a busy key"
    );
    limiter.release_concurrency("busy-key");
    assert_eq!(limiter.lock().active.get("busy-key"), Some(&0));
}

// go: internal/middleware/ratelimit_eviction_isolation_test.go::TestQueuesAreIsolatedBetweenKeys
#[tokio::test]
async fn queues_are_isolated_between_keys() {
    let limiter = RateLimiter::new(MINUTE);
    assert!(take(&limiter, "A", 0, 1).await);
    let start = std::time::Instant::now();
    assert!(
        take(&limiter, "B", 0, 1).await,
        "B was blocked by A's saturation"
    );
    assert!(start.elapsed() <= ms(50), "A's saturation leaked into B");
}

// go: internal/middleware/ratelimit_queue_race_test.go::TestQueueNoLostWakeupHammer
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn queue_no_lost_wakeup_hammer() {
    for round in 0..400 {
        let limiter = RateLimiter::new(MINUTE);
        assert!(
            take(&limiter, "hammer", 0, 1).await,
            "round {round}: initial acquire failed"
        );
        let waiter = {
            let limiter = Arc::clone(&limiter);
            tokio::spawn(async move {
                let start = std::time::Instant::now();
                let (_, ok) = limiter.acquire("hammer", 0, 1, secs(2)).await;
                ok && start.elapsed() < ms(500)
            })
        };
        limiter.release_concurrency("hammer");
        let ok = timeout(secs(3), waiter)
            .await
            .unwrap_or_else(|_| panic!("round {round}: waiter never returned"));
        assert!(
            ok.unwrap(),
            "round {round}: waiter lost its wakeup (acquired=false or waited too long)"
        );
    }
}

// go: internal/middleware/ratelimit_queue_race_test.go::TestQueueWaitDoesNotBlockOtherCallers
#[tokio::test]
async fn queue_wait_does_not_block_other_callers() {
    let limiter = RateLimiter::new(MINUTE);
    assert!(take(&limiter, "A", 0, 1).await);
    spawn_acquire(&limiter, "A", 0, 1, ms(50));
    sleep(ms(10)).await;
    let start = std::time::Instant::now();
    assert!(
        take(&limiter, "B", 0, 1).await,
        "B blocked behind A's parked waiter"
    );
    assert!(start.elapsed() <= ms(25), "A's parked waiter held the lock");
}

// go: internal/middleware/ratelimit_queue_race_test.go::TestQueueSoakNoSlotLeak
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn queue_soak_no_slot_leak() {
    let limiter = RateLimiter::new(MINUTE);
    let mut tasks = Vec::new();
    for seed in 0..40 {
        let limiter = Arc::clone(&limiter);
        tasks.push(tokio::spawn(async move {
            for cycle in 0..50 {
                let key = format!("soak-{}", (seed + cycle) % 20);
                assert!(
                    limiter.acquire(&key, 0, 3, secs(5)).await.1,
                    "acquire failed for {key}"
                );
                limiter.release_concurrency(&key);
            }
        }));
    }
    for task in tasks {
        task.await.unwrap();
    }
    for (key, held) in &limiter.lock().active {
        assert_eq!(*held, 0, "key {key} leaked {held} slot(s) after soak");
    }
}
