//! The `?period=` vocabulary shared by `/api/usage/stats`, the chart, the
//! request-details table and the export (Go `handlers/usage_stats.go`,
//! `usage_chart.go`, `usage_stats_details.go`). One resolver keeps every section
//! of a dashboard page describing the same window.

use chrono::{DateTime, Datelike, Days, Duration, NaiveDate, SecondsFormat, TimeZone, Utc};

/// Bounds an unbounded period: `usageDaily` holds one row per calendar day, so
/// this covers every window a build can have written without letting a query
/// parameter ask for an unbounded scan.
pub const ALL_USAGE_DAYS: i64 = 3650;

/// Names a sub-day window for the aggregate cache. It is decided at resolution
/// time because the instant alone cannot tell "starts at midnight" from "24 hours
/// ago", and the two must be cached differently.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum WindowShape {
    /// A daily window; never cached.
    #[default]
    None,
    /// A fixed start, such as `today`: every poll shares the one instant.
    Anchored(String),
    /// A span measured back from now, such as `24h`: the start moves on every
    /// request, so the key is the width.
    Sliding(Duration),
}

impl WindowShape {
    /// The cache entry this window may share with others; `""` for none.
    pub fn key(&self) -> String {
        match self {
            WindowShape::Anchored(start) if !start.is_empty() => format!("anchored:{start}"),
            WindowShape::Sliding(width) if *width > Duration::zero() => {
                format!("sliding:{}", go_duration(*width))
            }
            _ => String::new(),
        }
    }
}

/// `time.Duration.String()` for whole-hour widths, e.g. `24h0m0s`.
fn go_duration(width: Duration) -> String {
    let seconds = width.num_seconds();
    format!("{}h{}m{}s", seconds / 3600, seconds % 3600 / 60, seconds % 60)
}

/// The window `/api/usage/stats` aggregates over.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UsagePeriod {
    /// Aggregated from `usageDaily` rows; sub-day windows scan raw history because
    /// a daily rollup cannot express "since 14:00 yesterday".
    pub daily: bool,
    /// The `usageDaily` row limit of a daily window.
    pub days: i64,
    /// The `usageHistory` cutoff of a raw-history window (`None` for a daily one).
    pub since: Option<DateTime<Utc>>,
    pub shape: WindowShape,
}

fn anchored(start: DateTime<Utc>) -> (Option<DateTime<Utc>>, WindowShape) {
    (
        Some(start),
        WindowShape::Anchored(start.to_rfc3339_opts(SecondsFormat::Secs, true)),
    )
}

/// Local midnight of `date` in `now`'s zone, falling back to the zone's latest
/// valid instant when the wall time does not exist (a DST gap).
fn midnight<Tz: TimeZone>(now: &DateTime<Tz>, date: NaiveDate) -> DateTime<Utc> {
    let wall = date.and_hms_opt(0, 0, 0).unwrap_or_default();
    now.timezone()
        .from_local_datetime(&wall)
        .earliest()
        .or_else(|| now.timezone().from_local_datetime(&wall).latest())
        .map_or_else(|| wall.and_utc(), |at| at.with_timezone(&Utc))
}

/// Parses the `<n><unit>` shorthand, accepting only a positive count with no sign
/// or decimal part.
pub fn usage_period_count(raw: &str, unit: &str) -> Option<i64> {
    let digits = raw.strip_suffix(unit)?;
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse::<i64>().ok().filter(|count| *count > 0)
}

/// Maps `?period` onto a window. Unrecognised input falls back to 7 days rather
/// than erroring, so the dashboard keeps working against an older gateway.
pub fn resolve_usage_period<Tz: TimeZone>(raw: &str, now: DateTime<Tz>) -> UsagePeriod {
    let raw = if raw.is_empty() { "today" } else { raw };
    let sliding = |span: Duration| {
        let since = now.with_timezone(&Utc) - span;
        UsagePeriod {
            daily: false,
            days: 0,
            since: Some(since),
            shape: WindowShape::Sliding(span),
        }
    };
    let daily = |days: i64| UsagePeriod {
        daily: true,
        days,
        since: None,
        shape: WindowShape::None,
    };
    let anchored_period = |start: DateTime<Utc>| {
        let (since, shape) = anchored(start);
        UsagePeriod {
            daily: false,
            days: 0,
            since,
            shape,
        }
    };
    match raw {
        "today" => return anchored_period(midnight(&now, now.date_naive())),
        "24h" => return sliding(Duration::hours(24)),
        // Month to date opens at local midnight on the 1st and reads raw history,
        // because the window includes today and the rollup cannot express the
        // part of a day.
        "month" => {
            let first = now.date_naive().with_day(1).unwrap_or_else(|| now.date_naive());
            return anchored_period(midnight(&now, first));
        }
        "all" => return daily(ALL_USAGE_DAYS),
        _ => {}
    }
    if let Some(days) = usage_period_count(raw, "d") {
        return daily(days);
    }
    if let Some(hours) = usage_period_count(raw, "h") {
        return sliding(Duration::hours(hours));
    }
    daily(7)
}

