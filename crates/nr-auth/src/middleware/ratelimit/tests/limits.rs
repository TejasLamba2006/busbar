//! Limit resolution, windows, TPM buckets, IP and provider scopes, remaining-allowance headers.

use super::*;
use crate::middleware::ratelimit::quota::{RemainingQuota, write_remaining_headers};
use axum::http::HeaderMap;
use std::time::Instant;

fn defaults(limits: Limits) -> Defaults {
    Arc::new(move || limits.clone())
}

fn resolve(key: &ApiKey, defaults: Option<&Defaults>) -> Limits {
    limits_for(key, defaults, None)
}

// go: internal/middleware/ratelimit_queue_quota_test.go::TestLimitsForResolvesQuotaAndQueue
#[test]
fn limits_for_resolves_quota_and_queue() {
    let limits = resolve(
        &api_key("", "", json!({"tokenQuota": 1234, "queueTimeoutMs": 2500})),
        None,
    );
    assert_eq!(limits.token_quota, 1234);
    assert_eq!(limits.queue_timeout, ms(2500));
}

// go: internal/middleware/ratelimit_queue_quota_test.go::TestLimitsForDefaultQueueTimeout
#[test]
fn limits_for_default_queue_timeout() {
    let capped = resolve(&api_key("", "", json!({"rateLimitConcurrency": 3})), None);
    assert_eq!(capped.queue_timeout, DEFAULT_QUEUE_TIMEOUT);
    let uncapped = resolve(&api_key("", "", json!({})), None);
    assert_eq!(uncapped.queue_timeout, Duration::ZERO);
    let explicit = resolve(
        &api_key(
            "",
            "",
            json!({"rateLimitConcurrency": 2, "queueTimeoutMs": 250}),
        ),
        None,
    );
    assert_eq!(explicit.queue_timeout, ms(250));
}

// go: internal/middleware/ratelimit_queue_quota_test.go::TestGlobalConcurrencyDefaultDoesNotQueue
#[test]
fn global_concurrency_default_does_not_queue() {
    let global = defaults(Limits {
        concurrency: 4,
        ..Limits::default()
    });
    let only_global = resolve(&api_key("k", "", json!({})), Some(&global));
    assert_eq!(
        only_global.concurrency, 4,
        "concurrency from the global fallback"
    );
    assert_eq!(
        only_global.queue_timeout,
        Duration::ZERO,
        "a global-only cap refuses at once"
    );
    let opted_in = resolve(
        &api_key("k", "", json!({"queueTimeoutMs": 500})),
        Some(&global),
    );
    assert_eq!(opted_in.queue_timeout, ms(500));
    let per_key = resolve(&api_key("k", "", json!({"rateLimitConcurrency": 4})), None);
    assert_eq!(per_key.queue_timeout, DEFAULT_QUEUE_TIMEOUT);
}

// go: internal/middleware/ratelimit_queue_quota_test.go::TestRateLimitScopeLabelsTruthfully
#[test]
fn rate_limit_scope_labels_truthfully() {
    use super::super::layer::rate_limit_scope;
    for (input, want) in [
        ("concurrency", "concurrency"),
        ("rpm", "rpm"),
        ("tpm", "tpm"),
        ("token_quota", "token_quota"),
        ("something-else", "rpm"),
    ] {
        assert_eq!(rate_limit_scope(input), want, "{input}");
    }
}

// go: internal/middleware/ratelimit_queue_quota_test.go::TestCheckReturnsRefusedScope
#[tokio::test]
async fn check_returns_refused_scope() {
    let limiter = RateLimiter::new(MINUTE);
    assert!(
        limiter.check("c1", 1, 0, 0, 0).is_ok(),
        "first request should be allowed"
    );
    assert_eq!(limiter.check("c1", 1, 0, 0, 0).unwrap_err().1, "rpm");
    assert!(limiter.acquire("c2", 0, 1, Duration::ZERO).await.1);
    assert_eq!(
        limiter.check("c2", 0, 0, 1, 0).unwrap_err().1,
        "concurrency"
    );
}

