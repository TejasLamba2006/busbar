//! OpenAI-style JSON error envelope (Go `handlerutil.WriteJSONError*`).

use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::json;

/// Status-derived `(type, code)`; unknown statuses answer `invalid_request_error` with the
/// numeric status as code.
fn classify(status: StatusCode) -> (&'static str, String) {
    let (kind, code) = match status.as_u16() {
        400 => ("invalid_request_error", "bad_request"),
        401 => ("authentication_error", "invalid_api_key"),
        402 => ("billing_error", "payment_required"),
        403 => ("permission_error", "insufficient_quota"),
        404 => ("invalid_request_error", "model_not_found"),
        405 => ("invalid_request_error", "method_not_allowed"),
        406 => ("invalid_request_error", "model_not_supported"),
        413 => ("invalid_request_error", "payload_too_large"),
        429 => ("rate_limit_error", "rate_limit_exceeded"),
        500 => ("server_error", "internal_server_error"),
        502 => ("server_error", "bad_gateway"),
        503 => ("server_error", "service_unavailable"),
        504 => ("server_error", "gateway_timeout"),
        other => return ("invalid_request_error", other.to_string()),
    };
    (kind, code.to_owned())
}

fn envelope(status: StatusCode, kind: &str, code: &str, message: &str) -> Response {
    (
        status,
        Json(json!({"error": {"message": message, "type": kind, "code": code}})),
    )
        .into_response()
}

/// `{"error":{"message","type","code"}}` with type and code derived from the status.
pub fn json_error(status: StatusCode, message: &str) -> Response {
    let (kind, code) = classify(status);
    envelope(status, kind, &code, message)
}


/// Explicit type and code (e.g. an exhausted budget is a 429 that is not a rate limit).
pub fn json_error_type(status: StatusCode, kind: &str, code: &str, message: &str) -> Response {
    if kind.is_empty() || code.is_empty() {
        return json_error(status, message);
    }
    envelope(status, kind, code, message)
}
