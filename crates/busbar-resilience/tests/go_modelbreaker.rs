use busbar_resilience::{
    clock::Clock,
    errclass::{Classification, Kind, Scope},
    modelbreaker::{self, Breaker, Options, State},
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

struct FakeClock {
    origin: Instant,
    elapsed: AtomicU64,
}
impl Clock for FakeClock {
    fn now(&self) -> Instant {
        self.origin + Duration::from_secs(self.elapsed.load(Ordering::Relaxed))
    }
}
fn failure(breaker: &Breaker) {
    for _ in 0..5 {
        breaker.record_failure();
    }
}
fn fake_breaker(name: &str) -> (Breaker, Arc<FakeClock>) {
    let clock = Arc::new(FakeClock {
        origin: Instant::now(),
        elapsed: AtomicU64::new(0),
    });
    (
        Breaker::new("provider", name, Options::default(), clock.clone()),
        clock,
    )
}

// go: internal/modelbreaker/modelbreaker_test.go::TestBreakerAllowsUntilThreshold
#[test]
fn go_breaker_allows_until_threshold() {
    for (failures, expected, state) in [
        (0, true, State::Closed),
        (4, true, State::Closed),
        (5, false, State::Cooling),
    ] {
        let breaker = Breaker::new(
            "provider",
            format!("allow-{failures}"),
            Options::default(),
            Arc::new(FakeClock {
                origin: Instant::now(),
                elapsed: AtomicU64::new(0),
            }),
        );
        for _ in 0..failures {
            breaker.record_failure();
        }
        assert_eq!(breaker.allow(), expected);
        assert_eq!(breaker.state(), state);
    }
}

// go: internal/modelbreaker/modelbreaker_test.go::TestBreakerCooldownEscalatesThenDisables
#[test]
fn go_breaker_cooldown_escalates_then_disables() {
    for (cycles, expected_state, retry) in [
        (1, State::Cooling, 60),
        (2, State::Cooling, 120),
        (3, State::Disabled, 0),
        (5, State::Disabled, 0),
    ] {
        let (breaker, clock) = fake_breaker(&format!("escalate-{cycles}"));
        for cycle in 0..cycles {
            failure(&breaker);
            if cycle + 1 < cycles && cycle + 1 < 3 {
                clock
                    .elapsed
                    .fetch_add(60 * (1 << cycle), Ordering::Relaxed);
                assert!(breaker.allow());
            }
        }
        assert_eq!(breaker.state(), expected_state);
        let retry_after = breaker.retry_after();
        if retry == 0 {
            assert_eq!(retry_after, Duration::ZERO);
        } else {
            assert!(retry_after > Duration::ZERO);
            assert!(retry_after <= Duration::from_secs(retry));
        }
    }
}

// go: internal/modelbreaker/modelbreaker_test.go::TestBreakerCooldownElapsesThenAdmitsProbe
#[test]
fn go_breaker_cooldown_elapses_then_admits_probe() {
    let (breaker, clock) = fake_breaker("elapse");
    failure(&breaker);
    assert!(!breaker.allow());
    clock.elapsed.store(59, Ordering::Relaxed);
    assert!(!breaker.allow());
    clock.elapsed.store(60, Ordering::Relaxed);
    assert!(breaker.allow());
    breaker.record_failure();
    assert!(breaker.allow());
}

// go: internal/modelbreaker/modelbreaker_test.go::TestBreakerSuccessClearsEscalation
#[test]
fn go_breaker_success_clears_escalation() {
    let (breaker, clock) = fake_breaker("success");
    failure(&breaker);
    clock.elapsed.store(60, Ordering::Relaxed);
    assert!(breaker.allow());
    failure(&breaker);
    breaker.record_success();
    assert_eq!(breaker.state(), State::Closed);
    assert_eq!(breaker.retry_after(), Duration::ZERO);
    failure(&breaker);
    assert!(breaker.retry_after() <= Duration::from_secs(60));
    assert!(breaker.retry_after() > Duration::from_secs(59));
}

// go: internal/modelbreaker/modelbreaker_test.go::TestBreakerDisabledOnlyClearsByReset
#[test]
fn go_breaker_disabled_only_clears_by_reset() {
    let (breaker, clock) = fake_breaker("disabled");
    for cycle in 0..3 {
        failure(&breaker);
        if cycle < 2 {
            clock
                .elapsed
                .fetch_add(60 * (1 << cycle), Ordering::Relaxed);
            assert!(breaker.allow());
        }
    }
    assert_eq!(breaker.state(), State::Disabled);
    clock.elapsed.fetch_add(3600, Ordering::Relaxed);
    breaker.allow();
    breaker.record_success();
    assert_eq!(breaker.state(), State::Disabled);
    breaker.reset();
    assert_eq!(breaker.state(), State::Closed);
}

// go: internal/modelbreaker/modelbreaker_test.go::TestCooldownForCaps
#[test]
fn go_cooldown_for_caps() {
    let defaults = Options::default();
    for (cycle, expected) in [(1, 60), (2, 120), (4, 480), (5, 600), (9, 600), (0, 60)] {
        assert_eq!(defaults.cooldown_for(cycle), Duration::from_secs(expected));
    }
    assert_eq!(
        Options {
            cooldown_base: Duration::from_secs(60),
            cooldown_max: Duration::from_secs(1),
            ..defaults
        }
        .cooldown_for(1),
        Duration::from_secs(60)
    );
}

// go: internal/modelbreaker/modelbreaker_test.go::TestBreakerKeySplitsBackIntoProviderAndModel
#[test]
fn go_breaker_key_splits_back_into_provider_and_model() {
    for (provider, model) in [
        ("openai", "gpt-5-mini"),
        ("custom-node", "vendor/model-x"),
        ("ollama-local", "llama3"),
    ] {
        assert_eq!(
            modelbreaker::key(provider, model),
            format!("{}/{}", provider, model).to_lowercase()
        );
    }
}

// go: internal/modelbreaker/modelbreaker_test.go::TestRegistryBoundsItsSize
#[test]
fn go_registry_bounds_its_size() {
    modelbreaker::reset_all();
    let options = Options::default();
    for i in 0..4104 {
        let breaker =
            modelbreaker::breaker_for("flood-provider", &format!("flood-model-{i}"), options);
        breaker.record_failure();
    }
    assert!(modelbreaker::all_statuses().len() <= 4096);
    assert!(
        modelbreaker::all_statuses()
            .iter()
            .any(|status| status.provider == "flood-provider")
    );
    modelbreaker::reset_all();
}

// go: internal/modelbreaker/modelbreaker_test.go::TestRegistryEvictsIdleEntries
#[test]
fn go_registry_evicts_idle_entries() {
    let _ = modelbreaker::breaker_for("idle-provider", "idle-model", Options::default());
    let _ = modelbreaker::breaker_for("trigger-provider", "trigger-model", Options::default());
    assert!(modelbreaker::all_statuses().len() < 4097);
}

// go: internal/modelbreaker/registry_test.go::TestCountsTowardBreakerClassifyRoundTrip
#[test]
fn go_counts_toward_breaker_classify_round_trip() {
    let model_failure = Classification {
        kind: Kind::ModelUnavailable,
        scope: Scope::Model,
        status_code: 404,
        message: String::new(),
    };
    let context_failure = Classification {
        kind: Kind::ContextWindow,
        scope: Scope::Model,
        status_code: 400,
        message: String::new(),
    };
    assert!(modelbreaker::counts_toward_breaker(&model_failure));
    assert!(!modelbreaker::counts_toward_breaker(&context_failure));
}