// go: internal/middleware/ratelimit_review_fixes_test.go::TestRefundTPMReturnsQueueRefusalCharge
#[test]
fn refund_tpm_returns_queue_refusal_charge() {
    let limiter = RateLimiter::new(MINUTE);
    assert!(
        limiter.check_tpm("tpm-refund", 1000, 400, Instant::now()),
        "initial TPM charge refused"
    );
    let after_charge = bucket_tokens(&limiter, "tpm-refund");
    assert!(
        after_charge < 1000.0,
        "charge did not reduce the bucket: {after_charge}"
    );
    limiter.refund_tpm("tpm-refund", 1000, 400);
    let after_refund = bucket_tokens(&limiter, "tpm-refund");
    assert!(
        after_refund > after_charge,
        "refund did not return tokens: {after_charge} -> {after_refund}"
    );
    assert!(
        after_refund <= 1000.0,
        "refund exceeded the bucket limit: {after_refund}"
    );
}

// go: internal/middleware/ratelimit_review_fixes_test.go::TestRefundTPMIsCappedAtBucketLimit
#[test]
fn refund_tpm_is_capped_at_bucket_limit() {
    let limiter = RateLimiter::new(MINUTE);
    assert!(limiter.check_tpm("tpm-cap", 100, 10, Instant::now()));
    limiter.refund_tpm("tpm-cap", 100, 100_000);
    assert!(
        bucket_tokens(&limiter, "tpm-cap") <= 100.0,
        "oversized refund must stay in the bucket"
    );
}

// go: internal/middleware/ratelimit_review_fixes_test.go::TestRefundTPMNoBucketIsSafe
#[test]
fn refund_tpm_without_a_bucket_is_safe() {
    let limiter = RateLimiter::new(MINUTE);
    limiter.refund_tpm("never-charged", 1000, 500);
    assert!(
        !limiter.lock().tokens.contains_key("never-charged"),
        "refund created a bucket"
    );
    limiter.refund_tpm("k", 0, 100);
    limiter.refund_tpm("k", 100, 0);
    limiter.refund_tpm("", 100, 100);
}

// go: internal/middleware/ratelimit_review_fixes_test.go::TestRefundTPMThenSettleIsConsistent
#[test]
fn refund_then_settle_is_consistent() {
    let limiter = RateLimiter::new(MINUTE);
    assert!(limiter.check_tpm("refund-settle", 1000, 300, Instant::now()));
    limiter.refund_tpm("refund-settle", 1000, 300);
    assert!(bucket_tokens(&limiter, "refund-settle") <= 1000.0);
    limiter.settle_token_usage("refund-settle", 1000, 0, 100_000);
    assert!(
        bucket_tokens(&limiter, "refund-settle") >= 0.0,
        "bucket went negative after settle"
    );
}

// go: internal/middleware/ratelimit_review_fixes_test.go::TestLimitsForGlobalDefaultDisabled
#[test]
fn limits_for_global_default_disabled() {
    let disabled = defaults(Limits::default());
    let limits = resolve(&api_key("k", "", json!({})), Some(&disabled));
    assert_eq!(
        (limits.concurrency, limits.queue_timeout),
        (0, Duration::ZERO)
    );
    let per_key = resolve(
        &api_key("k", "", json!({"rateLimitConcurrency": 2})),
        Some(&disabled),
    );
    assert_eq!(per_key.queue_timeout, DEFAULT_QUEUE_TIMEOUT);
}

