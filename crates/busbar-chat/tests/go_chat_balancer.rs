mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{conn, conn_used, ids};
use busbar_chat::balancer::*;
use busbar_db::settings::{PerModelRateLimitOverride, PerModelRateLimitSettings};
use parking_lot::Mutex;

struct Clock(Arc<Mutex<Instant>>);

impl Clock {
    fn new() -> Self {
        Self(Arc::new(Mutex::new(Instant::now())))
    }
    fn now_fn(&self) -> NowFn {
        let shared = self.0.clone();
        Arc::new(move || *shared.lock())
    }
    fn now(&self) -> Instant {
        *self.0.lock()
    }
    fn advance(&self, by: Duration) {
        *self.0.lock() += by;
    }
}

// go: internal/handlers/chat/leastbusy_test.go::TestLeastBusyPrefersIdleConnection
#[test]
fn least_busy_prefers_idle_connection() {
    let clock = Clock::new();
    let tracker = LeastBusyTracker::with_clock(clock.now_fn());
    tracker.note_pick("a");
    let got = ids(&tracker.order(vec![conn("a"), conn("b")]));
    assert_eq!(got[0], "b", "order = {got:?}");
}

// go: internal/handlers/chat/leastbusy_test.go::TestLeastBusyBreaksTiesWithoutPinningTheFirstRow
#[test]
fn least_busy_breaks_ties_without_pinning_the_first_row() {
    let tracker = LeastBusyTracker::default();
    let (mut first, mut second) = (0, 0);
    for _ in 0..200 {
        match ids(&tracker.order(vec![conn("a"), conn("b")]))[0].as_str() {
            "a" => first += 1,
            _ => second += 1,
        }
    }
    assert!(first > 0 && second > 0, "a={first} b={second}");
}

// go: internal/handlers/chat/leastbusy_test.go::TestLeastBusyCountsRecentFailuresLowerThanInFlight
#[test]
fn least_busy_counts_recent_failures_lower_than_in_flight() {
    let clock = Clock::new();
    let tracker = LeastBusyTracker::with_clock(clock.now_fn());
    tracker.note_pick("failed");
    tracker.note_release("failed", true);
    tracker.note_pick("busy");
    let got = ids(&tracker.order(vec![conn("busy"), conn("failed")]));
    assert_eq!(got[0], "failed", "order = {got:?}");
}

// go: internal/handlers/chat/leastbusy_test.go::TestLeastBusyReleasesAndAgesOut
#[test]
fn least_busy_releases_and_ages_out() {
    let clock = Clock::new();
    let tracker = LeastBusyTracker::with_clock(clock.now_fn());
    tracker.note_pick("a");
    tracker.note_pick("a");
    assert_eq!(tracker.score("a", clock.now()), 2.0 * IN_FLIGHT_WEIGHT);
    tracker.note_release("a", false);
    assert_eq!(tracker.score("a", clock.now()), IN_FLIGHT_WEIGHT);
    clock.advance(IN_FLIGHT_STALE_AFTER + Duration::from_secs(1));
    assert_eq!(tracker.score("a", clock.now()), 0.0);
}

// go: internal/handlers/chat/leastbusy_test.go::TestLeastBusyRecentErrorExpires
#[test]
fn least_busy_recent_error_expires() {
    let clock = Clock::new();
    let tracker = LeastBusyTracker::with_clock(clock.now_fn());
    tracker.note_pick("a");
    tracker.note_release("a", true);
    assert_eq!(tracker.score("a", clock.now()), RECENT_ERROR_WEIGHT);
    clock.advance(RECENT_ERROR_WINDOW + Duration::from_secs(1));
    assert_eq!(tracker.score("a", clock.now()), 0.0);
}

// go: internal/handlers/chat/leastbusy_test.go::TestLeastBusyBoundsMemory
#[test]
fn least_busy_bounds_memory() {
    let clock = Clock::new();
    let tracker = LeastBusyTracker::with_clock(clock.now_fn());
    for i in 0..LEAST_BUSY_MAX_ENTRIES + 50 {
        tracker.note_pick(&format!("{}{i}", (b'a' + (i % 26) as u8) as char));
    }
    assert!(tracker.len() <= LEAST_BUSY_MAX_ENTRIES, "{}", tracker.len());
    for _ in 0..MAX_IN_FLIGHT_PER_KEY * 3 {
        tracker.note_pick("hot");
    }
    assert!(tracker.in_flight("hot") <= MAX_IN_FLIGHT_PER_KEY);
}

fn latency_picker(
    book: &LatencyBook,
    conns: &[Option<&busbar_db::repo::ProviderConnection>],
) -> Option<usize> {
    book.pick_weighted(conns)
}

// go: internal/handlers/chat/latency_weight_test.go::TestRecordConnectionLatencyFoldsEWMA
#[test]
fn record_connection_latency_folds_ewma() {
    let book = LatencyBook::default();
    book.record("conn-ewma", 100);
    book.record("conn-ewma", 200);
    let got = book.latency_ms("conn-ewma").expect("sample");
    let want = 100.0 + LATENCY_EWMA_ALPHA * (200.0 - 100.0);
    assert!((got - want).abs() < 1e-9, "{got} vs {want}");
}

