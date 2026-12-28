use chrono::{Datelike, TimeZone, Timelike};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};

pub mod autoping;
pub mod config;
pub mod scheduler;
pub mod timezone;
mod windowszones;

pub use autoping::*;
pub use config::{Config, PROVIDERS, merge_config, parse_config, settings_key};
pub use scheduler::{BoxFuture, ConfigSource, Pinger, ReactiveDeps, Scheduler};
pub use timezone::{iana_zone_for_windows_zone, load_location, local_timezone};

/// Match five-field cron expression, including Vixie Sunday 0/7 and DOM/DOW OR semantics.
pub fn matches_cron(expr: &str, at: chrono::DateTime<chrono::Utc>) -> bool {
    let fields: Vec<_> = expr.split_whitespace().collect();
    if fields.len() != 5 {
        return false;
    }
    let ranges = [(0, 59), (0, 23), (1, 31), (1, 12), (0, 7)];
    let Some(v) = fields
        .iter()
        .zip(ranges)
        .map(|(f, (a, b))| parse_field(f, a, b))
        .collect::<Option<Vec<_>>>()
    else {
        return false;
    };
    let dow = at.weekday().num_days_from_sunday() as i32;
    if !v[0].contains(&(at.minute() as i32))
        || !v[1].contains(&(at.hour() as i32))
        || !v[3].contains(&(at.month() as i32))
    {
        return false;
    }
    let dom = v[2].contains(&(at.day() as i32));
    let weekday = v[4].contains(&dow);
    let dom_limited = v[2].len() < 31;
    let dow_limited = v[4].len() < 7;
    match (dom_limited, dow_limited) {
        (true, true) => dom || weekday,
        (true, false) => dom,
        (false, true) => weekday,
        (false, false) => true,
    }
}
fn parse_field(field: &str, min: i32, max: i32) -> Option<Vec<i32>> {
    let mut vals = Vec::new();
    for part in field.split(',') {
        let (base, step) = part
            .split_once('/')
            .map_or((part, 1), |(b, s)| (b, s.parse::<i32>().unwrap_or(0)));
        if step <= 0 {
            return None;
        }
        let (start, end) = if base == "*" {
            (min, max)
        } else if let Some((a, b)) = base.split_once('-') {
            (a.parse().ok()?, b.parse().ok()?)
        } else {
            let n = base.parse().ok()?;
            (n, if part.contains('/') { max } else { n })
        };
        if start < min || end > max || start > end {
            return None;
        }
        let mut n = start;
        while n <= end {
            let value = if max == 7 && n == 7 { 0 } else { n };
            if !vals.contains(&value) {
                vals.push(value)
            }
            n += step
        }
    }
    (!vals.is_empty()).then_some(vals)
}

pub const DEFAULT_ANCHOR: &str = "09:30";
pub const DEFAULT_WINDOW_HOURS: f64 = 5.0;
pub const DEFAULT_SLOTS_PER_DAY: usize = 3;
pub const SLOT_GRACE: std::time::Duration = std::time::Duration::from_secs(30 * 60);

/// Per-connection state for reactive quota-reset pings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReactiveState {
    pub last_ping_at: String,
    pub last_reset_at: String,
    pub failed_at: String,
}

/// Normalize reset timestamps to minute precision; malformed input remains unchanged.
pub fn normalize_reactive_reset_key(reset_at: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(reset_at).map_or_else(
        |_| reset_at.to_owned(),
        |time| {
            time.with_timezone(&chrono::Utc)
                .format("%Y-%m-%dT%H:%M:00Z")
                .to_string()
        },
    )
}

/// How far the reported reset deadline must slide before Codex treats it as a new window.
pub const REACTIVE_CODEX_DRIFT: std::time::Duration = std::time::Duration::from_secs(30);
/// The floor between two Codex pings. Claude has no such floor upstream.
pub const REACTIVE_CODEX_MIN_INTERVAL: std::time::Duration = std::time::Duration::from_secs(600);
/// How early Claude fires before the reset deadline.
pub const REACTIVE_CLAUDE_LEAD: std::time::Duration = std::time::Duration::from_secs(5);
/// How close to the cached deadline a Claude tick must be before it refetches usage.
pub const REACTIVE_REFRESH_AHEAD: std::time::Duration = std::time::Duration::from_secs(300);
/// How long a connection is left alone after a ping, usage or OAuth refresh failure.
pub const REACTIVE_FAILURE_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(900);