// go: internal/middleware/ratelimit_review_fixes_test.go::TestLimitsForPerKeyOverridesGlobal
#[test]
fn limits_for_per_key_overrides_global() {
    let global = defaults(Limits {
        rpm: 10,
        tpm: 100,
        concurrency: 2,
        ..Limits::default()
    });
    let limits = resolve(
        &api_key(
            "k",
            "",
            json!({"rateLimitRPM": 50, "rateLimitTPM": 500, "rateLimitConcurrency": 8, "queueTimeoutMs": 250}),
        ),
        Some(&global),
    );
    assert_eq!((limits.rpm, limits.tpm, limits.concurrency), (50, 500, 8));
    assert_eq!(limits.queue_timeout, ms(250));
    // The API's camel-case spelling of the same columns resolves identically.
    let api_spelling = resolve(
        &api_key("k", "", json!({"rateLimitRpm": 50, "rateLimitTpm": 500})),
        None,
    );
    assert_eq!((api_spelling.rpm, api_spelling.tpm), (50, 500));
}

// go: internal/middleware/ratelimit_quota_boundary_test.go::TestGlobalDefaultsNeverInjectQuota
#[test]
fn global_defaults_never_inject_quota() {
    let global = defaults(Limits {
        rpm: 100,
        tpm: 5000,
        concurrency: 2,
        ..Limits::default()
    });
    let limits = resolve(&api_key("", "", json!({})), Some(&global));
    assert_eq!((limits.rpm, limits.tpm, limits.concurrency), (100, 5000, 2));
    assert_eq!(limits.token_quota, 0, "quota is per-key only");
    let with_quota = resolve(&api_key("", "", json!({"tokenQuota": 999})), Some(&global));
    assert_eq!(with_quota.token_quota, 999);
}

// go: internal/middleware/ratelimit_limits_test.go::TestCheckWithWindowsBlocksDailyCeiling
#[test]
fn check_with_windows_blocks_daily_ceiling() {
    let limiter = RateLimiter::new(MINUTE);
    for index in 0..3 {
        assert!(
            limiter
                .check_with_windows("daily", 0, 0, 3, 0, 0, 0)
                .is_ok(),
            "request {index} refused"
        );
    }
    let (retry_after, scope) = limiter
        .check_with_windows("daily", 0, 0, 3, 0, 0, 0)
        .unwrap_err();
    assert_eq!(scope, "rpd");
    assert!(retry_after >= 1);
}

// go: internal/middleware/ratelimit_limits_test.go::TestCheckWithWindowsKeepsMinuteWindow
#[test]
fn check_with_windows_keeps_minute_window() {
    let limiter = RateLimiter::new(MINUTE);
    for _ in 0..2 {
        assert!(
            limiter
                .check_with_windows("burst", 2, 0, 100, 0, 0, 0)
                .is_ok()
        );
    }
    let (_, scope) = limiter
        .check_with_windows("burst", 2, 0, 100, 0, 0, 0)
        .unwrap_err();
    assert_eq!(scope, "rpm", "the narrowest blocked window names itself");
}

// go: internal/middleware/ratelimit_limits_test.go::TestWindowSpansShareOneStampList
#[test]
fn window_spans_share_one_stamp_list() {
    let limiter = RateLimiter::new(MINUTE);
    for _ in 0..5 {
        assert!(
            limiter
                .check_with_windows("shared", 0, 0, 10, 0, 0, 0)
                .is_ok()
        );
    }
    assert_eq!(limiter.lock().windows["shared"].stamps.len(), 5);
}

// go: internal/middleware/ratelimit_limits_test.go::TestNoCeilingStoresNoStamps
#[test]
fn no_ceiling_stores_no_stamps() {
    let limiter = RateLimiter::new(MINUTE);
    assert!(
        limiter
            .check_with_windows("uncapped", 0, 0, 0, 0, 0, 0)
            .is_ok()
    );
    assert!(
        !limiter.lock().windows.contains_key("uncapped"),
        "stamp list created without a ceiling"
    );
}

