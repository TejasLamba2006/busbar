//! Team budgets: an anchored rolling window (`1d`/`7d`/`30d`) whose reset moves
//! forward by whole windows, unlike the calendar windows of key budgets.

use super::{Spend, Status, Window};
use chrono::{DateTime, Duration, SecondsFormat, Utc};

/// The team budget durations.
pub const TEAM_DURATIONS: [&str; 3] = ["1d", "7d", "30d"];

/// A duration's length in milliseconds.
pub fn team_duration_millis(d: &str) -> Option<i64> {
    match d {
        "1d" => Some(24 * 3600 * 1000),
        "7d" => Some(7 * 24 * 3600 * 1000),
        "30d" => Some(30 * 24 * 3600 * 1000),
        _ => None,
    }
}

fn stamp(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// The window a team's budget is measured over, anchored on its `reset_at`.
///
/// A reset in the future is the end of the current window (it does not move).
/// One in the past advances by whole windows until it lies ahead of `now`, so
/// "now" always sits inside `[reset - duration, reset)`. `None` for an unknown
/// duration or an unparseable reset.
pub fn resolve_team_window(duration: &str, reset_at: &str, now: DateTime<Utc>) -> Option<Window> {
    let dur_ms = team_duration_millis(duration)?;
    let reset = DateTime::parse_from_rfc3339(reset_at)
        .ok()?
        .with_timezone(&Utc);
    let diff = now.timestamp_millis() - reset.timestamp_millis();
    let mut shift = diff / dur_ms + 1;
    // Go truncates toward zero; a negative non-multiple lands one window high.
    if diff % dur_ms != 0 && diff < 0 {
        shift -= 1;
    }
    let end = if shift <= 0 {
        reset
    } else {
        reset + Duration::milliseconds(shift * dur_ms)
    };
    Some(Window {
        since: stamp(end - Duration::milliseconds(dur_ms)),
        until: stamp(end),
        reset_at: Some(end),
    })
}

/// A team's spend ceiling in micros; zero is unarmed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TeamLimits {
    pub limit_micros: i64,
}

impl TeamLimits {
    pub fn armed(&self) -> bool {
        self.limit_micros > 0
    }
}

/// Dollars to micros, rounded half away from zero. Non-positive and NaN are
/// zero; an absurd amount saturates instead of wrapping.
pub fn usd_to_micros(usd: f64) -> i64 {
    if usd.is_nan() || usd <= 0.0 {
        return 0;
    }
    let m = usd * 1_000_000.0;
    if m >= i64::MAX as f64 {
        return i64::MAX;
    }
    m.round() as i64
}

/// Ledger read for one team over `[since, until)`.
pub trait TeamReader {
    fn spend_for_team_since(
        &self,
        team_id: &str,
        since: &str,
        until: &str,
    ) -> Result<Spend, String>;
}

/// A team's position against its ceiling.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TeamAssessment {
    pub spend: Spend,
    pub remaining_micros: i64,
    pub status: Status,
    pub exceeded: bool,
    pub window_start: String,
    pub reset_at: String,
}

/// Measure a team against its ceiling. An unarmed team costs no ledger read; a
/// failed read is an error, not a fresh window.
pub fn assess_team(
    reader: &dyn TeamReader,
    team_id: &str,
    limits: TeamLimits,
    w: &Window,
) -> Result<TeamAssessment, String> {
    let mut out = TeamAssessment {
        window_start: w.since.clone(),
        reset_at: w
            .reset_at
            .map(|t| t.to_rfc3339_opts(SecondsFormat::Secs, true))
            .unwrap_or_default(),
        ..TeamAssessment::default()
    };
    if !limits.armed() {
        out.status = Status::Ok;
        return Ok(out);
    }
    let spend = reader
        .spend_for_team_since(team_id, &w.since, &w.until)
        .map_err(|e| format!("assess team {team_id}: {e}"))?;
    out.spend = spend;
    out.remaining_micros = (limits.limit_micros - spend.micros).max(0);
    if spend.micros >= limits.limit_micros {
        out.status = Status::Exhausted;
        out.exceeded = true;
    } else {
        out.status = Status::Ok;
    }
    Ok(out)
}