fn utc(v: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    chrono::DateTime::parse_from_rfc3339(v)
        .ok()
        .map(|t| t.with_timezone(&chrono::Utc))
}

fn dur(d: std::time::Duration) -> chrono::Duration {
    chrono::Duration::from_std(d).unwrap_or_default()
}

/// Whether an observed window is spent; `remaining` is the percentage left.
pub fn reactive_exhausted(remaining: f64) -> bool {
    remaining <= 0.0
}

/// Whether a Claude tick is close enough to the cached deadline to be worth a
/// usage refetch, so a tick far from reset reuses the cached window.
pub fn reactive_refresh_ahead(cached_reset: &str, now: chrono::DateTime<chrono::Utc>) -> bool {
    if cached_reset.is_empty() {
        return true;
    }
    let cached = utc(cached_reset).unwrap_or(chrono::DateTime::UNIX_EPOCH);
    now > cached - dur(REACTIVE_REFRESH_AHEAD)
}

/// The earliest instant a connection may be tried again after a failure at
/// `failed_at`. `requested` is the provider's own delay (a 429 Retry-After); the
/// house floor always applies and the later of the two wins.
pub fn reactive_cooldown_end(
    failed_at: chrono::DateTime<chrono::Utc>,
    requested: std::time::Duration,
) -> chrono::DateTime<chrono::Utc> {
    let mut end = failed_at + dur(REACTIVE_FAILURE_COOLDOWN);
    if !requested.is_zero() && failed_at + dur(requested) > end {
        end = failed_at + dur(requested);
    }
    end
}

