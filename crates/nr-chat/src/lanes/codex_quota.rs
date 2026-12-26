//! Codex usage-limit reset extraction from upstream 429 payloads.

use chrono::{DateTime, Duration, Utc};
use serde_json::Value;

/// Absolute future reset for usage-limit errors; burst 429s remain unclassified.
pub fn quota_reset_at(body: &[u8], now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let value: Value = serde_json::from_slice(body).ok()?;
    let error = value.get("error")?;
    if error.get("type")?.as_str()? != "usage_limit_reached" {
        return None;
    }
    if let Some(reset) = error.get("resets_at").or_else(|| value.get("resets_at"))
        && let Some(seconds) = finite_number(reset)
        && seconds > 0.0
        && let Some(timestamp) = DateTime::from_timestamp(seconds as i64, 0)
        && timestamp > now
    {
        return Some(timestamp);
    }
    let seconds = finite_number(error.get("resets_in_seconds")?)?;
    if seconds <= 0.0 {
        return None;
    }
    let millis = (seconds * 1_000.0).round();
    if !millis.is_finite() || millis > i64::MAX as f64 {
        return None;
    }
    let reset = now + Duration::milliseconds(millis as i64);
    (reset > now).then_some(reset)
}

fn finite_number(value: &Value) -> Option<f64> {
    let number = match value {
        Value::Number(number) => number.as_f64()?,
        Value::String(text) => text.trim().parse().ok()?,
        _ => return None,
    };
    number.is_finite().then_some(number)
}