// go: internal/middleware/ratelimit_limits_test.go::TestAcquireIPBlocksPastHostCeiling
#[tokio::test]
async fn acquire_ip_blocks_past_host_ceiling() {
    let limiter = RateLimiter::new(MINUTE);
    let limits = IpLimits {
        per_minute: 2,
        ..IpLimits::default()
    };
    for index in 0..2 {
        assert!(
            limiter
                .acquire_ip("203.0.113.7", &limits, Duration::ZERO)
                .await
                .1,
            "request {index}"
        );
    }
    assert!(
        !limiter
            .acquire_ip("203.0.113.7", &limits, Duration::ZERO)
            .await
            .1,
        "past a ceiling of 2"
    );
    assert!(
        limiter
            .acquire_ip("198.51.100.9", &limits, Duration::ZERO)
            .await
            .1,
        "a second address was refused by the first address's budget"
    );
}

// go: internal/middleware/ratelimit_limits_test.go::TestAcquireIPWithoutCeilingIsFree
#[tokio::test]
async fn acquire_ip_without_ceiling_is_free() {
    let limiter = RateLimiter::new(MINUTE);
    assert!(
        limiter
            .acquire_ip("203.0.113.7", &IpLimits::default(), Duration::ZERO)
            .await
            .1
    );
    assert!(
        limiter.lock().windows.is_empty(),
        "an unconfigured IP admit left a window behind"
    );
}

// go: internal/middleware/ratelimit_limits_test.go::TestIPScopeKeyIsNamespaced
#[test]
fn ip_scope_key_is_namespaced() {
    assert_eq!(ip_scope_key("10.0.0.1"), "ip:10.0.0.1");
    assert!(!ip_scope_key("").is_empty());
}

// go: internal/middleware/ratelimit_limits_test.go::TestWindowRetryAfterUsesTheBlockingWindow
#[test]
fn window_retry_after_uses_the_blocking_window() {
    let limiter = RateLimiter::new(MINUTE);
    assert!(limiter.check_with_windows("hint", 0, 0, 1, 0, 0, 0).is_ok());
    let (retry_after, scope) = limiter
        .check_with_windows("hint", 0, 0, 1, 0, 0, 0)
        .unwrap_err();
    assert_eq!(scope, "rpd");
    assert!(
        retry_after > 61,
        "retryAfter = {retry_after}s for a daily refusal"
    );
}

// go: internal/middleware/ratelimit_limits_test.go::TestAcquireIPConcurrencyMapStaysBounded
#[tokio::test]
async fn acquire_ip_concurrency_map_stays_bounded() {
    let limiter = RateLimiter::new(MINUTE);
    limiter.lock().max_keys = 20;
    let limits = IpLimits {
        concurrency: 5,
        ..IpLimits::default()
    };
    for index in 0..5000_usize {
        let ip = format!(
            "10.{}.{}.{}",
            index / 65536 % 256,
            index / 256 % 256,
            index % 256
        );
        assert!(
            limiter.acquire_ip(&ip, &limits, Duration::ZERO).await.1,
            "address {ip} refused"
        );
        limiter.release_concurrency(&ip_scope_key(&ip));
    }
    let inner = limiter.lock();
    assert!(
        inner.active.len() <= inner.max_keys,
        "active map holds {} entries",
        inner.active.len()
    );
}

fn assert_bucket_near(limiter: &RateLimiter, scope: &str, want: f64, tolerance: f64) {
    let got = bucket_tokens(limiter, scope);
    assert!(got >= 0.0, "no token bucket was created for {scope}");
    assert!(
        (got - want).abs() <= tolerance,
        "bucket tokens for {scope} = {got:.1}, want {want:.1} (±{tolerance})"
    );
}

// go: internal/middleware/ratelimit_provider_test.go::TestAcquireProvider_UnlimitedProviderIsNotTracked
#[tokio::test]
async fn unlimited_provider_is_not_tracked() {
    let limiter = RateLimiter::new(MINUTE);
    let outcome = limiter
        .acquire_provider("node-nara", &Limits::default(), 5_000)
        .await;
    assert!(
        matches!(outcome, Ok(None)),
        "a provider with no limits must return neither slot nor refusal"
    );
    assert_eq!(limiter.snapshot(&provider_scope_key("node-nara")), (0, 0));
}