/// The timestamp floor of the request-details table for `?period`. Empty means
/// unbounded: an absent parameter and `all` read the whole table.
pub fn details_since<Tz: TimeZone>(raw: &str, now: DateTime<Tz>) -> String {
    if raw.is_empty() || raw == "all" {
        return String::new();
    }
    let window = resolve_usage_period(raw, now.clone());
    if let Some(since) = window.since {
        return since.to_rfc3339_opts(SecondsFormat::Secs, true);
    }
    if window.days > 0 {
        let back = now
            .clone()
            .checked_sub_days(Days::new(window.days as u64))
            .map_or_else(|| now.with_timezone(&Utc) - Duration::days(window.days), |at| at.with_timezone(&Utc));
        return back.to_rfc3339_opts(SecondsFormat::Secs, true);
    }
    String::new()
}

/// The bucket kind and count of `?period` for the usage chart. Anything
/// unrecognised falls back to `7d`.
#[cfg(test)]
mod go_tests {
    use super::*;

    // go: internal/handlers/usage_period_test.go::TestResolveUsagePeriod
    #[test]
    fn go_resolve_usage_period() {
        let now = Utc.with_ymd_and_hms(2026, 10, 2, 15, 30, 0).unwrap();
        let start = Utc.with_ymd_and_hms(2026, 10, 2, 0, 0, 0).unwrap();
        let cases = [
            ("", false, 0, Some(start)),
            ("today", false, 0, Some(start)),
            ("24h", false, 0, Some(now - Duration::hours(24))),
            ("12h", false, 0, Some(now - Duration::hours(12))),
            ("7d", true, 7, None),
            ("30d", true, 30, None),
            ("60d", true, 60, None),
            ("all", true, ALL_USAGE_DAYS, None),
            ("14d", true, 14, None),
            ("90d", true, 90, None),
            ("last-tuesday", true, 7, None),
            ("0d", true, 7, None),
            ("-7d", true, 7, None),
        ];
        for (raw, daily, days, since) in cases {
            let got = resolve_usage_period(raw, now);
            assert_eq!(got.daily, daily, "{raw}");
            if daily {
                assert_eq!(got.days, days, "{raw}");
            } else {
                assert_eq!(got.since, since, "{raw}");
            }
        }
    }

    // go: internal/handlers/usage_period_test.go::TestResolveUsagePeriod_CustomHourWindowIsNotSevenDays
    #[test]
    fn go_custom_hour_window_is_not_seven_days() {
        let now = Utc.with_ymd_and_hms(2026, 10, 2, 15, 30, 0).unwrap();
        let got = resolve_usage_period("6h", now);
        assert!(!got.daily);
        assert_eq!(got.since, Some(now - Duration::hours(6)));
    }

    // go: internal/handlers/usage_period_test.go::TestDetailsSince
    #[test]
    fn go_details_since() {
        let now = Utc.with_ymd_and_hms(2026, 10, 2, 15, 30, 0).unwrap();
        assert_eq!(details_since("", now), "");
        assert_eq!(details_since("all", now), "");
        assert_eq!(details_since("24h", now), (now - Duration::hours(24)).to_rfc3339_opts(SecondsFormat::Secs, true));
        assert_eq!(details_since("today", now), Utc.with_ymd_and_hms(2026, 10, 2, 0, 0, 0).unwrap().to_rfc3339_opts(SecondsFormat::Secs, true));
    }
}

pub fn parse_chart_period(raw: &str) -> (&'static str, i64) {
    match raw {
        "today" => return ("today", 24),
        "24h" => return ("24h", 24),
        "all" => return ("all", 0),
        // Month to date has its own kind: a day count of 0 already means "from the
        // earliest row", so reusing it would silently widen the chart to the ledger.
        "month" => return ("month", 0),
        "30d" => return ("daily", 30),
        "60d" => return ("daily", 60),
        _ => {}
    }
    if let Some(days) = usage_period_count(raw, "d") {
        return ("daily", days.min(ALL_USAGE_DAYS));
    }
    if let Some(hours) = usage_period_count(raw, "h") {
        return ("hourly", hours.min(168));
    }
    ("daily", 7)
}