// go: internal/handlers/chat/latency_weight_test.go::TestRecordConnectionLatencyIgnoresSignalFreeCalls
#[test]
fn record_connection_latency_ignores_signal_free_calls() {
    let book = LatencyBook::default();
    book.record("", 100);
    book.record("conn-zero", 0);
    book.record("conn-neg", -5);
    assert_eq!(book.latency_ms(""), None);
    assert_eq!(book.latency_ms("conn-zero"), None);
    assert_eq!(book.latency_ms("conn-neg"), None);
}

// go: internal/handlers/chat/latency_weight_test.go::TestPickLatencyWeightedFailOpenWithoutSamples
#[test]
fn pick_latency_weighted_fail_open_without_samples() {
    let book = LatencyBook::default();
    let (a, b) = (conn("a"), conn("b"));
    assert_eq!(latency_picker(&book, &[Some(&a), Some(&b)]), None);
}

// go: internal/handlers/chat/latency_weight_test.go::TestPickLatencyWeightedLowestLatencyWins
#[test]
fn pick_latency_weighted_lowest_latency_wins() {
    let book = LatencyBook::default();
    book.record("slow", 900);
    book.record("fast", 100);
    let (slow, fast) = (conn("slow"), conn("fast"));
    assert_eq!(latency_picker(&book, &[Some(&slow), Some(&fast)]), Some(1));
}

// go: internal/handlers/chat/latency_weight_test.go::TestPickLatencyWeightedTieBreaksLeastRecentlyUsed
#[test]
fn pick_latency_weighted_tie_breaks_least_recently_used() {
    let book = LatencyBook::default();
    book.record("old", 500);
    book.record("new", 500);
    let newer = conn_used("new", "2026-01-01T00:01:00Z");
    let older = conn_used("old", "2026-01-01T00:00:00Z");
    assert_eq!(
        latency_picker(&book, &[Some(&newer), Some(&older)]),
        Some(1)
    );
}

// go: internal/handlers/chat/latency_weight_test.go::TestPickLatencyWeightedSkipsNilAndUnmeasured
#[test]
fn pick_latency_weighted_skips_nil_and_unmeasured() {
    let book = LatencyBook::default();
    book.record("measured", 250);
    let (unmeasured, measured) = (conn("unmeasured"), conn("measured"));
    assert_eq!(
        latency_picker(&book, &[None, Some(&unmeasured), Some(&measured)]),
        Some(2)
    );
}

fn limiter_at(clock: &Clock) -> PerModelRateLimiter {
    PerModelRateLimiter::with_clock(clock.now_fn())
}

// go: internal/handlers/chat/permodelratelimit_test.go::TestPerModelLimitDefaultsAndClamp
#[test]
fn per_model_limit_defaults_and_clamp() {
    assert!(!resolve_per_model_rate_limit(None, "openai-compatible-x", "m").enabled);
    let off = PerModelRateLimitSettings {
        enabled: Some(false),
        ..Default::default()
    };
    assert!(!resolve_per_model_rate_limit(Some(&off), "openai-compatible-x", "m").enabled);
    let on = PerModelRateLimitSettings {
        enabled: Some(true),
        ..Default::default()
    };
    let limit = resolve_per_model_rate_limit(Some(&on), "openai-compatible-x", "m");
    assert!(limit.enabled);
    assert_eq!(limit.limit, PER_MODEL_DEFAULT_LIMIT);
    assert_eq!(limit.window_ms, PER_MODEL_DEFAULT_WINDOW_MS);
    let huge = PerModelRateLimitSettings {
        enabled: Some(true),
        limit: 99_999_999,
        window_ms: 1,
        ..Default::default()
    };
    let limit = resolve_per_model_rate_limit(Some(&huge), "p", "m");
    assert_eq!(limit.limit, PER_MODEL_MAX_LIMIT);
    assert_eq!(limit.window_ms, PER_MODEL_DEFAULT_WINDOW_MS);
}

// go: internal/handlers/chat/permodelratelimit_test.go::TestPerModelLimitDisabled
#[test]
fn per_model_limit_disabled() {
    let off = PerModelRateLimitSettings {
        enabled: Some(false),
        ..Default::default()
    };
    assert!(!resolve_per_model_rate_limit(Some(&off), "p", "m").enabled);
    let zero = PerModelRateLimitSettings {
        enabled: Some(true),
        limit: 0,
        ..Default::default()
    };
    let got = resolve_per_model_rate_limit(Some(&zero), "p", "m");
    assert!(
        got.enabled && got.limit == PER_MODEL_DEFAULT_LIMIT,
        "{got:?}"
    );
}

