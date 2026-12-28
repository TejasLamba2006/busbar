use chrono::{TimeZone, Utc};
use busbar_policy::schedule::{
    PingSchedule, PingScheduleInput, SLOT_GRACE, normalize_ping_schedule, parse_anchor,
};
use serde_json::json;

fn schedule() -> PingSchedule {
    normalize_ping_schedule(
        Some(&PingScheduleInput {
            enabled: Some(true),
            anchor: Some("09:30".into()),
            timezone: Some("UTC".into()),
            window_hours: Some(json!(5)),
            slots_per_day: Some(json!(3)),
        }),
        "UTC",
    )
    .expect("enabled valid schedule")
}

// go: internal/schedule/pingschedule_test.go::TestParseAnchorRejectsMalformedForms
#[test]
fn parse_anchor_rejects_malformed_forms() {
    for anchor in [
        "", "9", "0930", "9:3", "24:00", "09:60", "-1:30", "aa:bb", "9:30x", "+9:30",
    ] {
        assert_eq!(parse_anchor(anchor), None, "{anchor:?}");
    }
    for (anchor, want) in [
        ("09:30", (9, 30)),
        ("9:30", (9, 30)),
        ("00:00", (0, 0)),
        ("23:59", (23, 59)),
    ] {
        assert_eq!(parse_anchor(anchor), Some(want), "{anchor}");
    }
}

// go: internal/schedule/pingschedule_test.go::TestSlotsFollowTheAnchor
#[test]
fn slots_follow_anchor_and_realign_daily() {
    let schedule = schedule();
    assert_eq!(schedule.slot_labels(), ["09:30", "14:30", "19:30"]);
    let now = Utc.with_ymd_and_hms(2026, 10, 21, 9, 31, 0).unwrap();
    assert_eq!(
        schedule.next_slot(now).expect("next slot").at,
        Utc.with_ymd_and_hms(2026, 10, 21, 14, 30, 0).unwrap()
    );
    let late = Utc.with_ymd_and_hms(2026, 10, 21, 20, 0, 0).unwrap();
    assert_eq!(
        schedule.next_slot(late).expect("tomorrow slot").at,
        Utc.with_ymd_and_hms(2026, 10, 22, 9, 30, 0).unwrap()
    );
}

// go: internal/schedule/pingschedule_test.go::TestDueSlotRespectsGrace
#[test]
fn due_slot_respects_grace() {
    let schedule = schedule();
    let anchor = Utc.with_ymd_and_hms(2026, 10, 21, 9, 30, 0).unwrap();
    assert_eq!(
        schedule
            .due_slot(anchor + chrono::Duration::minutes(1))
            .expect("recent slot")
            .at,
        anchor
    );
    assert!(
        schedule
            .due_slot(
                anchor
                    + chrono::Duration::from_std(SLOT_GRACE).unwrap()
                    + chrono::Duration::minutes(1)
            )
            .is_none()
    );
    assert!(
        schedule
            .due_slot(anchor - chrono::Duration::minutes(1))
            .is_none()
    );
}

// go: internal/schedule/pingschedule_test.go::TestSlotsUseTheScheduleTimezone
#[test]
fn slots_use_schedule_timezone() {
    let schedule = normalize_ping_schedule(
        Some(&PingScheduleInput {
            enabled: Some(true),
            anchor: Some("09:30".into()),
            timezone: Some("Asia/Ho_Chi_Minh".into()),
            window_hours: Some(json!(5)),
            slots_per_day: Some(json!(3)),
        }),
        "UTC",
    )
    .expect("valid timezone");
    let now = Utc.with_ymd_and_hms(2026, 10, 21, 0, 0, 0).unwrap();
    assert_eq!(
        schedule.next_slot(now).expect("next slot").at,
        Utc.with_ymd_and_hms(2026, 10, 21, 2, 30, 0).unwrap()
    );
}

// go: internal/schedule/pingschedule_test.go::TestNilScheduleIsSafe
#[test]
fn nil_schedule_equivalent_is_no_schedule() {
    assert!(normalize_ping_schedule(None, "UTC").is_none());
    let disabled = PingScheduleInput {
        enabled: Some(false),
        ..PingScheduleInput::default()
    };
    assert!(normalize_ping_schedule(Some(&disabled), "UTC").is_none());
}