#[cfg(test)]
mod pool_tests {
    use super::*;

    /// A fixed instant in the middle of a month, so a month-to-date window and a rolling 30-day
    /// window differ by a known amount.
    fn month_test_now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 3, 10, 12, 0, 0).unwrap()
    }

    // go: internal/handlers/usage_details_period_test.go::TestDetailsSince
    #[test]
    fn details_since_maps_the_period_vocabulary() {
        let now = month_test_now();
        for (name, period, want) in [
            ("absent parameter is unbounded", "", ""),
            ("all is unbounded", "all", ""),
            ("today starts at midnight", "today", "2026-03-10T00:00:00Z"),
            ("24h counts back from now", "24h", "2026-03-09T12:00:00Z"),
            ("a custom hour window", "6h", "2026-03-10T06:00:00Z"),
            ("a custom day window", "7d", "2026-03-03T12:00:00Z"),
            ("60d matches the preset", "60d", "2026-01-09T12:00:00Z"),
            ("an unknown value follows the stats fallback", "nonsense", "2026-03-03T12:00:00Z"),
        ] {
            assert_eq!(details_since(period, now), want, "{name}: details_since({period:?})");
        }
    }

    // go: internal/handlers/usage_month_period_test.go::TestResolveUsagePeriodMonth
    #[test]
    fn resolve_usage_period_month() {
        let got = resolve_usage_period("month", month_test_now());
        let want = Utc.with_ymd_and_hms(2026, 3, 1, 0, 0, 0).unwrap();
        assert_eq!(got.since, Some(want), "since, want the 1st at local midnight");
        assert!(
            !got.daily,
            "a month-to-date window must read raw history: the daily rollup cannot express the part of today inside it"
        );
        // The window is anchored, not sliding: every poll in the month must share one cache key.
        assert_eq!(
            got.shape.key(),
            format!("anchored:{}", want.to_rfc3339_opts(SecondsFormat::Secs, true)),
            "shape key, want the anchored month start"
        );
    }

    // go: internal/handlers/usage_month_period_test.go::TestMonthDiffersFromThirtyDays
    #[test]
    fn month_differs_from_thirty_days() {
        let now = month_test_now();
        let month = resolve_usage_period("month", now).since.expect("month start");
        // A daily window carries no `since`; its start is the one the details table uses.
        let thirty = DateTime::parse_from_rfc3339(&details_since("30d", now))
            .expect("30d start")
            .with_timezone(&Utc);
        assert_ne!(month, thirty, "month and 30d must resolve to different windows");
        // On the 10th the month opened 9 days ago, so the month window is narrower than a rolling
        // 30 days, the opposite of a naive "month = 30d" mapping.
        assert!(month > thirty, "month start {month} must be later than the 30d start {thirty} on the 10th");
    }

    // The 1st is the boundary a naive "truncate to the day" implementation gets wrong: at 00:30 the
    // month opened 30 minutes ago, not 24 hours ago.
    // go: internal/handlers/usage_month_period_test.go::TestMonthOnTheFirstStartsAtMidnight
    #[test]
    fn month_on_the_first_starts_at_midnight() {
        let now = Utc.with_ymd_and_hms(2026, 4, 1, 0, 30, 0).unwrap();
        let got = resolve_usage_period("month", now);
        assert_eq!(got.since, Some(Utc.with_ymd_and_hms(2026, 4, 1, 0, 0, 0).unwrap()));
    }

    // go: internal/handlers/usage_month_period_test.go::TestDetailsSinceMonth
    #[test]
    fn details_since_month() {
        assert_eq!(details_since("month", month_test_now()), "2026-03-01T00:00:00Z");
    }

    // go: internal/handlers/usage_month_period_test.go::TestParseChartPeriodMonth
    #[test]
    fn parse_chart_period_month() {
        let (kind, count) = parse_chart_period("month");
        assert_eq!(kind, "month", "kind, want its own kind: reusing the day count 0 would mean the whole ledger");
        assert_eq!(count, 0, "count, want 0 (the caller derives the day count from the month anchor)");
    }

    // The details table, the stats cards and the chart all read the one resolver; the month window
    // they share opens where the analytics sections open theirs.
    // go: internal/handlers/usage_month_period_test.go::TestResolveUsagePeriodMonthAgreesWithAnalytics
    #[test]
    fn resolve_usage_period_month_agrees_with_analytics() {
        let now = month_test_now();
        let since = resolve_usage_period("month", now).since;
        let analytics = busbar_policy::analytics_range::resolve("month", now).cutoff();
        assert_eq!(since, analytics, "one page must describe one window");
    }
}
