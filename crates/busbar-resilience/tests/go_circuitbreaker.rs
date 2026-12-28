use busbar_resilience::clock::Clock;
use busbar_resilience::resilience::{self, Breaker, Options, State};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use std::time::{Duration, Instant};

struct TestClock {
    base: Instant,
    elapsed: AtomicU64,
}
impl Clock for TestClock {
    fn now(&self) -> Instant {
        self.base + Duration::from_secs(self.elapsed.load(Ordering::SeqCst))
    }
}
fn breaker(name: &str, options: Options, clock: &Arc<TestClock>) -> Breaker {
    Breaker::new(name, options, clock.clone())
}

// go: internal/resilience/circuitbreaker_test.go::TestBreakerOpensAfterThreshold
#[test]
fn go_breaker_opens_after_threshold() {
    let clock = Arc::new(TestClock {
        base: Instant::now(),
        elapsed: AtomicU64::new(0),
    });
    let breaker = breaker(
        "open-threshold",
        Options {
            failure_threshold: 3,
            reset_timeout: Duration::from_secs(1),
            ..Options::default()
        },
        &clock,
    );
    assert_eq!(breaker.state(), State::Closed);
    breaker.record_failure();
    breaker.record_failure();
    assert_eq!(breaker.state(), State::Degraded);
    assert!(breaker.allow());
    breaker.record_failure();
    assert_eq!(breaker.state(), State::Open);
    assert!(!breaker.allow());
    assert!(breaker.retry_after() > Duration::ZERO);
}

// go: internal/resilience/circuitbreaker_test.go::TestBreakerDegradationThresholdIsSixtyPercent
#[test]
fn go_breaker_degradation_threshold_is_sixty_percent() {
    let clock = Arc::new(TestClock {
        base: Instant::now(),
        elapsed: AtomicU64::new(0),
    });
    let large = breaker(
        "ratio-10",
        Options {
            failure_threshold: 10,
            ..Options::default()
        },
        &clock,
    );
    for _ in 0..5 {
        large.record_failure();
    }
    assert_eq!(large.state(), State::Closed);
    large.record_failure();
    assert_eq!(large.state(), State::Degraded);
    let small = breaker(
        "ratio-1",
        Options {
            failure_threshold: 1,
            ..Options::default()
        },
        &clock,
    );
    small.record_failure();
    assert_eq!(small.state(), State::Open);
}

// go: internal/resilience/circuitbreaker_test.go::TestBreakerHalfOpenClosesOnSuccess
#[test]
fn go_breaker_half_open_closes_on_success() {
    let clock = Arc::new(TestClock {
        base: Instant::now(),
        elapsed: AtomicU64::new(0),
    });
    let breaker = breaker(
        "half-open-success",
        Options {
            failure_threshold: 1,
            reset_timeout: Duration::from_secs(1),
            ..Options::default()
        },
        &clock,
    );
    breaker.record_failure();
    assert_eq!(breaker.state(), State::Open);
    clock.elapsed.store(2, Ordering::SeqCst);
    assert!(breaker.allow());
    assert_eq!(breaker.state(), State::HalfOpen);
    breaker.record_success();
    assert_eq!(breaker.state(), State::Closed);
}

// go: internal/resilience/circuitbreaker_test.go::TestBreakerHalfOpenReopensOnFailureWithBackoff
#[test]
fn go_breaker_half_open_reopens_on_failure_with_backoff() {
    let clock = Arc::new(TestClock {
        base: Instant::now(),
        elapsed: AtomicU64::new(0),
    });
    let breaker = breaker(
        "half-open-failure",
        Options {
            failure_threshold: 1,
            reset_timeout: Duration::from_secs(1),
            backoff_escalation_count: 3,
            max_backoff_multiplier: 16,
            ..Options::default()
        },
        &clock,
    );
    breaker.record_failure();
    let first = breaker.retry_after();
    clock.elapsed.store(2, Ordering::SeqCst);
    assert!(breaker.allow());
    breaker.record_failure();
    assert_eq!(breaker.state(), State::Open);
    assert!(breaker.retry_after() <= first);
    for elapsed in [12, 22, 32] {
        clock.elapsed.store(elapsed, Ordering::SeqCst);
        assert!(breaker.allow());
        breaker.record_failure();
    }
    assert!(breaker.retry_after() > first);
}

// go: internal/resilience/circuitbreaker_test.go::TestBreakerHalfOpenDoesNotStallOnUnreportedProbe
#[test]
fn go_breaker_half_open_does_not_stall_on_unreported_probe() {
    let clock = Arc::new(TestClock {
        base: Instant::now(),
        elapsed: AtomicU64::new(0),
    });
    let breaker = breaker(
        "half-open-timeout",
        Options {
            failure_threshold: 1,
            reset_timeout: Duration::from_secs(1),
            ..Options::default()
        },
        &clock,
    );
    breaker.record_failure();
    clock.elapsed.store(2, Ordering::SeqCst);
    assert!(breaker.allow());
    clock.elapsed.store(4, Ordering::SeqCst);
    assert!(!breaker.allow());
    assert_eq!(breaker.state(), State::Open);
}

// go: internal/resilience/circuitbreaker_test.go::TestBreakerResetCloses
#[test]
fn go_breaker_reset_closes() {
    let breaker = Breaker::system(
        "reset-test",
        Options {
            failure_threshold: 1,
            ..Options::default()
        },
    );
    breaker.record_failure();
    assert_eq!(breaker.state(), State::Open);
    breaker.reset();
    assert_eq!(breaker.state(), State::Closed);
    assert_eq!(breaker.retry_after(), Duration::ZERO);
}

// go: internal/resilience/circuitbreaker_test.go::TestBreakerForReturnsSameInstance
#[test]
fn go_breaker_for_returns_same_instance() {
    let registry = resilience::Registry::default();
    let first = registry.breaker_for_provider(
        "same-instance",
        Options {
            failure_threshold: 2,
            ..Options::default()
        },
    );
    let later = registry.breaker_for_provider(
        "same-instance",
        Options {
            failure_threshold: 99,
            ..Options::default()
        },
    );
    assert!(Arc::ptr_eq(&first, &later));
    first.record_failure();
    first.record_failure();
    assert_eq!(later.state(), State::Open);
}

// go: internal/resilience/circuitbreaker_test.go::TestBreakerForIsConcurrencySafe
#[test]
fn go_breaker_for_is_concurrency_safe() {
    let registry = Arc::new(resilience::Registry::default());
    let breakers: Vec<_> = (0..50)
        .map(|_| {
            let registry = registry.clone();
            std::thread::spawn(move || {
                registry.breaker_for_provider("concurrent-registry", Options::default())
            })
        })
        .collect();
    let first = breakers
        .into_iter()
        .map(|task| task.join().unwrap())
        .collect::<Vec<_>>();
    assert!(first.iter().all(|breaker| Arc::ptr_eq(breaker, &first[0])));
}
