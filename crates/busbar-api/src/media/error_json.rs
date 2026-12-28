//! OpenAI-style JSON error envelope shared by the media handlers
//! (`handlerutil.WriteJSONError` / `WriteJSONErrorType` in the Go reference).

use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::json;

/// Status-derived `(type, code)` pair; unknown statuses answer
/// `invalid_request_error` with the numeric status as code.
fn classify(status: StatusCode) -> (&'static str, String) {
    let (kind, code) = match status.as_u16() {
        400 => ("invalid_request_error", "bad_request"),
        401 => ("authentication_error", "invalid_api_key"),
        402 => ("billing_error", "payment_required"),
        403 => ("permission_error", "insufficient_quota"),
        404 => ("invalid_request_error", "model_not_found"),
        405 => ("invalid_request_error", "method_not_allowed"),
        406 => ("invalid_request_error", "model_not_supported"),
        429 => ("rate_limit_error", "rate_limit_exceeded"),
        413 => ("invalid_request_error", "payload_too_large"),
        500 => ("server_error", "internal_server_error"),
        502 => ("server_error", "bad_gateway"),
        503 => ("server_error", "service_unavailable"),
        504 => ("server_error", "gateway_timeout"),
        other => return ("invalid_request_error", other.to_string()),
    };
    (kind, code.to_owned())
}

pub(crate) fn json_error(status: StatusCode, message: impl Into<String>) -> Response {
    let (kind, code) = classify(status);
    envelope(status, kind, &code, message.into())
}

/// Explicit error code; the type still follows the status.
fn envelope(status: StatusCode, kind: &str, code: &str, message: String) -> Response {
    (
        status,
        Json(json!({"error":{"message":message,"type":kind,"code":code}})),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_maps_to_openai_type_and_code() {
        assert_eq!(classify(StatusCode::NOT_FOUND).1, "model_not_found");
        assert_eq!(classify(StatusCode::GATEWAY_TIMEOUT).0, "server_error");
        assert_eq!(
            classify(StatusCode::CONFLICT),
            ("invalid_request_error", "409".into())
        );
    }
}
