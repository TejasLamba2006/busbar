use chrono::{DateTime, Datelike, Duration, NaiveDate, SecondsFormat, TimeZone, Utc};

pub mod reservation;
pub mod session;
pub mod teams;

pub use reservation::{held_micros, key_dim, model_dim, reserve, settle, tag_dim};

pub const PERIOD_DAILY: &str = "daily";
pub const PERIOD_WEEKLY: &str = "weekly";
pub const PERIOD_MONTHLY: &str = "monthly";
pub const PERIOD_TOTAL: &str = "total";

/// Calendar interval and reset instant for one budget period.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Window {
    pub since: String,
    pub until: String,
    pub reset_at: Option<chrono::DateTime<chrono::Utc>>,
}
/// Measured spend in USD micros and prompt-plus-completion tokens.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Spend {
    pub micros: i64,
    pub tokens: i64,
}
/// Budget limits; zero on both axes disables accounting.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Limits {
    pub limit_micros: i64,
    pub limit_tokens: i64,
    pub period: String,
    pub alert_pct: i32,
    pub hard_cutoff: bool,
}
impl Limits {
    pub fn armed(&self) -> bool {
        self.limit_micros > 0 || self.limit_tokens > 0
    }
}
/// Result of budget evaluation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Decision {
    pub refuse: bool,
    pub alerting: bool,
    pub axis: String,
    pub spend: Spend,
    pub limits: Limits,
    pub reset_at: Option<chrono::DateTime<chrono::Utc>>,
}
/// Ledger interface for per-key budget accounting.
pub trait Reader {
    fn spend_for_key_since(&self, raw_key: &str, since: &str) -> Result<Spend, String>;
}
/// Ledger interface for provider-node budget accounting.
pub trait ProviderReader {
    fn spend_for_provider_since(&self, provider: &str, since: &str) -> Result<Spend, String>;
}
/// Ledger interface for tag-dimensional budget accounting.
pub trait TagReader {
    fn spend_for_key_tag_since(
        &self,
        raw_key: &str,
        tag: &str,
        since: &str,
    ) -> Result<Spend, String>;
}
/// Ledger interface for model-dimensional budget accounting.
pub trait ModelReader {
    fn spend_for_model_since(
        &self,
        raw_key: &str,
        models: &[String],
        since: &str,
    ) -> Result<Spend, String>;
}
fn rfc3339(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// Local midnight of `date` in `tz`. A midnight that does not exist (a DST gap)
/// moves forward to the first instant that does, as Go's `time.Date` normalizes it.
fn midnight<Z: TimeZone>(tz: &Z, date: NaiveDate) -> DateTime<Utc> {
    let mut naive = date.and_hms_opt(0, 0, 0).unwrap_or_default();
    for _ in 0..3 {
        if let Some(t) = tz.from_local_datetime(&naive).earliest() {
            return t.with_timezone(&Utc);
        }
        naive += Duration::hours(1);
    }
    Utc.from_utc_datetime(&naive)
}

/// Resolve the calendar window containing `now` in `now`'s own zone (the Go
/// reference passes the local clock, so a daily window starts at local
/// midnight); unknown and empty period default monthly.
pub fn resolve_window<Z: TimeZone>(period: &str, now: DateTime<Z>) -> Window {
    let tz = now.timezone();
    let date = now.date_naive();
    let (start, next) = match period {
        PERIOD_TOTAL => return Window::default(),
        PERIOD_DAILY => (date, date.succ_opt().unwrap_or(date)),
        PERIOD_WEEKLY => {
            let start = date - Duration::days(i64::from(date.weekday().num_days_from_monday()));
            (start, start + Duration::days(7))
        }
        _ => {
            let start = NaiveDate::from_ymd_opt(date.year(), date.month(), 1).unwrap_or(date);
            let (y, m) = if start.month() == 12 {
                (start.year() + 1, 1)
            } else {
                (start.year(), start.month() + 1)
            };
            (start, NaiveDate::from_ymd_opt(y, m, 1).unwrap_or(start))
        }
    };
    let (a, b) = (midnight(&tz, start), midnight(&tz, next));
    Window {
        since: rfc3339(a),
        until: rfc3339(b),
        reset_at: Some(b),
    }
}
/// Apply thresholds, with cost refusal precedence.
pub fn decide(
    spend: Spend,
    limits: Limits,
    reset_at: Option<chrono::DateTime<chrono::Utc>>,
) -> Decision {
    let mut out = Decision {
        spend,
        limits: limits.clone(),
        reset_at,
        ..Decision::default()
    };
    for (axis, amount, limit) in [
        ("cost", spend.micros, limits.limit_micros),
        ("tokens", spend.tokens, limits.limit_tokens),
    ] {
        if limit > 0 && amount >= limit {
            if limits.hard_cutoff {
                out.refuse = true;
                out.axis = axis.into();
                return out;
            }
            out.alerting = true
        }
    }
    if !out.alerting && limits.alert_pct > 0 {
        out.alerting = [
            (spend.micros, limits.limit_micros),
            (spend.tokens, limits.limit_tokens),
        ]
        .into_iter()
        .any(|(n, l)| l > 0 && i128::from(n) * 100 >= i128::from(l) * i128::from(limits.alert_pct))
    }
    out
}
/// Read and evaluate key spend, counting in-flight reservations; database
/// errors fail open. A missing reader measures zero spend.
pub fn check<R: Reader, Z: TimeZone>(
    reader: Option<&R>,
    key: &str,
    limits: Limits,
    now: DateTime<Z>,
) -> Decision {
    if !limits.armed() || key.is_empty() {
        return Decision::default();
    }
    let w = resolve_window(&limits.period, now);
    match spend_for(reader, key, &w) {
        Ok(mut s) => {
            s.micros += held_micros(&key_dim(key));
            decide(s, limits, w.reset_at)
        }
        Err(_) => Decision::default(),
    }
}
/// Read and evaluate provider budget.
pub fn check_provider<R: ProviderReader, Z: TimeZone>(
    reader: Option<&R>,
    provider: &str,
    limits: Limits,
    now: DateTime<Z>,
) -> Decision {
    if !limits.armed() || provider.is_empty() {
        return Decision::default();
    }
    let w = resolve_window(&limits.period, now);
    match spend_for_provider(reader, provider, &w) {
        Ok(s) => decide(s, limits, w.reset_at),
        Err(_) => Decision::default(),
    }
}
/// Read and evaluate tag budget, counting in-flight reservations.
pub fn check_tag<R: TagReader, Z: TimeZone>(
    reader: Option<&R>,
    key: &str,
    tag: &str,
    limits: Limits,
    now: DateTime<Z>,
) -> Decision {
    if !limits.armed() || key.is_empty() || tag.is_empty() {
        return Decision::default();
    }
    let w = resolve_window(&limits.period, now);
    match spend_for_tag(reader, key, tag, &w) {
        Ok(mut s) => {
            s.micros += held_micros(&tag_dim(key, tag));
            decide(s, limits, w.reset_at)
        }
        Err(_) => Decision::default(),
    }
}
/// Read and evaluate model budget, counting in-flight reservations.
pub fn check_model<R: ModelReader, Z: TimeZone>(
    reader: Option<&R>,
    key: &str,
    models: &[String],
    limits: Limits,
    now: DateTime<Z>,
) -> Decision {
    if !limits.armed() || key.is_empty() || models.is_empty() {
        return Decision::default();
    }
    let w = resolve_window(&limits.period, now);
    match spend_for_model(reader, key, models, &w) {
        Ok(mut s) => {
            s.micros += held_micros(&model_dim(key, models));
            decide(s, limits, w.reset_at)
        }
        Err(_) => Decision::default(),
    }
}
/// Read spend; a missing reader or an empty dimension measures zero spend.
pub fn spend_for<R: Reader>(reader: Option<&R>, key: &str, w: &Window) -> Result<Spend, String> {
    if key.is_empty() {
        return Ok(Spend::default());
    }
    reader.map_or(Ok(Spend::default()), |r| {
        r.spend_for_key_since(key, &w.since)
    })
}
/// Read provider spend; empty provider maps to zero.
pub fn spend_for_provider<R: ProviderReader>(
    reader: Option<&R>,
    provider: &str,
    w: &Window,
) -> Result<Spend, String> {
    if provider.is_empty() {
        return Ok(Spend::default());
    }
    reader.map_or(Ok(Spend::default()), |r| {
        r.spend_for_provider_since(provider, &w.since)
    })
}
/// Read tag spend; empty key or tag maps to zero.
pub fn spend_for_tag<R: TagReader>(
    reader: Option<&R>,
    key: &str,
    tag: &str,
    w: &Window,
) -> Result<Spend, String> {
    if key.is_empty() || tag.is_empty() {
        return Ok(Spend::default());
    }
    reader.map_or(Ok(Spend::default()), |r| {
        r.spend_for_key_tag_since(key, tag, &w.since)
    })
}
/// Read aggregated model spend; empty key/list maps to zero.
pub fn spend_for_model<R: ModelReader>(
    reader: Option<&R>,
    key: &str,
    models: &[String],
    w: &Window,
) -> Result<Spend, String> {
    if key.is_empty() || models.is_empty() {
        return Ok(Spend::default());
    }
    reader.map_or(Ok(Spend::default()), |r| {
        r.spend_for_model_since(key, models, &w.since)
    })
}
/// Budget state shown to operators.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Status {
    #[default]
    Ok,
    Approaching,
    Exhausted,
}
/// Operator assessment for current period.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Assessment {
    pub limits: Limits,
    pub spend: Spend,
    pub remaining_micros: i64,
    pub remaining_tokens: i64,
    pub status: Status,
    pub reset_at: String,
}
/// Assess key budget with explicit storage errors. An unarmed budget measures
/// nothing and costs no ledger read.
pub fn assess<R: Reader, Z: TimeZone>(
    reader: Option<&R>,
    key: &str,
    limits: Limits,
    now: DateTime<Z>,
) -> Result<Assessment, String> {
    if !limits.armed() {
        return Ok(Assessment {
            limits,
            ..Assessment::default()
        });
    }
    let w = resolve_window(&limits.period, now);
    let spend = spend_for(reader, key, &w)?;
    Ok(assess_with(spend, limits, &w))
}
/// Assess provider budget with explicit storage errors.
pub fn assess_provider<R: ProviderReader, Z: TimeZone>(
    reader: Option<&R>,
    provider: &str,
    limits: Limits,
    now: DateTime<Z>,
) -> Result<Assessment, String> {
    if !limits.armed() {
        return Ok(Assessment {
            limits,
            ..Assessment::default()
        });
    }
    let w = resolve_window(&limits.period, now);
    let spend = spend_for_provider(reader, provider, &w)?;
    Ok(assess_with(spend, limits, &w))
}
fn assess_with(spend: Spend, limits: Limits, w: &Window) -> Assessment {
    let d = decide(spend, limits.clone(), w.reset_at);
    Assessment {
        remaining_micros: if limits.limit_micros > 0 {
            (limits.limit_micros - spend.micros).max(0)
        } else {
            0
        },
        remaining_tokens: if limits.limit_tokens > 0 {
            (limits.limit_tokens - spend.tokens).max(0)
        } else {
            0
        },
        status: if d.refuse {
            Status::Exhausted
        } else if d.alerting {
            Status::Approaching
        } else {
            Status::Ok
        },
        reset_at: w.reset_at.map_or_else(String::new, rfc3339),
        limits,
        spend,
    }
}
/// Format USD micros as two-decimal dollars.
pub fn format_micros(micros: i64) -> String {
    format!("{:.2}", micros as f64 / 1_000_000.0)
}
