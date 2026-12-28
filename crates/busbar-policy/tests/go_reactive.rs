use chrono::{TimeZone, Utc};
use busbar_policy::schedule::{ReactiveState, normalize_reactive_reset_key, should_reactive_ping};

// go: internal/schedule/autoping_reactive_test.go::TestNormalizeReactiveResetKey
#[test]
fn normalize_reactive_reset_key_cases() {
    for (input, expected) in [
        ("2026-01-01T12:00:00Z", "2026-01-01T12:00:00Z"),
        ("2026-01-01T12:00:59.999Z", "2026-01-01T12:00:00Z"),
        ("2026-01-01T12:01:00Z", "2026-01-01T12:01:00Z"),
        ("not-a-time", "not-a-time"),
    ] {
        assert_eq!(normalize_reactive_reset_key(input), expected);
    }
}

// go: internal/schedule/autoping_reactive_test.go::TestShouldReactivePingCodexDedupeIsUnconditional
#[test]
fn codex_dedupe_is_unconditional() {
    let now = Utc.with_ymd_and_hms(2026, 1, 1, 12, 0, 0).unwrap();
    let reset = "2026-01-01T17:00:00Z";
    let state = ReactiveState {
        last_reset_at: reset.into(),
        ..ReactiveState::default()
    };
    assert_eq!(
        should_reactive_ping("codex", &state, "2026-01-01T15:00:00Z", reset, now),
        (false, String::new())
    );
    let next = "2026-01-01T17:01:00Z";
    assert_eq!(
        should_reactive_ping("codex", &state, reset, next, now),
        (true, next.into())
    );
}

// go: internal/schedule/autoping_reactive_test.go::TestShouldReactivePingRejectsInvalidTimestamps
#[test]
fn reactive_ping_rejects_invalid_timestamps() {
    let now = Utc.with_ymd_and_hms(2026, 1, 1, 12, 0, 0).unwrap();
    for invalid in ["not-a-time", "2026-13-99T99:99:99Z"] {
        assert_eq!(
            should_reactive_ping("claude", &ReactiveState::default(), "", invalid, now),
            (false, String::new())
        );
        let state = ReactiveState {
            last_reset_at: "2026-01-01T12:00:00Z".into(),
            ..ReactiveState::default()
        };
        assert_eq!(
            should_reactive_ping("codex", &state, "2026-01-01T12:00:00Z", invalid, now),
            (false, String::new())
        );
    }
}

// go: internal/schedule/autoping_reactive_test.go::TestReactiveCodexDriftThresholdAndMinInterval
#[test]
fn codex_drift_and_min_interval_boundaries() {
    let now = Utc.with_ymd_and_hms(2026, 1, 1, 12, 0, 0).unwrap();
    assert_eq!(
        should_reactive_ping(
            "codex",
            &ReactiveState::default(),
            "",
            "2026-01-01T12:00:00Z",
            now
        ),
        (false, String::new())
    );
    let cached = "2026-01-01T17:00:00Z";
    let below = "2026-01-01T17:00:29Z";
    assert_eq!(
        should_reactive_ping("codex", &ReactiveState::default(), cached, below, now),
        (false, String::new())
    );
    let over = "2026-01-01T17:01:00Z";
    let state = ReactiveState {
        last_ping_at: "2026-01-01T11:59:00Z".into(),
        ..ReactiveState::default()
    };
    assert_eq!(
        should_reactive_ping("codex", &state, below, over, now),
        (false, String::new())
    );
    let eligible = ReactiveState {
        last_ping_at: "2026-01-01T11:50:00Z".into(),
        ..ReactiveState::default()
    };
    assert_eq!(
        should_reactive_ping("codex", &eligible, below, over, now),
        (true, over.into())
    );
}

// go: internal/schedule/autoping_reactive_test.go::TestReactiveClaudeLeadCatchupDedupe
#[test]
fn claude_lead_and_dedupe() {
    let now = Utc.with_ymd_and_hms(2026, 1, 1, 11, 59, 57).unwrap();
    let reset = "2026-01-01T12:00:00Z";
    assert_eq!(
        should_reactive_ping("claude", &ReactiveState::default(), "", reset, now),
        (true, reset.into())
    );
    let pinged = ReactiveState {
        last_reset_at: reset.into(),
        ..ReactiveState::default()
    };
    assert_eq!(
        should_reactive_ping("claude", &pinged, reset, reset, now),
        (false, String::new())
    );
}

// go: internal/schedule/autoping_reactive_test.go::TestReactiveClaudeLateTickCatchesUpCachedDeadline
#[test]
fn claude_catches_up_cached_reset() {
    let now = Utc.with_ymd_and_hms(2026, 1, 1, 13, 0, 0).unwrap();
    let cached = "2026-01-01T13:00:00Z";
    let fresh = "2026-01-01T17:00:00Z";
    assert_eq!(
        should_reactive_ping("claude", &ReactiveState::default(), cached, fresh, now),
        (true, cached.into())
    );
}

// go: internal/schedule/autoping_reactive_test.go::TestReactiveNoOpWhenOff
#[test]
fn disabled_reactive_configuration_has_no_due_reset() {
    let now = Utc.with_ymd_and_hms(2026, 1, 1, 12, 0, 0).unwrap();
    let state = ReactiveState::default();
    assert_eq!(
        should_reactive_ping("codex", &state, "", "2026-01-01T17:00:00Z", now),
        (false, String::new())
    );
}
