use serde_json::{Map, Value};

use super::body::{code_to_int, credits_exhausted_for_status};
use super::{
    Classification, Kind, Scope, contains_any, looks_like_auth_error, looks_like_content_filter,
    looks_like_context_window, looks_like_credit_error_code_string,
};

/// Resolves a usable HTTP status when the frame has no numeric code but a
/// Google-style status string.
fn status_from_code_and_status(code: u16, status: &str) -> u16 {
    if code != 0 {
        return code;
    }
    match status.trim().to_uppercase().as_str() {
        "RESOURCE_EXHAUSTED" => 429,
        "UNAVAILABLE" => 503,
        "DEADLINE_EXCEEDED" => 504,
        "PERMISSION_DENIED" | "UNAUTHENTICATED" => 403,
        "NOT_FOUND" => 404,
        "INVALID_ARGUMENT" | "FAILED_PRECONDITION" => 400,
        "INTERNAL" => 500,
        _ => 0,
    }
}

/// The provider's own error type is the most precise signal. The `u16` is the
/// status to fall back to when the frame carried none.
fn classify_type(lower_type: &str) -> Option<(Kind, Scope, u16)> {
    Some(match lower_type {
        "overloaded_error" => (Kind::Upstream, Scope::Provider, 529),
        "rate_limit_error"
        | "rate_limit_exceeded"
        | "throttling_error"
        | "tokens"
        | "requests"
        | "insufficient_quota" => (Kind::RateLimit, Scope::Account, 429),
        "authentication_error" | "permission_error" | "invalid_api_key" => {
            (Kind::Auth, Scope::Account, 0)
        }
        "billing_error" => (Kind::QuotaExhausted, Scope::Account, 0),
        "not_found_error" | "model_not_found" => (Kind::ModelUnavailable, Scope::Model, 0),
        "api_error" | "internal_server_error" | "server_error" | "service_unavailable_error" => {
            (Kind::Upstream, Scope::Provider, 500)
        }
        "timeout_error" => (Kind::Timeout, Scope::Provider, 0),
        _ => return None,
    })
}

/// Classifies provider prose. `credit_code_admitted` means the structured credit
/// code (or a non-400 credit phrase) admitted a spent-balance reading, which then
/// carries the verdict alone. A 400 whose only credit evidence is prose is
/// skipped so the numeric status decides.
fn classify_message(lower: &str, credit_code_admitted: bool) -> Option<(Kind, Scope)> {
    if looks_like_context_window(lower) {
        Some((Kind::ContextWindow, Scope::Model))
    } else if looks_like_content_filter(lower) {
        Some((Kind::ContentFilter, Scope::Request))
    } else if looks_like_auth_error(lower) {
        // A misfiring 429/502 can still reject the key in prose.
        Some((Kind::Auth, Scope::Account))
    } else if credit_code_admitted {
        Some((Kind::QuotaExhausted, Scope::Account))
    } else if contains_any(
        lower,
        &[
            "rate limit",
            "rate_limit",
            "tokens per min",
            "too many requests",
            "resource exhausted",
        ],
    ) {
        Some((Kind::RateLimit, Scope::Account))
    } else if contains_any(
        lower,
        &[
            "quota exceeded",
            "insufficient quota",
            "exceeded your current quota",
        ],
    ) {
        // Quota wording not admitted at this status is request text; the status decides.
        None
    } else if contains_any(
        lower,
        &[
            "at capacity",
            "overloaded",
            "server_is_overloaded",
            "model_at_capacity",
        ],
    ) {
        Some((Kind::Upstream, Scope::Provider))
    } else if contains_any(lower, &["unsupported parameter", "unsupported value"]) {
        // "'top_p' is not supported with this model" is about the request; the model is healthy.
        Some((Kind::BadRequest, Scope::Request))
    } else if lower.contains("model")
        && contains_any(
            lower,
            &[
                "not supported",
                "not available",
                "not found",
                "does not exist",
            ],
        )
    {
        Some((Kind::ModelUnavailable, Scope::Model))
    } else if lower.contains("degraded") {
        // NVIDIA NIM: a degraded cluster is one model's backend, never an account lock.
        Some((Kind::ModelUnavailable, Scope::Model))
    } else {
        None
    }
}

