use chrono::{DateTime, Utc};
use serde_json::{Map, Value};

pub const STATUS_ACTIVE: &str = "active";
pub const STATUS_UNAVAILABLE: &str = "unavailable";
pub const STATUS_QUOTA_EXHAUSTED: &str = "quota_exhausted";
pub const STATUS_RATE_LIMITED: &str = "rate_limited";
pub const STATUS_ERROR: &str = "error";
pub const STATUS_EXPIRED: &str = "expired";
pub const STATUS_REAUTH_REQUIRED: &str = "reauth_required";
pub const STATUS_UNKNOWN: &str = "unknown";

/// True when any unexpired `modelLock_*` or `rateLimitedUntil` timestamp exists.
pub fn has_active_cooldown_in(data: &Map<String, Value>, now: DateTime<Utc>) -> bool {
    data.iter().any(|(key, value)| {
        (key == "rateLimitedUntil" || key.starts_with("modelLock_"))
            && value
                .as_str()
                .and_then(|text| DateTime::parse_from_rfc3339(text.trim()).ok())
                .is_some_and(|until| now < until)
    })
}

/// Reports whether connection JSON contains a live account or model cooldown.
pub fn has_active_cooldown(data_json: &str) -> bool {
    if !data_json.contains("\"modelLock_") && !data_json.contains("\"rateLimitedUntil\"") {
        return false;
    }
    let Ok(data) = serde_json::from_str::<Map<String, Value>>(data_json) else {
        return false;
    };
    has_active_cooldown_in(&data, Utc::now())
}

fn error_text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Object(object)) => ["message", "error"]
            .into_iter()
            .filter_map(|key| object.get(key).and_then(Value::as_str))
            .find(|text| !text.is_empty())
            .unwrap_or_default()
            .to_owned(),
        _ => String::new(),
    }
}

/// Resolves the status shown for one enabled connection and its last probe result.
pub fn effective_status(
    is_active: i64,
    test_status: &str,
    has_active_cooldown: bool,
    last_error: &str,
) -> String {
    if is_active != 1 {
        return "disabled".into();
    }
    let mut status = test_status.trim().to_lowercase();
    if status == STATUS_UNKNOWN {
        status.clear();
    }
    if has_active_cooldown && crate::errors::looks_like_throttle_window(last_error) {
        return STATUS_RATE_LIMITED.into();
    }
    if crate::errors::looks_like_quota_exhausted(last_error) {
        return STATUS_QUOTA_EXHAUSTED.into();
    }
    if has_active_cooldown && crate::errors::looks_like_rate_limited(last_error) {
        return STATUS_RATE_LIMITED.into();
    }
    if crate::errors::looks_like_permanent_failure(last_error) {
        return STATUS_UNAVAILABLE.into();
    }
    if status.is_empty() {
        return if has_active_cooldown {
            STATUS_UNAVAILABLE
        } else {
            STATUS_ACTIVE
        }
        .into();
    }
    if status == STATUS_UNAVAILABLE && !has_active_cooldown {
        return STATUS_ACTIVE.into();
    }
    status
}

/// True when a connection's resolved status can serve a request.
pub fn is_effectively_active(
    is_active: i64,
    test_status: &str,
    has_active_cooldown: bool,
    last_error: &str,
) -> bool {
    matches!(
        effective_status(is_active, test_status, has_active_cooldown, last_error).as_str(),
        STATUS_ACTIVE | "success"
    )
}

/// Maps effective status into the dashboard's success, error, or default badge.
pub fn status_variant(is_active: i64, effective_status: &str) -> &'static str {
    if is_active != 1 {
        return "default";
    }
    match effective_status {
        STATUS_ACTIVE | "success" => "success",
        STATUS_RATE_LIMITED => "warn",
        STATUS_ERROR | STATUS_EXPIRED | STATUS_UNAVAILABLE | STATUS_QUOTA_EXHAUSTED
        | STATUS_REAUTH_REQUIRED => "error",
        _ => "default",
    }
}

/// Resolves effective status and request eligibility from a persisted connection row.
pub fn connection_status(is_active: i64, data_json: &str) -> (String, bool) {
    let data: Map<String, Value> = serde_json::from_str(data_json).unwrap_or_default();
    let test_status = data
        .get("testStatus")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let last_error = error_text(data.get("lastError"));
    let cooldown = has_active_cooldown_in(&data, Utc::now());
    let status = effective_status(is_active, test_status, cooldown, &last_error);
    let active = is_effectively_active(is_active, test_status, cooldown, &last_error);
    (status, active)
}

