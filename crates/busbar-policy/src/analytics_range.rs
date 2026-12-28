//! Resolves the time window an analytics read covers: one cutoff instant shared by every card
//! on a page. Unrecognised input falls back to 24h rather than erroring (the SPA can be newer
//! than the gateway).

use chrono::{DateTime, Datelike, Duration, NaiveTime, TimeZone, Timelike, Utc};

/// Bound on every window (ten years) so a typo cannot request an unfinishable scan.
pub const MAX_WINDOW_HOURS: i64 = 10 * 365 * 24;

/// A resolved window. The default value is unbounded: it reads the whole ledger.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Window {
    cutoff: Option<DateTime<Utc>>,
    hours: i64,
}

impl Window {
    /// Inclusive lower bound, truncated to the second the ledger stores; `None` when unbounded.
    pub fn cutoff(&self) -> Option<DateTime<Utc>> {
        self.cutoff
    }

    /// Width in hours rounded up (so sub-hour windows still yield one trend bucket); 0 when unbounded.
    pub fn hours(&self) -> i64 {
        self.hours
    }

    pub fn is_unbounded(&self) -> bool {
        self.cutoff.is_none()
    }

    /// Name the window as the dashboard picker does. An unrecognised period is reported
    /// verbatim, which is how a caller notices the server answered a different window.
    pub fn label<'a>(&self, requested: &'a str) -> &'a str {
        if self.is_unbounded() {
            "all"
        } else {
            requested
        }
    }
}

/// Map a period parameter onto a window: `today`, `month` (month-to-date), `24h`, `7d`, `30d`,
/// `60d`, `all`, and `<n>d` / `<n>h`. `now` is a parameter so one response shares one instant;
/// `today`/`month` anchor at midnight in `now`'s own zone.
pub fn resolve<Tz: TimeZone>(raw: &str, now: DateTime<Tz>) -> Window {
    let raw = raw.trim().to_lowercase();
    let now_utc = now.with_timezone(&Utc);
    match raw.as_str() {
        "" | "24h" => since(now_utc, Duration::hours(24)),
        "today" => bounded(now_utc, local_midnight(&now, now.date_naive().day())),
        // Month-to-date at local midnight on the 1st; truncating to the day alone would reach
        // into the previous month on the 1st at 00:30.
        "month" => bounded(now_utc, local_midnight(&now, 1)),
        "7d" => since(now_utc, Duration::days(7)),
        "30d" => since(now_utc, Duration::days(30)),
        "60d" => since(now_utc, Duration::days(60)),
        "all" => Window::default(),
        _ => {
            if let Some(n) = count(&raw, 'd') {
                since(now_utc, Duration::days(n))
            } else if let Some(n) = count(&raw, 'h') {
                since(now_utc, Duration::hours(n))
            } else {
                since(now_utc, Duration::hours(24))
            }
        }
    }
}

fn since(now: DateTime<Utc>, width: Duration) -> Window {
    bounded(now, now - width)
}

/// Midnight of `day` of `now`'s month in `now`'s zone. A midnight skipped by a DST gap resolves
/// to the first instant after it.
fn local_midnight<Tz: TimeZone>(now: &DateTime<Tz>, day: u32) -> DateTime<Utc> {
    let tz = now.timezone();
    let date = now
        .date_naive()
        .with_day(day)
        .unwrap_or_else(|| now.date_naive());
    let naive = date.and_time(NaiveTime::MIN);
    tz.from_local_datetime(&naive)
        .earliest()
        .or_else(|| {
            tz.from_local_datetime(&(naive + Duration::hours(1)))
                .earliest()
        })
        .map_or_else(|| now.with_timezone(&Utc), |dt| dt.with_timezone(&Utc))
}

/// Normalise a cutoff and measure the width against `now`. Truncating to the second is not
/// cosmetic: the ledger stores RFC3339 seconds, so a sub-second cutoff compares lexicographically
/// against a row written in the same second and excludes it.
fn bounded(now: DateTime<Utc>, cutoff: DateTime<Utc>) -> Window {
    let cutoff = cutoff.with_nanosecond(0).unwrap_or(cutoff);
    let hours = ((now - cutoff).num_hours() + 1).min(MAX_WINDOW_HOURS);
    Window {
        cutoff: Some(cutoff),
        hours,
    }
}

