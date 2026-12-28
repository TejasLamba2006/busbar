use std::time::Duration;

use busbar_chat::retry::{
    MAX_RETRY_HINT_DELAY, UpstreamFailure, ceil_seconds, client_retry_after, kiro_wait_delay,
    retry_after_wait, retryable_cooldown_sec,
};

// go: internal/handlers/chat/kiro_retry_after_test.go::TestKiroWaitDelayCarriers
#[test]
fn kiro_wait_delay_reads_each_carrier_and_bounds_invalid_hints() {
    let cases = [
        (UpstreamFailure::new(429, "").with_header("x-amzn-kiro-ratelimit-retry-after", "12500"), Some(Duration::from_millis(12_500))),
        (UpstreamFailure::new(429, "").with_header("x-amz-retry-after", "27000"), Some(Duration::from_secs(27))),
        (UpstreamFailure::new(429, r#"{"message":"Too many requests","retryAfterMilliseconds":20000}"#), Some(Duration::from_secs(20))),
        (UpstreamFailure::new(429, r#"{"error":{"retryAfterMilliseconds":4500}}"#), Some(Duration::from_millis(4500))),
        (UpstreamFailure::new(429, r#"{"retryAfterMilliseconds":20000}"#).with_header("x-amz-retry-after", "5000"), Some(Duration::from_secs(20))),
        (UpstreamFailure::new(429, r#"{"message":"Too many requests"}"#), None),
        (UpstreamFailure::new(429, r#"{"retryAfterMilliseconds":-5}"#), None),
        (UpstreamFailure::new(429, format!(r#"{{"retryAfterMilliseconds":{}}}"#, MAX_RETRY_HINT_DELAY.as_millis() + 1)), None),
        (UpstreamFailure::new(429, r#"{"retryAfterMilliseconds":90000000}"#), None),
    ];
    for (failure, expected) in cases {
        assert_eq!(kiro_wait_delay(&failure), expected, "{:?}", failure.body);
    }
}

// go: internal/handlers/chat/kiro_retry_after_test.go::TestKiroWaitFeedsCooldownAndClientHeader
#[test]
fn kiro_wait_drives_account_cooldown_and_client_header() {
    let failure = UpstreamFailure::new(429, r#"{"error":{"message":"Too many requests","code":"rate_limit_exceeded"}}"#)
        .with_header("x-amzn-kiro-ratelimit-retry-after", "12500");
    assert_eq!(retry_after_wait(&failure), Some(Duration::from_millis(12_500)));
    assert_eq!(retryable_cooldown_sec(429, Duration::from_secs(2), Some(&failure), "kiro"), 13);
    assert_eq!(client_retry_after(&failure), "13");
    // A standard header still wins, byte for byte, even next to the Kiro carrier.
    let standard = failure.clone().with_header("retry-after", "60");
    assert_eq!(client_retry_after(&standard), "60");
    assert_eq!(ceil_seconds(Duration::from_millis(12_500)), 13);
}
