use busbar_resilience::fetchgate::Gate;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

// go: internal/fetchgate/gate_test.go::TestGateAcquire_IdleGateReturnsImmediately
#[tokio::test]
async fn go_gate_acquire_idle_gate_returns_immediately() {
    let gate = Gate::new(Duration::from_millis(40), Duration::ZERO);
    let start = Instant::now();
    gate.acquire(None).await.unwrap();
    assert!(start.elapsed() < Duration::from_millis(100));
}

// go: internal/fetchgate/gate_test.go::TestGateAcquire_SpacesConcurrentCallers
#[tokio::test]
async fn go_gate_acquire_spaces_concurrent_callers() {
    let gate = Arc::new(Gate::new(Duration::from_millis(40), Duration::ZERO));
    let starts = Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut tasks = Vec::new();
    for _ in 0..8 {
        let gate = gate.clone();
        let starts = starts.clone();
        tasks.push(tokio::spawn(async move {
            let start = Instant::now();
            gate.acquire(None).await.unwrap();
            starts.lock().unwrap().push(start.elapsed());
        }));
    }
    for task in tasks {
        task.await.unwrap();
    }
    let starts = starts.lock().unwrap();
    assert!(
        starts.iter().copied().max().unwrap() - starts.iter().copied().min().unwrap()
            >= Duration::from_millis(280)
    );
}

// go: internal/fetchgate/gate_test.go::TestGateAcquire_JitterOnlyWidensTheGap
#[test]
fn go_gate_acquire_jitter_only_widens_the_gap() {
    let gate = Gate::new(Duration::from_millis(40), Duration::from_millis(10));
    let starts: Vec<_> = (0..8).map(|_| gate.reserve().0).collect();
    for pair in starts.windows(2) {
        assert!(pair[1].duration_since(pair[0]) >= Duration::from_millis(40));
    }
}

// go: internal/fetchgate/gate_test.go::TestGateAcquire_FloorHoldsWithoutJitter
#[test]
fn go_gate_acquire_floor_holds_without_jitter() {
    let gate = Gate::new(Duration::from_millis(40), Duration::ZERO);
    let starts: Vec<_> = (0..8).map(|_| gate.reserve().0).collect();
    for pair in starts.windows(2) {
        assert_eq!(pair[1].duration_since(pair[0]), Duration::from_millis(40));
    }
}

// go: internal/fetchgate/gate_test.go::TestGateAcquire_WaitsOutTheReservedSlot
#[tokio::test]
async fn go_gate_acquire_waits_out_reserved_slot() {
    let gate = Gate::new(Duration::from_millis(60), Duration::ZERO);
    gate.acquire(None).await.unwrap();
    let start = Instant::now();
    gate.acquire(None).await.unwrap();
    assert!(start.elapsed() >= Duration::from_millis(50));
}

// go: internal/fetchgate/gate_test.go::TestGateAcquire_CanceledContextReleasesItsWait
#[tokio::test]
async fn go_gate_acquire_canceled_context_releases_its_wait() {
    let gate = Arc::new(Gate::new(Duration::from_millis(100), Duration::ZERO));
    gate.acquire(None).await.unwrap();
    let (tx, mut rx) = tokio::sync::watch::channel(false);
    let waiter = gate.clone();
    let task = tokio::spawn(async move { waiter.acquire(Some(&mut rx)).await });
    tokio::time::sleep(Duration::from_millis(10)).await;
    tx.send(true).unwrap();
    assert!(task.await.unwrap().is_err());
    let (first, _) = gate.reserve();
    let (second, _) = gate.reserve();
    assert!(second.duration_since(first) >= Duration::from_millis(100));
}

// go: internal/fetchgate/gate_test.go::TestGateAcquire_ZeroGapStillGates
#[test]
fn go_gate_acquire_zero_gap_still_gates() {
    let gate = Gate::new(Duration::ZERO, Duration::from_millis(10));
    let first = gate.reserve().0;
    let second = gate.reserve().0;
    assert!(second >= first);
}