/// Parse `<n><unit>` with a positive count (Atoi semantics: no decimal part; an overflowing
/// count is not a window); clamps to the ceiling.
fn count(raw: &str, unit: char) -> Option<i64> {
    let n: i64 = raw.strip_suffix(unit)?.parse().ok()?;
    (n > 0).then_some(n.min(MAX_WINDOW_HOURS))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 10, 10, 15, 30, 0)
            .single()
            .expect("valid")
    }

    #[test]
    fn resolves_periods() {
        let now = now();
        let h = Duration::hours;
        let d = Duration::days;
        for (raw, width, hours) in [
            ("", h(24), 25),
            ("24h", h(24), 25),
            ("7d", d(7), 7 * 24 + 1),
            ("30d", d(30), 30 * 24 + 1),
            ("60d", d(60), 60 * 24 + 1),
            ("12h", h(12), 13),
            ("14d", d(14), 14 * 24 + 1),
            ("last-tuesday", h(24), 25),
            ("0d", h(24), 25),
            ("-3d", h(24), 25),
            ("1.5d", h(24), 25),
            ("  7D ", d(7), 7 * 24 + 1),
        ] {
            let got = resolve(raw, now);
            assert!(!got.is_unbounded(), "{raw}");
            assert_eq!(got.cutoff(), Some(now - width), "cutoff for {raw:?}");
            assert_eq!(got.hours(), hours, "hours for {raw:?}");
        }
    }

    #[test]
    fn all_is_unbounded() {
        let got = resolve("all", now());
        assert!(got.is_unbounded());
        assert_eq!(
            (got.cutoff(), got.hours(), got.label("all")),
            (None, 0, "all")
        );
    }

    #[test]
    fn today_is_anchored_not_sliding() {
        let today = resolve("today", now());
        assert_eq!(
            today.cutoff(),
            Some(
                Utc.with_ymd_and_hms(2026, 10, 10, 0, 0, 0)
                    .single()
                    .expect("valid")
            )
        );
        assert_ne!(today.cutoff(), resolve("24h", now()).cutoff());
    }

    #[test]
    fn truncates_to_stored_precision() {
        let now = now().with_nanosecond(987_654_321).expect("valid");
        assert_eq!(
            resolve("24h", now).cutoff().map(|c| c.nanosecond()),
            Some(0)
        );
    }

    #[test]
    fn clamps_absurd_windows() {
        let got = resolve("99999h", now());
        assert!(!got.is_unbounded());
        assert_eq!(got.hours(), MAX_WINDOW_HOURS);
        // a count that overflows even i64 is not a window: default applies
        assert_eq!(resolve("99999999999999999999999d", now()).hours(), 25);
    }

    #[test]
    fn month_is_month_to_date() {
        let now = Utc
            .with_ymd_and_hms(2026, 3, 10, 12, 0, 0)
            .single()
            .expect("valid");
        let got = resolve("month", now);
        assert_eq!(
            got.cutoff(),
            Some(
                Utc.with_ymd_and_hms(2026, 3, 1, 0, 0, 0)
                    .single()
                    .expect("valid")
            )
        );
        assert_eq!(got.hours(), 9 * 24 + 12 + 1);
        assert_eq!(got.label("month"), "month");
    }

    #[test]
    fn month_on_the_first_reaches_back_minutes_not_a_day() {
        let now = Utc
            .with_ymd_and_hms(2026, 4, 1, 0, 30, 0)
            .single()
            .expect("valid");
        let got = resolve("month", now);
        assert_eq!(
            got.cutoff(),
            Some(
                Utc.with_ymd_and_hms(2026, 4, 1, 0, 0, 0)
                    .single()
                    .expect("valid")
            )
        );
    }

    #[test]
    fn midnight_follows_the_callers_zone_but_cutoff_is_utc() {
        let tz = chrono::FixedOffset::east_opt(5 * 3600 + 1800).expect("valid");
        let now = tz
            .with_ymd_and_hms(2026, 10, 10, 1, 0, 0)
            .single()
            .expect("valid");
        let got = resolve("today", now);
        // local midnight at +05:30 is 18:30Z on the previous UTC day
        assert_eq!(
            got.cutoff(),
            Some(
                Utc.with_ymd_and_hms(2026, 10, 9, 18, 30, 0)
                    .single()
                    .expect("valid")
            )
        );
    }
}