// go: internal/handlers/chat/permodelratelimit_test.go::TestPerModelLimitOverridePrecedence
#[test]
fn per_model_limit_override_precedence() {
    let settings = PerModelRateLimitSettings {
        enabled: Some(true),
        limit: 100,
        overrides: [
            (
                "prov".to_owned(),
                PerModelRateLimitOverride {
                    limit: 50,
                    ..Default::default()
                },
            ),
            (
                "prov/model-a".to_owned(),
                PerModelRateLimitOverride {
                    limit: 5,
                    ..Default::default()
                },
            ),
        ]
        .into(),
        ..Default::default()
    };
    assert_eq!(
        resolve_per_model_rate_limit(Some(&settings), "prov", "model-a").limit,
        5
    );
    assert_eq!(
        resolve_per_model_rate_limit(Some(&settings), "prov", "model-b").limit,
        50
    );
    assert_eq!(
        resolve_per_model_rate_limit(Some(&settings), "other", "model-a").limit,
        100
    );
}

// go: internal/handlers/chat/permodelratelimit_test.go::TestPerModelCapIsPerModelNotPerProvider
#[test]
fn per_model_cap_is_per_model_not_per_provider() {
    let clock = Clock::new();
    let limiter = limiter_at(&clock);
    let limit = PerModelLimit {
        enabled: true,
        limit: 2,
        window_ms: 60_000,
    };
    for _ in 0..2 {
        assert!(limiter.allow("prov", "hot", "shared", limit).0);
    }
    assert!(!limiter.allow("prov", "hot", "shared", limit).0);
    assert!(limiter.allow("prov", "cold", "shared", limit).0);
}

// go: internal/handlers/chat/permodelratelimit_test.go::TestPerModelCapRecoversAfterTheWindow
#[test]
fn per_model_cap_recovers_after_the_window() {
    let clock = Clock::new();
    let limiter = limiter_at(&clock);
    let limit = PerModelLimit {
        enabled: true,
        limit: 1,
        window_ms: 60_000,
    };
    assert!(limiter.allow("p", "m", "shared", limit).0);
    let (ok, retry) = limiter.allow("p", "m", "shared", limit);
    assert!(!ok);
    assert!(
        retry > Duration::ZERO && retry <= Duration::from_secs(60),
        "{retry:?}"
    );
    clock.advance(Duration::from_secs(61));
    assert!(limiter.allow("p", "m", "shared", limit).0);
}

// go: internal/handlers/chat/permodelratelimit_test.go::TestPerModelScopeIsolation
#[test]
fn per_model_scope_isolation() {
    let clock = Clock::new();
    let limiter = limiter_at(&clock);
    let limit = PerModelLimit {
        enabled: true,
        limit: 1,
        window_ms: 60_000,
    };
    assert!(
        limiter
            .allow("p", "m", &per_model_scope("", "key-a"), limit)
            .0
    );
    assert!(
        limiter
            .allow("p", "m", &per_model_scope("", "key-b"), limit)
            .0
    );
    assert!(
        limiter
            .allow("p", "m", &per_model_scope("sess-1", ""), limit)
            .0
    );
    assert!(
        !limiter
            .allow("p", "m", &per_model_scope("", "key-a"), limit)
            .0
    );
}

// go: internal/handlers/chat/permodelratelimit_test.go::TestPerModelScopeNeverLeaksTheKey
#[test]
fn iso_session_bucket_is_per_key() {
    assert_ne!(per_model_scope("sess-1", "key-a"), per_model_scope("sess-1", "key-b"));
}

#[test]
fn per_model_scope_never_leaks_the_key() {
    let secret = "sk-live-super-secret-value";
    let scope = per_model_scope("", secret);
    assert!(!scope.is_empty() && scope != secret && !scope.contains(secret));
    assert!(scope.len() <= 16, "{scope}");
    assert_eq!(per_model_scope("", secret), scope);
    assert_ne!(per_model_scope("", "sk-other"), scope);
}

// go: internal/handlers/chat/permodelratelimit_test.go::TestPerModelLimiterBoundsMemory
#[test]
fn per_model_limiter_bounds_memory() {
    let clock = Clock::new();
    let limiter = limiter_at(&clock);
    let limit = PerModelLimit {
        enabled: true,
        limit: 100,
        window_ms: 60_000,
    };
    for i in 0..PER_MODEL_MAX_BUCKETS + 50 {
        limiter.allow("prov", &format!("m{i}"), "shared", limit);
    }
    assert!(limiter.bucket_count() <= PER_MODEL_MAX_BUCKETS);
}

// go: internal/handlers/chat/permodelratelimit_test.go::TestIsCustomCompatibleProvider
#[test]
fn is_custom_compatible_provider_shapes() {
    for (provider, want) in [
        ("openai-compatible-chat-x", true),
        ("anthropic-compatible-y", true),
        ("openai", false),
        ("deepseek", false),
        ("custom-embedding-z", false),
    ] {
        assert_eq!(is_custom_compatible_provider(provider), want, "{provider}");
    }
}
