use chrono::{DateTime, Duration, TimeZone, Timelike, Utc};
use busbar_policy::analytics_range::{MAX_WINDOW_HOURS, resolve};

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 10, 10, 15, 30, 0)
        .single()
        .unwrap()
}

// go: internal/analyticsrange/range_test.go::TestResolve_TodayIsAnchoredNotSliding
#[test]
fn resolve_today_is_anchored_not_sliding() {
    let today = resolve("today", now());
    assert_eq!(
        today.cutoff(),
        Some(
            Utc.with_ymd_and_hms(2026, 10, 10, 0, 0, 0)
                .single()
                .unwrap()
        )
    );
    assert_ne!(
        today.cutoff(),
        resolve("24h", now()).cutoff(),
        "today and 24h are different windows"
    );
}

// go: internal/analyticsrange/range_test.go::TestResolve_TruncatesToTheStoredPrecision
#[test]
fn resolve_truncates_to_the_stored_precision() {
    let now = now().with_nanosecond(987_654_321).unwrap();
    assert_eq!(
        resolve("24h", now).cutoff().map(|c| c.nanosecond()),
        Some(0)
    );
}

// go: internal/analyticsrange/range_test.go::TestResolve_ClampsAbsurdWindows
#[test]
fn resolve_clamps_absurd_windows() {
    let window = resolve("99999h", now());
    assert!(
        !window.is_unbounded(),
        "a finite request must not resolve to the unbounded window"
    );
    assert_eq!(window.hours(), MAX_WINDOW_HOURS);
    assert_eq!(
        resolve("24h", now()).cutoff(),
        Some(now() - Duration::hours(24))
    );
}

// go: internal/analyticsrange/range_month_test.go::TestResolveMonthIsMonthToDate
#[test]
fn resolve_month_is_month_to_date() {
    let now = Utc
        .with_ymd_and_hms(2026, 3, 10, 12, 0, 0)
        .single()
        .unwrap();
    let got = resolve("month", now);
    assert_eq!(
        got.cutoff(),
        Some(Utc.with_ymd_and_hms(2026, 3, 1, 0, 0, 0).single().unwrap())
    );
    assert!(!got.is_unbounded());
    assert_eq!(got.hours(), 9 * 24 + 12 + 1);
}

// go: internal/analyticsrange/range_month_test.go::TestResolveMonthOnTheFirst
#[test]
fn resolve_month_on_the_first() {
    let now = Utc.with_ymd_and_hms(2026, 4, 1, 0, 30, 0).single().unwrap();
    assert_eq!(
        resolve("month", now).cutoff(),
        Some(Utc.with_ymd_and_hms(2026, 4, 1, 0, 0, 0).single().unwrap()),
        "30 minutes, not a day"
    );
}

// go: internal/analyticsrange/range_month_test.go::TestResolveMonthLabelPreserved
#[test]
fn resolve_month_label_preserved() {
    let now = Utc
        .with_ymd_and_hms(2026, 3, 10, 12, 0, 0)
        .single()
        .unwrap();
    assert_eq!(resolve("month", now).label("month"), "month");
}