// go: internal/middleware/ratelimit_provider_test.go::TestAcquireProvider_RPMRefusesOnceTheWindowIsFull
#[tokio::test]
async fn provider_rpm_refuses_once_the_window_is_full() {
    let limiter = RateLimiter::new(MINUTE);
    let limits = Limits {
        rpm: 1,
        ..Limits::default()
    };
    let mut slot = limiter
        .acquire_provider("node-nara", &limits, 0)
        .await
        .unwrap()
        .unwrap();
    slot.release();
    let mut other = limiter
        .acquire_provider("node-kopi", &limits, 0)
        .await
        .unwrap()
        .unwrap();
    other.release();
    let refusal = limiter
        .acquire_provider("node-nara", &limits, 0)
        .await
        .err()
        .expect("refusal");
    assert_eq!(refusal.axis, "rpm");
    assert_eq!(refusal.limit, 1);
    assert!(refusal.retry_after > Duration::ZERO);
}

// go: internal/middleware/ratelimit_provider_test.go::TestAcquireProvider_ConcurrencySlotIsReleasedOnRelease
#[tokio::test]
async fn provider_concurrency_slot_is_released_on_release() {
    let limiter = RateLimiter::new(MINUTE);
    let limits = Limits {
        concurrency: 1,
        ..Limits::default()
    };
    let scope = provider_scope_key("node-nara");
    let mut first = limiter
        .acquire_provider("node-nara", &limits, 0)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        limiter.snapshot(&scope).1,
        1,
        "active concurrency while in flight"
    );
    let busy = limiter
        .acquire_provider("node-nara", &limits, 0)
        .await
        .err()
        .expect("busy");
    assert_eq!(busy.axis, "concurrency");
    first.release();
    assert_eq!(limiter.snapshot(&scope).1, 0);
    let mut second = limiter
        .acquire_provider("node-nara", &limits, 0)
        .await
        .unwrap()
        .unwrap();
    second.release();
}

// go: internal/middleware/ratelimit_provider_test.go::TestAcquireProvider_QueueTimeoutRefusalNamesTheAxis
#[tokio::test]
async fn provider_queue_timeout_refusal_names_the_axis() {
    let limiter = RateLimiter::new(MINUTE);
    let limits = Limits {
        rpm: 1,
        concurrency: 1,
        queue_timeout: ms(30),
        ..Limits::default()
    };
    let _held = limiter
        .acquire_provider("node-nara", &limits, 0)
        .await
        .unwrap()
        .unwrap();
    let start = Instant::now();
    let waited = limiter
        .acquire_provider("node-nara", &limits, 0)
        .await
        .err()
        .expect("refusal");
    assert!(
        start.elapsed() >= ms(25),
        "refusal must wait out its 30ms queue timeout"
    );
    assert_eq!(waited.axis, "concurrency", "both axes capped");
    assert!(waited.retry_after >= secs(1));
}

// go: internal/middleware/ratelimit_provider_test.go::TestAcquireProvider_TPMRefusesPromptThatDoesNotFit
#[tokio::test]
async fn provider_tpm_refuses_prompt_that_does_not_fit() {
    let limiter = RateLimiter::new(MINUTE);
    let limits = Limits {
        tpm: 1_000,
        ..Limits::default()
    };
    let refusal = limiter
        .acquire_provider("node-nara", &limits, 5_000)
        .await
        .err()
        .expect("refusal");
    assert_eq!((refusal.axis, refusal.limit), ("tpm", 1_000));
    assert!(refusal.retry_after > Duration::ZERO);
}