/// Whether one connection is due a reactive ping against the reset deadline it
/// just observed, and which deadline it decided on. The whole reactive contract:
/// the scheduler's fake seam and the production adapter both call it so the
/// decision cannot drift between them.
///
/// `reset_at` is the deadline the provider reported this tick, `cached_reset` the
/// one the previous tick stored (empty when none). The first observation only
/// seeds the cache for Codex.
pub fn should_reactive_ping(
    provider: &str,
    state: &ReactiveState,
    cached_reset: &str,
    reset_at: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> (bool, String) {
    const NO: (bool, String) = (false, String::new());
    let Some(reset) = utc(reset_at) else {
        return NO;
    };
    // A connection that failed recently is left alone until its cooldown ends.
    if utc(&state.failed_at).is_some_and(|failed| now < failed) {
        return NO;
    }
    let cached = utc(cached_reset);
    let last_pinged_key = normalize_reactive_reset_key(&state.last_reset_at);
    let reset_key = normalize_reactive_reset_key(reset_at);
    let ping = |at: &str, min_interval: bool| -> (bool, String) {
        if min_interval
            && utc(&state.last_ping_at)
                .is_some_and(|last| now - last < dur(REACTIVE_CODEX_MIN_INTERVAL))
        {
            return NO;
        }
        (true, at.to_owned())
    };

    if provider == "codex" {
        // First observation: cache only, never ping.
        let Some(cached) = cached else { return NO };
        // A deadline already pinged in the same normalized minute is never pinged
        // twice, whatever the cache holds.
        if last_pinged_key == reset_key {
            return NO;
        }
        // Codex pings only when the deadline slides, measured against the
        // previously observed deadline: an idle window's deadline moves forward
        // every read, and that slide is the new window.
        if reset - cached < dur(REACTIVE_CODEX_DRIFT) {
            return NO;
        }
        return ping(reset_at, true);
    }

    // Claude: catch up a cached deadline that came due and was never pinged, even
    // when this tick already reports the next window.
    if let Some(cached_at) = cached
        && last_pinged_key != normalize_reactive_reset_key(cached_reset)
        && now >= cached_at - dur(REACTIVE_CLAUDE_LEAD)
    {
        return ping(cached_reset, false);
    }
    if last_pinged_key == reset_key || now < reset - dur(REACTIVE_CLAUDE_LEAD) {
        return NO;
    }
    ping(reset_at, false)
}
const MIN_WINDOW_HOURS: f64 = 0.5;
const MAX_WINDOW_HOURS: f64 = 24.0;
/// Fully defaulted anchored ping schedule.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PingSchedule {
    pub enabled: bool,
    pub anchor: String,
    pub timezone: String,
    pub window_hours: f64,
    pub slots_per_day: usize,
}
/// Untrusted ping schedule fields. Numeric settings accept JSON numbers or numeric strings.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PingScheduleInput {
    pub enabled: Option<bool>,
    pub anchor: Option<String>,
    pub timezone: Option<String>,
    pub window_hours: Option<serde_json::Value>,
    pub slots_per_day: Option<serde_json::Value>,
}
/// One scheduled local-time slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Slot {
    pub key: String,
    pub index: usize,
    pub at: chrono::DateTime<chrono::Utc>,
}
/// Parse wall-clock anchor (`H:MM` or `HH:MM`).
pub fn parse_anchor(raw: &str) -> Option<(u32, u32)> {
    let raw = raw.trim();
    let (h, m) = raw.split_once(':')?;
    if h.is_empty()
        || h.len() > 2
        || m.len() != 2
        || !h.bytes().all(|b| b.is_ascii_digit())
        || !m.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let (h, m) = (h.parse::<u32>().ok()?, m.parse::<u32>().ok()?);
    (h < 24 && m < 60).then_some((h, m))
}
/// Maximum number of full windows that fit in a day.
pub fn max_slots_per_day(window: f64) -> usize {
    if !window.is_finite() || window <= 0.0 {
        1
    } else {
        ((24.0 / window) as usize).max(1)
    }
}
/// The zone name when it is usable, the process zone otherwise. `Local` is
/// refused: a schedule payload is stored in the settings blob and read back by
/// another runtime, where that name means nothing.
pub fn timezone_or(name: &str) -> String {
    let s = name.trim();
    if !s.eq_ignore_ascii_case("local") && timezone::load_location(name).is_some() {
        return name.to_owned();
    }
    local_timezone()
}
/// Normalize enabled schedule, clamping bounds and formatting anchor canonically.
pub fn normalize_ping_schedule(
    input: Option<&PingScheduleInput>,
    default_timezone: &str,
) -> Option<PingSchedule> {
    let i = input?;
    if i.enabled != Some(true) {
        return None;
    }
    let (h, m) = i
        .anchor
        .as_deref()
        .and_then(parse_anchor)
        .unwrap_or((9, 30));
    let timezone = match i.timezone.as_deref() {
        Some(t)
            if timezone::load_location(t).is_some() && !t.trim().eq_ignore_ascii_case("local") =>
        {
            t.to_owned()
        }
        _ if timezone::load_location(default_timezone).is_some()
            && !default_timezone.trim().eq_ignore_ascii_case("local") =>
        {
            default_timezone.to_owned()
        }
        _ => local_timezone(),
    };
    let n = |v: Option<&serde_json::Value>, default: f64, min: f64, max: f64| -> f64 {
        let Some(v) = v else { return default };
        let f = v
            .as_f64()
            .or_else(|| v.as_str()?.trim().parse().ok())
            .unwrap_or(default);
        if !f.is_finite() {
            default
        } else {
            f.clamp(min, max)
        }
    };
    let window = n(
        i.window_hours.as_ref(),
        DEFAULT_WINDOW_HOURS,
        MIN_WINDOW_HOURS,
        MAX_WINDOW_HOURS,
    );
    let slots = n(
        i.slots_per_day.as_ref(),
        DEFAULT_SLOTS_PER_DAY as f64,
        1.0,
        max_slots_per_day(window) as f64,
    )
    .round() as usize;
    Some(PingSchedule {
        enabled: true,
        anchor: format!("{h:02}:{m:02}"),
        timezone,
        window_hours: window,
        slots_per_day: slots,
    })
}
impl PingSchedule {
    fn timezone(&self) -> Tz {
        self.timezone.parse().unwrap_or(chrono_tz::UTC)
    }
    fn slots_day(&self, day: chrono::DateTime<chrono::Utc>) -> Vec<Slot> {
        let tz = self.timezone();
        let local = day.with_timezone(&tz);
        let (h, m) = parse_anchor(&self.anchor).unwrap_or((9, 30));
        let Some(date) = chrono::NaiveDate::from_ymd_opt(local.year(), local.month(), local.day())
        else {
            return Vec::new();
        };
        let Some(naive) = date.and_hms_opt(h, m, 0) else {
            return Vec::new();
        };
        let Some(first) = tz.from_local_datetime(&naive).single() else {
            return Vec::new();
        };
        let count = self
            .slots_per_day
            .max(1)
            .min(max_slots_per_day(self.window_hours));
        (0..count)
            .map(|index| Slot {
                key: format!("{}#{index}", local.format("%Y-%m-%d")),
                index,
                at: (first
                    + chrono::Duration::milliseconds(
                        (index as f64 * self.window_hours * 3_600_000.0) as i64,
                    ))
                .with_timezone(&chrono::Utc),
            })
            .collect()
    }
    /// Return yesterday/today/tomorrow slots sorted by instant.
    pub fn slots(&self, now: chrono::DateTime<chrono::Utc>) -> Vec<Slot> {
        let mut v = Vec::with_capacity(3 * max_slots_per_day(self.window_hours));
        for off in [-1, 0, 1] {
            v.extend(self.slots_day(now + chrono::Duration::days(off)))
        }
        v.sort_by_key(|s| s.at);
        v
    }
    /// Latest due slot inside the restart grace period.
    pub fn due_slot(&self, now: chrono::DateTime<chrono::Utc>) -> Option<Slot> {
        self.slots(now)
            .into_iter()
            .filter(|s| {
                s.at <= now
                    && now - s.at <= chrono::Duration::from_std(SLOT_GRACE).unwrap_or_default()
            })
            .max_by_key(|s| s.at)
    }
    /// Next future slot.
    pub fn next_slot(&self, now: chrono::DateTime<chrono::Utc>) -> Option<Slot> {
        self.slots(now).into_iter().find(|s| s.at > now)
    }
    /// Preview local slot labels.
    pub fn slot_labels(&self) -> Vec<String> {
        let (h, m) = parse_anchor(&self.anchor).unwrap_or((9, 30));
        let start = h * 60 + m;
        (0..self
            .slots_per_day
            .max(1)
            .min(max_slots_per_day(self.window_hours)))
            .map(|i| {
                let v = (start as f64 + i as f64 * self.window_hours * 60.0).round() as u32 % 1440;
                format!("{:02}:{:02}", v / 60, v % 60)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    #[test]
    fn cron_fields_steps_lists_and_sunday() {
        let at = chrono::Utc
            .with_ymd_and_hms(2026, 3, 15, 9, 45, 0)
            .single()
            .unwrap();
        assert!(matches_cron("*/15 * * * 0,7", at));
        assert!(!matches_cron("*/10 * * * *", at));
        assert!(!matches_cron("60 * * * *", at));
        let cases = [
            ("* * * * *", "2026-03-15T09:07:00Z", true),
            ("7 * * * *", "2026-03-15T09:07:00Z", true),
            ("7 * * * *", "2026-03-15T09:08:00Z", false),
            ("0 9 * * *", "2026-03-15T09:00:00Z", true),
            ("0 9 * * *", "2026-03-15T10:00:00Z", false),
            ("0 0 1 3 *", "2026-03-01T00:00:00Z", true),
            ("0 0 1 3 *", "2026-04-01T00:00:00Z", false),
            ("0 9-17 * * *", "2026-03-15T12:00:00Z", true),
            ("0 9-17 * * *", "2026-03-15T18:00:00Z", false),
            ("0 0 1,15 * *", "2026-03-15T00:00:00Z", true),
            ("0 0 1,15 * *", "2026-03-14T00:00:00Z", false),
            ("*/15 * * * *", "2026-03-15T09:45:00Z", true),
            ("*/15 * * * *", "2026-03-15T09:50:00Z", false),
            ("0 9-17/2 * * *", "2026-03-15T15:00:00Z", true),
            ("0 9-17/2 * * *", "2026-03-15T16:00:00Z", false),
            ("5/10 * * * *", "2026-03-15T09:25:00Z", true),
            ("0 0 15 * *", "2026-03-15T00:00:00Z", true),
            ("0 0 * * 0", "2026-03-15T00:00:00Z", true),
            ("0 0 * * 7", "2026-03-15T00:00:00Z", true),
            ("0 0 * * 0", "2026-03-14T00:00:00Z", false),
            ("0 0 * * 7", "2026-03-14T00:00:00Z", false),
            ("0 0 * * 1", "2026-03-16T00:00:00Z", true),
            ("0 0 15 * 1", "2026-03-15T00:00:00Z", true),
            ("0 0 15 * 1", "2026-03-16T00:00:00Z", true),
            ("0 0 15 * 1", "2026-03-17T00:00:00Z", false),
            ("0 0 15 * *", "2026-03-16T00:00:00Z", false),
            ("0 0 * * 1", "2026-03-17T00:00:00Z", false),
            ("0 0 * * 1-5", "2026-03-16T00:00:00Z", true),
            ("0 0 * * 1-5", "2026-03-15T00:00:00Z", false),
            ("* * * *", "2026-03-15T09:07:00Z", false),
            ("* * * * * *", "2026-03-15T09:07:00Z", false),
            ("60 * * * *", "2026-03-15T09:07:00Z", false),
            ("* 24 * * *", "2026-03-15T09:07:00Z", false),
            ("0 0 32 * *", "2026-03-15T09:07:00Z", false),
            ("0 0 * 13 *", "2026-03-15T09:07:00Z", false),
            ("0 0 * * 8", "2026-03-15T09:07:00Z", false),
            ("0 17-9 * * *", "2026-03-15T09:07:00Z", false),
            ("*/0 * * * *", "2026-03-15T09:07:00Z", false),
            ("banana * * * *", "2026-03-15T09:07:00Z", false),
            ("", "2026-03-15T09:07:00Z", false),
            ("7   *  * * *", "2026-03-15T09:07:00Z", true),
        ];
        for (expr, raw, want) in cases {
            let at = chrono::DateTime::parse_from_rfc3339(raw)
                .unwrap()
                .with_timezone(&chrono::Utc);
            assert_eq!(matches_cron(expr, at), want, "{expr:?} at {raw}");
        }
    }
    #[test]
    fn anchored_slots_and_normalization() {
        let input = PingScheduleInput {
            enabled: Some(true),
            anchor: Some("9:30".into()),
            timezone: Some("UTC".into()),
            window_hours: Some(serde_json::json!(5)),
            slots_per_day: Some(serde_json::json!(3)),
        };
        let s = normalize_ping_schedule(Some(&input), "UTC").unwrap();
        assert_eq!(s.slot_labels(), ["09:30", "14:30", "19:30"]);
        let now = chrono::Utc
            .with_ymd_and_hms(2026, 3, 15, 14, 45, 0)
            .single()
            .unwrap();
        assert_eq!(s.due_slot(now).unwrap().index, 1);
        assert_eq!(s.next_slot(now).unwrap().index, 2);
    }
    #[test]
    fn finite_defaults_guard_numeric_input() {
        let input = PingScheduleInput {
            enabled: Some(true),
            window_hours: Some(serde_json::json!("NaN")),
            ..PingScheduleInput::default()
        };
        assert_eq!(
            normalize_ping_schedule(Some(&input), "UTC")
                .unwrap()
                .window_hours,
            5.0
        );
    }
}
