use std::time::Duration;

use serde_json::{Map, Value};

use super::contains_any;

/// Reads `error` as an optional object. `Err` mirrors a Go decode failure
/// (the field is present but neither null nor an object).
fn error_object(root: &Map<String, Value>) -> Result<Option<&Map<String, Value>>, ()> {
    match root.get("error") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Object(o)) => Ok(Some(o)),
        Some(_) => Err(()),
    }
}

/// Reads a string field; `Err` when present with a non-string, non-null type.
fn str_field<'a>(obj: &'a Map<String, Value>, key: &str) -> Result<&'a str, ()> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(""),
        Some(Value::String(s)) => Ok(s),
        Some(_) => Err(()),
    }
}

fn parse_object(body: &[u8]) -> Option<Map<String, Value>> {
    match serde_json::from_slice(body).ok()? {
        Value::Object(o) => Some(o),
        _ => None,
    }
}

/// HTTP status from a JSON `code`, sent either as a number or a 3-digit string.
/// Anything else (`"insufficient_quota"`, four digits, negatives) yields 0.
pub(super) fn code_to_int(v: Option<&Value>) -> u16 {
    match v {
        Some(Value::Number(n)) => match n.as_f64() {
            Some(f) if f > 0.0 && f < 1000.0 => f as u16,
            _ => 0,
        },
        Some(Value::String(s)) => {
            let s = s.trim();
            match s.as_bytes() {
                [b'1'..=b'5', b'0'..=b'9', b'0'..=b'9'] => s.parse().unwrap_or(0),
                _ => 0,
            }
        }
        _ => 0,
    }
}

/// Google-style statuses that are HTTP statuses in their own right.
fn status_to_code(status: &str) -> u16 {
    match status.trim().to_uppercase().as_str() {
        "RESOURCE_EXHAUSTED" => 429,
        "UNAVAILABLE" => 503,
        "DEADLINE_EXCEEDED" => 504,
        _ => 0,
    }
}

/// Extracts a numeric status from common JSON error envelopes
/// (`{"error":{"code":429}}`, `{"code":"429"}`, `{"error":{"status":"RESOURCE_EXHAUSTED"}}`).
/// Returns 0 when none is present, so a rate limit wrapped in a 5xx is discoverable.
pub fn body_error_code(body: &[u8]) -> u16 {
    if body.first() != Some(&b'{') {
        return 0;
    }
    let Some(root) = parse_object(body) else {
        return 0;
    };
    let Ok(err) = error_object(&root) else {
        return 0;
    };
    if let Some(err) = err {
        let Ok(status) = str_field(err, "status") else {
            return 0;
        };
        let c = code_to_int(err.get("code"));
        if c > 0 {
            return c;
        }
        let c = status_to_code(status);
        if c > 0 {
            return c;
        }
    }
    code_to_int(root.get("code"))
}

const RATE_LIMIT_WRAPPED_PHRASES: &[&str] = &[
    "resource exhausted",
    "resource_exhausted",
    "request too large",
    "service tier capacity exceeded",
    "quota exceeded",
];

/// Whether a non-429 response still carries a rate-limit signal.
pub fn looks_like_rate_limit_wrapped(body: &[u8]) -> bool {
    body_error_code(body) == 429
        || contains_any(
            &String::from_utf8_lossy(body).to_lowercase(),
            RATE_LIMIT_WRAPPED_PHRASES,
        )
}

const CREDITS_EXHAUSTED_PHRASES: &[&str] = &[
    "insufficient_quota",
    "billing_hard_limit_reached",
    "exceeded your current quota",
    "exceeded your current usage quota",
    "credit_balance_too_low",
    "credit_balance_exhausted",
    "your credit balance is too low",
    "credit balance is too low",
    "credits exhausted",
    "credit exhausted",
    "exhausted all your credits",
    "out of credits",
    "out of funds",
    "insufficient_user_quota",
    "insufficient balance",
    "insufficient_balance",
    "insufficient credit",
    "insufficient credit balance",
    "insufficient points",
    "insufficient_points",
    "no remaining credits",
    "payment required",
    "quota exceeded",
    "insufficient quota",
    "exceeded quota",
    "exceed quota",
    "monthly limit",
    "monthly quota",
    "per month limit",
    "per-month limit",
    "frequency limit",
    "free allowance",
    "billing cap",
    "balance=0",
    "individual quota reached",
    "enable overages",
    "billing required",
    "tier has been exhausted",
    "free tier of the model has been exhausted",
    "hard limit",
    "plan limit",
    "余额不足",
    "无可用资源包",
];

/// Whether a body reads as a spent credit/quota budget rather than a throttle.
pub fn looks_like_credits_exhausted(body: &str) -> bool {
    contains_any(&body.to_lowercase(), CREDITS_EXHAUSTED_PHRASES)
}

/// Whether a body's structured `error.code` / `code` is a credit code. That is
/// the one signal a 400 cannot have echoed from the caller's own input.
pub fn looks_like_credit_error_code(body: &[u8]) -> bool {
    let body = body.trim_ascii();
    if body.first() != Some(&b'{') {
        return false;
    }
    let Some(root) = parse_object(body) else {
        return false;
    };
    let Ok(err) = error_object(&root) else {
        return false;
    };
    is_credit_error_code(root.get("code"))
        || err.is_some_and(|e| is_credit_error_code(e.get("code")))
}

fn is_credit_error_code(v: Option<&Value>) -> bool {
    matches!(v, Some(Value::String(s)) if looks_like_credit_error_code_string(s))
}

/// [`looks_like_credit_error_code`] for an already-extracted code. Matches the
/// whole code, not a substring: embedded in prose it can be the caller's words.
pub fn looks_like_credit_error_code_string(code: &str) -> bool {
    matches!(
        code.trim().to_lowercase().as_str(),
        "insufficient_user_quota"
            | "insufficient_quota"
            | "insufficient_balance"
            | "billing_hard_limit_reached"
            | "credit_balance_too_low"
            | "credit_balance_exhausted"
            | "insufficient_points"
    )
}

/// Whether a credit reading is admitted for the status it arrived with. A 400
/// rejects the caller's input and often quotes it back, so prose never counts
/// there; only a structured credit code does. Other statuses trust the prose.
pub(super) fn credits_exhausted_for_status(
    status: u16,
    body: &str,
    structured: Option<&[u8]>,
) -> bool {
    if status == 400 {
        looks_like_credit_error_code(body.as_bytes())
            || structured.is_some_and(looks_like_credit_error_code)
    } else {
        looks_like_credits_exhausted(body)
    }
}

/// Cap on upstream `Retry-After` hints taken from headers: an hour, then probe again.
pub const MAX_RETRY_AFTER_HEADER: Duration = Duration::from_secs(3600);

/// Clamps an upstream-suggested wait to [`MAX_RETRY_AFTER_HEADER`].
pub fn cap_retry_after(d: Duration) -> Duration {
    d.min(MAX_RETRY_AFTER_HEADER)
}