// go: internal/middleware/ratelimit_provider_test.go::TestAcquireProvider_RefundsTPMWhenTheQueueRefuses
#[tokio::test]
async fn provider_refunds_tpm_when_the_queue_refuses() {
    let limiter = RateLimiter::new(MINUTE);
    let limits = Limits {
        rpm: 1,
        tpm: 1_000,
        ..Limits::default()
    };
    let scope = provider_scope_key("node-nara");
    let mut held = limiter
        .acquire_provider("node-nara", &limits, 100)
        .await
        .unwrap()
        .unwrap();
    held.release();
    assert_bucket_near(&limiter, &scope, 1_000.0, 50.0);
    let refused = limiter
        .acquire_provider("node-nara", &limits, 300)
        .await
        .err()
        .expect("rpm refusal");
    assert_eq!(refused.axis, "rpm");
    assert_bucket_near(&limiter, &scope, 1_000.0, 50.0);
}

// go: internal/middleware/ratelimit_provider_test.go::TestProviderSlot_SettleCorrectsOnlyAnUnderEstimate
#[tokio::test]
async fn provider_slot_settle_corrects_only_an_under_estimate() {
    let limiter = RateLimiter::new(MINUTE);
    let scope = provider_scope_key("node-nara");
    let limits = Limits {
        tpm: 1_000,
        ..Limits::default()
    };
    let mut slot = limiter
        .acquire_provider("node-nara", &limits, 100)
        .await
        .unwrap()
        .unwrap();
    assert_bucket_near(&limiter, &scope, 900.0, 50.0);
    slot.settle(300);
    assert_bucket_near(&limiter, &scope, 700.0, 50.0);
    slot.settle(50);
    assert_bucket_near(&limiter, &scope, 700.0, 50.0);
}

// go: internal/middleware/ratelimit_provider_test.go::TestProviderSlot_ReleaseRefundsAnUnsettledReservation
#[tokio::test]
async fn provider_slot_release_refunds_an_unsettled_reservation() {
    let limiter = RateLimiter::new(MINUTE);
    let scope = provider_scope_key("node-nara");
    let limits = Limits {
        tpm: 1_000,
        concurrency: 1,
        ..Limits::default()
    };
    let mut slot = limiter
        .acquire_provider("node-nara", &limits, 400)
        .await
        .unwrap()
        .unwrap();
    assert_bucket_near(&limiter, &scope, 600.0, 50.0);
    slot.release();
    assert_bucket_near(&limiter, &scope, 1_000.0, 50.0);
    assert_eq!(limiter.snapshot(&scope).1, 0);
}

// go: internal/middleware/ratelimit_provider_test.go::TestSnapshot_ExcludesStaleStamps
#[tokio::test]
async fn snapshot_excludes_stale_stamps() {
    let limiter = RateLimiter::new(MINUTE);
    let scope = provider_scope_key("node-nara");
    let limits = Limits {
        rpm: 5,
        ..Limits::default()
    };
    limiter
        .acquire_provider("node-nara", &limits, 0)
        .await
        .unwrap()
        .unwrap()
        .release();
    let stale = Instant::now()
        .checked_sub(secs(120))
        .expect("stale instant");
    limiter
        .lock()
        .windows
        .get_mut(&scope)
        .unwrap()
        .stamps
        .insert(0, stale);
    assert_eq!(limiter.snapshot(&scope).0, 1, "the live stamp only");
}

// go: internal/middleware/ratelimit_remaining_test.go::TestRemainingQuotaCountsTheInFlightRequest
#[test]
fn remaining_quota_counts_the_in_flight_request() {
    let limiter = RateLimiter::new(MINUTE);
    let limits = Limits {
        rpm: 5,
        ..Limits::default()
    };
    for _ in 0..2 {
        assert!(limiter.check("k-remaining", limits.rpm, 0, 0, 0).is_ok());
    }
    let quota = limiter.remaining_quota("k-remaining", &limits);
    assert_eq!(quota.axes.len(), 1, "the single armed RPM axis");
    let axis = &quota.axes[0];
    assert_eq!(
        (axis.name.as_str(), axis.limit, axis.remaining),
        ("RPM", 5, 3)
    );
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    assert!(quota.reset > now, "reset must be a future epoch");
    let mut headers = HeaderMap::new();
    write_remaining_headers(&mut headers, &quota);
    let get = |name: &str| {
        headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_owned()
    };
    assert_eq!(get("x-ratelimit-limit-rpm"), "5");
    assert_eq!(get("x-ratelimit-remaining-rpm"), "3");
    assert_eq!(get("x-ratelimit-limit"), "5");
    assert_eq!(get("x-ratelimit-remaining"), "3");
    assert!(
        !get("x-ratelimit-reset").is_empty(),
        "X-RateLimit-Reset missing"
    );
    assert_eq!(
        get("x-ratelimit-limit-tpm"),
        "",
        "absent for an unarmed axis"
    );
}

