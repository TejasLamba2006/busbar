use std::time::Duration;

use busbar_chat::retry::{
    BILLING_HOLDOUT_COOLDOWN, BILLING_HOLDOUT_MAX_COOLDOWN, UpstreamFailure,
    retryable_cooldown_sec,
};

// The retry delay uses this provider's declared generic quota cooldown as input only; billing
// exhaustion has its own 24-hour window.
const GENERIC_QUOTA_COOLDOWN: Duration = Duration::from_millis(
    busbar_providers::errors::QUOTA_EXHAUSTED_COOLDOWN_MS,
);

// go: internal/handlers/chat/quota_402_holdout_test.go::Test402HoldoutUsesBillingWindowNotQuotaCooldown
#[test]
fn billing_holdout_uses_24_hour_window() {
    let failure = UpstreamFailure::new(402, r#"{"error":{"message":"Your credit balance is too low to access the API"}}"#);
    assert_eq!(
        retryable_cooldown_sec(402, GENERIC_QUOTA_COOLDOWN, Some(&failure), "deepseek"),
        BILLING_HOLDOUT_COOLDOWN.as_secs() as i64,
    );
}

// go: internal/handlers/chat/quota_402_holdout_test.go::Test402HoldoutHonorsResetHint
#[test]
fn billing_holdout_honors_retry_after_and_body_reset() {
    let mut retry = UpstreamFailure::new(402, String::new());
    retry.headers.insert("retry-after", "172800".parse().unwrap());
    assert_eq!(
        retryable_cooldown_sec(402, GENERIC_QUOTA_COOLDOWN, Some(&retry), "deepseek"),
        48 * 3600,
    );

    let reset = chrono::Utc::now() + chrono::Duration::days(30);
    let failure = UpstreamFailure::new(402, format!(r#"{{"error":{{"resets_at":"{}"}}}}"#, reset.to_rfc3339()));
    let delay = retryable_cooldown_sec(402, GENERIC_QUOTA_COOLDOWN, Some(&failure), "deepseek");
    assert!((29 * 24 * 3600..=31 * 24 * 3600).contains(&delay), "reset delay {delay}");
}

// go: internal/handlers/chat/quota_402_holdout_test.go::Test402HoldoutCapsHostileHint
#[test]
fn billing_holdout_caps_hostile_retry_after() {
    let mut failure = UpstreamFailure::new(402, String::new());
    failure.headers.insert("retry-after", "99999999".parse().unwrap());
    assert_eq!(
        retryable_cooldown_sec(402, GENERIC_QUOTA_COOLDOWN, Some(&failure), "deepseek"),
        BILLING_HOLDOUT_MAX_COOLDOWN.as_secs() as i64,
    );
}

// go: internal/handlers/chat/quota_402_holdout_test.go::Test402HoldoutLeavesOther4xxUnchanged
#[test]
fn non_billing_4xx_keeps_base_cooldown_and_429_keeps_retry_after() {
    let bad_request = UpstreamFailure::new(400, r#"{"error":{"message":"bad request"}}"#);
    assert_eq!(retryable_cooldown_sec(400, Duration::from_secs(30), Some(&bad_request), "deepseek"), 30);
    let mut rate_limited = UpstreamFailure::new(429, String::new());
    rate_limited.headers.insert("retry-after", "90".parse().unwrap());
    assert_eq!(retryable_cooldown_sec(429, Duration::from_secs(2), Some(&rate_limited), "deepseek"), 90);
}