fn classify_status(code: u16) -> (Kind, Scope) {
    match code {
        429 => (Kind::RateLimit, Scope::Account),
        401 | 403 => (Kind::Auth, Scope::Account),
        402 => (Kind::QuotaExhausted, Scope::Account),
        404 => (Kind::ModelUnavailable, Scope::Model),
        408 | 504 => (Kind::Timeout, Scope::Provider),
        400..=499 => (Kind::BadRequest, Scope::Request),
        _ => (Kind::Upstream, Scope::Provider),
    }
}

/// Maps a provider error type/code/status/message tuple to a [`Classification`].
/// `code` is the numeric status, `0` when absent. Precedence is type, then
/// message, then numeric status, so the least wording-dependent carrier wins.
pub fn classify_detail(err_type: &str, code: u16, status: &str, message: &str) -> Classification {
    let mut c = Classification {
        kind: Kind::Upstream,
        scope: Scope::Provider,
        status_code: status_from_code_and_status(code, status),
        message: if message.is_empty() {
            err_type
        } else {
            message
        }
        .to_owned(),
    };

    if let Some((kind, scope, type_status)) = classify_type(&err_type.to_lowercase()) {
        (c.kind, c.scope) = (kind, scope);
        if c.status_code == 0 {
            c.status_code = type_status;
        }
        return c;
    }
    // On a 400 only a structured credit code is admitted: prose may be the caller's echo.
    let admitted = looks_like_credit_error_code_string(message)
        || credits_exhausted_for_status(c.status_code, message, None);
    if let Some((kind, scope)) = classify_message(&message.to_lowercase(), admitted) {
        (c.kind, c.scope) = (kind, scope);
        return c;
    }
    (c.kind, c.scope) = classify_status(c.status_code);
    c
}

fn opt_str<'a>(obj: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    match obj.get(key) {
        None | Some(Value::Null) => Some(""),
        Some(Value::String(s)) => Some(s),
        Some(_) => None,
    }
}

/// Decodes an SSE data payload as an in-band error frame, the streaming twin of
/// [`classify_detail`]. Providers that report overload inside an HTTP 200 would
/// otherwise record as a clean, truncated success. Null `error`, event types
/// other than `"error"`, `[DONE]` and content lines are not errors.
pub fn stream_error_frame(payload: &[u8]) -> Option<Classification> {
    let trimmed = payload.trim_ascii();
    if trimmed.len() < 8 || trimmed[0] != b'{' || !contains(trimmed, b"\"error\"") {
        return None;
    }
    let Value::Object(env) = serde_json::from_slice(trimmed).ok()? else {
        return None;
    };
    let ty = opt_str(&env, "type")?;
    if !ty.is_empty() && ty != "error" {
        return None;
    }
    let (err_type, message, code, status) = match env.get("error")? {
        Value::Object(d) => (
            opt_str(d, "type")?,
            opt_str(d, "message")?,
            code_to_int(d.get("code")),
            opt_str(d, "status")?,
        ),
        Value::String(msg) if !msg.is_empty() => ("", msg.as_str(), 0, ""),
        _ => return None,
    };
    if message.is_empty() && err_type.is_empty() {
        return None;
    }
    Some(classify_detail(err_type, code, status, message))
}

/// Classifies an HTTP status and provider response body using envelope details when available.
pub fn classify_body(status: u16, body: &[u8]) -> Classification {
    let fallback = String::from_utf8_lossy(body);
    let Some(Value::Object(root)) = serde_json::from_slice::<Value>(body).ok() else {
        return classify_detail("", status, "", fallback.trim());
    };
    let Some(error) = root.get("error") else {
        return classify_detail("", status, "", fallback.trim());
    };
    match error {
        Value::Object(detail) => {
            let err_type = opt_str(detail, "type").unwrap_or("");
            let message = opt_str(detail, "message").unwrap_or("");
            let code = match code_to_int(detail.get("code")) {
                0 => status,
                code => code,
            };
            let status_text = opt_str(detail, "status").unwrap_or("");
            if err_type.is_empty()
                && status == 400
                && super::body::looks_like_credit_error_code(body)
            {
                classify_detail("billing_error", code, status_text, message)
            } else {
                classify_detail(err_type, code, status_text, message)
            }
        }
        Value::String(message) => classify_detail("", status, "", message),
        _ => classify_detail("", status, "", fallback.trim()),
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}