// go: internal/middleware/ratelimit_remaining_test.go::TestRemainingQuotaTokenAxisReflectsTheCharge
#[test]
fn remaining_quota_token_axis_reflects_the_charge() {
    let limiter = RateLimiter::new(MINUTE);
    let limits = Limits {
        tpm: 1000,
        ..Limits::default()
    };
    assert!(
        limiter.check("k-tpm", 0, limits.tpm, 0, 400).is_ok(),
        "a full bucket must admit"
    );
    let quota = limiter.remaining_quota("k-tpm", &limits);
    assert!(quota.axes.len() == 1 && quota.axes[0].name == "TPM");
    assert!(
        (600..=1000).contains(&quota.axes[0].remaining),
        "remaining = {}",
        quota.axes[0].remaining
    );
    assert_eq!(quota.axes[0].limit, 1000);
}

// go: internal/middleware/ratelimit_remaining_test.go::TestRemainingQuotaConcurrencyAxisCountsInFlight
#[tokio::test]
async fn remaining_quota_concurrency_axis_counts_in_flight() {
    let limiter = RateLimiter::new(MINUTE);
    let limits = Limits {
        concurrency: 2,
        ..Limits::default()
    };
    assert!(
        limiter
            .acquire("k-conc", 0, limits.concurrency, secs(1))
            .await
            .1
    );
    let quota = limiter.remaining_quota("k-conc", &limits);
    assert!(quota.axes.len() == 1 && quota.axes[0].name == "Concurrency");
    assert_eq!(quota.axes[0].remaining, 1, "1 of 2 slots held");
    limiter.release_concurrency("k-conc");
    assert_eq!(
        limiter.remaining_quota("k-conc", &limits).axes[0].remaining,
        2
    );
}

// go: internal/middleware/ratelimit_remaining_test.go::TestRemainingQuotaIsInertWithoutArmedAxes
#[test]
fn remaining_quota_is_inert_without_armed_axes() {
    let limiter = RateLimiter::new(MINUTE);
    assert!(limiter.check("k-none", 0, 0, 0, 0).is_ok());
    let quota: RemainingQuota = limiter.remaining_quota("k-none", &Limits::default());
    assert!(quota.axes.is_empty() && quota.reset == 0);
    let mut headers = HeaderMap::new();
    write_remaining_headers(&mut headers, &quota);
    assert!(
        headers.is_empty(),
        "no header when no axis is armed: {headers:?}"
    );
}

// go: internal/middleware/ratelimit_remaining_test.go::TestRemainingQuotaNeverReportsNegative
#[test]
fn remaining_quota_never_reports_negative() {
    let limiter = RateLimiter::new(MINUTE);
    let now = Instant::now();
    limiter.lock().windows.insert(
        "k-at-ceiling".into(),
        SlidingWindow {
            stamps: vec![now, now],
        },
    );
    let quota = limiter.remaining_quota(
        "k-at-ceiling",
        &Limits {
            rpm: 1,
            ..Limits::default()
        },
    );
    assert!(quota.axes.iter().all(|axis| axis.remaining >= 0));
    assert!(
        quota.axes.len() == 1 && quota.axes[0].remaining == 0,
        "one RPM axis floored at 0"
    );
}

