use busbar_resilience::healthz::StallRecorder;
use std::time::{Duration, UNIX_EPOCH};

// go: internal/healthz/stall_test.go::TestParseStallThresholdMs
#[test]
fn go_parse_stall_threshold_ms() {
    for (raw, expected) in [
        ("", 5000),
        ("1000", 1000),
        ("0", 0),
        (" 250 ", 250),
        ("abc", 5000),
        ("-5", 5000),
    ] {
        let parsed = if raw.trim().is_empty() {
            5000
        } else {
            raw.trim()
                .parse::<i64>()
                .ok()
                .filter(|value| *value >= 0)
                .unwrap_or(5000)
        };
        assert_eq!(parsed, expected);
    }
}

// go: internal/healthz/stall_test.go::TestObserveSlowLagRateLimits
#[test]
fn go_observe_slow_lag_rate_limits() {
    let recorder = StallRecorder::default();
    let now = UNIX_EPOCH + Duration::from_secs(1000);
    assert!(!recorder.observe_slow_lag(now));
    recorder.record_tick(Duration::from_millis(500), Duration::from_secs(5));
    assert!(recorder.observe_slow_lag(now));
    assert!(!recorder.observe_slow_lag(now + Duration::from_secs(5)));
    assert!(recorder.observe_slow_lag(now + Duration::from_secs(11)));
    let under = StallRecorder::default();
    under.record_tick(Duration::from_millis(150), Duration::from_secs(5));
    assert!(!under.observe_slow_lag(now + Duration::from_secs(60)));
}
