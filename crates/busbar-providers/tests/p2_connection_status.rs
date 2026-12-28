use chrono::{Duration, SecondsFormat, Utc};
use busbar_providers::connection_status as status;

fn timestamp(offset: Duration) -> String {
    (Utc::now() + offset).to_rfc3339_opts(SecondsFormat::Secs, true)
}

// go: internal/providers/connection_status_test.go::TestEffectiveStatus
#[test]
fn effective_status_matches_go_cases() {
    for (name, active, test_status, cooldown, last_error, expected) in [
        ("disabled", 0, "active", false, "", "disabled"),
        ("never probed", 1, "", false, "", "active"),
        ("unknown", 1, "unknown", false, "", "active"),
        ("untested with lock", 1, "", true, "", "unavailable"),
        ("active", 1, "active", false, "", "active"),
        ("expired unavailable", 1, "unavailable", false, "", "active"),
        ("locked unavailable", 1, "unavailable", true, "", "unavailable"),
        ("quota with lock", 1, "unavailable", true, "credit insufficient balance: balance=0", "quota_exhausted"),
        ("quota after cooldown", 1, "unavailable", false, "insufficient credit", "quota_exhausted"),
        ("per-minute quota is throttle", 1, "unavailable", true, "quota exceeded per minute", "rate_limited"),
        ("rate limit with lock", 1, "unavailable", true, "too many requests", "rate_limited"),
        ("invalid key", 1, "unavailable", false, "invalid api key", "unavailable"),
        ("revoked grant", 1, "unavailable", false, "invalid_grant", "unavailable"),
    ] {
        assert_eq!(status::effective_status(active, test_status, cooldown, last_error), expected, "{name}");
    }
}

// go: internal/providers/connection_status_test.go::TestIsEffectivelyActive
#[test]
fn effectively_active_matches_go_cases() {
    for (name, active, test_status, cooldown, last_error, expected) in [
        ("healthy", 1, "active", false, "", true),
        ("disabled", 0, "active", false, "", false),
        ("quota", 1, "unavailable", false, "balance=0", false),
        ("throttled", 1, "unavailable", true, "rate limit", false),
        ("success", 1, "success", false, "", true),
    ] {
        assert_eq!(status::is_effectively_active(active, test_status, cooldown, last_error), expected, "{name}");
    }
}

// go: internal/providers/connection_status_test.go::TestStatusVariant
#[test]
fn status_variant_matches_go_cases() {
    for (active, effective_status, expected) in [
        (0, "active", "default"), (1, "active", "success"), (1, "success", "success"),
        (1, "rate_limited", "warn"), (1, "quota_exhausted", "error"),
        (1, "unavailable", "error"), (1, "expired", "error"), (1, "error", "error"),
        (1, "something-else", "default"),
    ] {
        assert_eq!(status::status_variant(active, effective_status), expected);
    }
}

// go: internal/providers/connection_status_test.go::TestHasActiveCooldown
#[test]
fn active_cooldown_matches_go_cases() {
    let future = timestamp(Duration::hours(1));
    let past = timestamp(Duration::hours(-1));
    for (name, data, expected) in [
        ("empty", "".to_owned(), false),
        ("whitespace", "   ".to_owned(), false),
        ("no lock", r#"{"testStatus":"active"}"#.to_owned(), false),
        ("live model lock", format!(r#"{{"modelLock_gpt-5":"{future}"}}"#), true),
        ("expired model lock", format!(r#"{{"modelLock_gpt-5":"{past}"}}"#), false),
        ("null model lock", r#"{"modelLock_gpt-5":null}"#.to_owned(), false),
        ("empty model lock", r#"{"modelLock_gpt-5":""}"#.to_owned(), false),
        ("live rate limit", format!(r#"{{"rateLimitedUntil":"{future}"}}"#), true),
        ("expired rate limit", format!(r#"{{"rateLimitedUntil":"{past}"}}"#), false),
        ("null rate limit", r#"{"rateLimitedUntil":null}"#.to_owned(), false),
        ("malformed JSON", r#"{"modelLock_gpt-5":"#.to_owned(), false),
    ] {
        assert_eq!(status::has_active_cooldown(&data), expected, "{name}");
    }
}

// go: internal/providers/connection_status_test.go::TestConnectionStatus
#[test]
fn connection_status_matches_go_cases() {
    let future = timestamp(Duration::hours(1));
    let past = timestamp(Duration::hours(-1));
    for (name, active, data, expected_status, expected_active) in [
        ("empty", 1, String::new(), "active", true),
        ("null lock", 1, r#"{"modelLock_gpt-5":null}"#.into(), "active", true),
        ("expired lock", 1, format!(r#"{{"modelLock_gpt-5":"{past}"}}"#), "active", true),
        ("live lock", 1, format!(r#"{{"modelLock_gpt-5":"{future}"}}"#), "unavailable", false),
        ("quota map", 1, r#"{"testStatus":"unavailable","lastError":{"message":"credit insufficient balance: balance=0"}}"#.into(), "quota_exhausted", false),
        ("last error string", 1, r#"{"lastError":"invalid api key"}"#.into(), "unavailable", false),
        ("malformed", 1, "{not json".into(), "active", true),
    ] {
        assert_eq!(status::connection_status(active, &data), (expected_status.to_owned(), expected_active), "{name}");
    }
}

// go: internal/providers/connection_status_test.go::TestLooksLikeHelpers
#[test]
fn status_error_helpers_match_go_cases() {
    use busbar_providers::errors::{looks_like_permanent_failure, looks_like_quota_exhausted, looks_like_rate_limited, looks_like_throttle_window};
    assert!(looks_like_quota_exhausted("credit insufficient balance: balance=0"));
    assert!(!looks_like_quota_exhausted("invalid request body"));
    assert!(looks_like_throttle_window("quota exceeded per minute"));
    assert!(looks_like_permanent_failure("401 Unauthorized"));
    assert!(looks_like_rate_limited("429 Too Many Requests"));
}