// go: internal/middleware/ratelimit_tokens_test.go::TestEstimatePromptTokens
#[test]
fn estimate_prompt_tokens_covers_every_wire_shape() {
    let cases = [
        (
            "openai chat",
            r#"{"model":"gpt-4o","messages":[{"role":"user","content":"hello there"}]}"#,
            1,
        ),
        (
            "anthropic messages",
            r#"{"model":"claude","system":"be brief","messages":[{"role":"user","content":"explain this"}]}"#,
            1,
        ),
        (
            "tool schemas count",
            r#"{"messages":[{"role":"user","content":"go"}],"tools":[{"name":"read_file","description":"reads a file from disk","input_schema":{"type":"object","properties":{"path":{"type":"string"}}}}]}"#,
            5,
        ),
        (
            "gemini contents",
            r#"{"contents":[{"role":"user","parts":[{"text":"hello"}]}]}"#,
            1,
        ),
        (
            "responses input",
            r#"{"model":"gpt-5","input":[{"role":"user","content":[{"type":"input_text","text":"hello"}]}]}"#,
            1,
        ),
    ];
    for (name, body, above) in cases {
        assert!(estimate_prompt_tokens(body.as_bytes()) >= above, "{name}");
    }
    assert_eq!(estimate_prompt_tokens(b""), 0, "empty body");
}

// go: internal/middleware/ratelimit_tokens_test.go::TestEstimatePromptTokensScalesWithContent
#[test]
fn estimate_prompt_tokens_scales_with_content() {
    let short = estimate_prompt_tokens(br#"{"messages":[{"role":"user","content":"hi"}]}"#);
    let long = estimate_prompt_tokens(
        format!(
            r#"{{"messages":[{{"role":"user","content":"{}"}}]}}"#,
            "word ".repeat(200)
        )
        .as_bytes(),
    );
    assert!(
        long > short,
        "long prompt estimated at {long}, not more than short {short}"
    );
}

// go: internal/middleware/ratelimit_settle_test.go::TestSettleReconcilesUnderEstimate
#[test]
fn settle_reconciles_under_estimate() {
    let limiter = RateLimiter::new(MINUTE);
    assert!(limiter.check("settle", 0, 1000, 0, 100).is_ok());
    let after_charge = bucket_tokens(&limiter, "settle");
    limiter.settle_token_usage("settle", 1000, 100, 300);
    let after_under = bucket_tokens(&limiter, "settle");
    assert!(
        after_under < after_charge,
        "under-estimate settle did not charge extra"
    );
    limiter.settle_token_usage("settle", 1000, 500, 100);
    assert_eq!(
        bucket_tokens(&limiter, "settle"),
        after_under,
        "over-estimate must not refund"
    );
}

// go: internal/middleware/ratelimit_settle_test.go::TestSettleThroughContext
#[test]
fn settle_through_the_registered_settler() {
    let limiter = RateLimiter::new(MINUTE);
    assert!(limiter.check("ctx-settle", 0, 1000, 0, 100).is_ok());
    let settle_limiter = Arc::clone(&limiter);
    let settler = TokenSettler(Arc::new(move |actual| {
        settle_limiter.settle_token_usage("ctx-settle", 1000, 100, actual);
    }));
    let before = bucket_tokens(&limiter, "ctx-settle");
    settler.settle(400);
    assert!(
        bucket_tokens(&limiter, "ctx-settle") < before,
        "settler did not charge the under-estimate"
    );
}

// go: internal/middleware/ratelimit_settle_test.go::TestSettleNoopWithoutReservation
#[test]
fn settle_is_a_noop_without_a_reservation() {
    let limiter = RateLimiter::new(MINUTE);
    limiter.settle_token_usage("never-charged", 1000, 10, 500);
    assert!(
        !limiter.lock().tokens.contains_key("never-charged"),
        "settle created a bucket"
    );
}
