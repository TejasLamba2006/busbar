//! Terminal error frames for a stream that fails after HTTP 200 already went out (Go
//! `sse_error.go`, `sse_error_gemini.go`): the status can no longer change, so the abort is
//! reportable only in-band.

use bytes::Bytes;
use serde_json::{Map, Value, json};

/// Client wire format of the terminal frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamErrorFormat {
    OpenAi,
    Claude,
    /// Native `/v1beta` lane: a bare Google RPC `APIError` object, not an SSE event, because
    /// that is the only shape `google.golang.org/genai` decodes as a typed error.
    Gemini,
}

pub const SSE_DONE_FRAME: &str = "data: [DONE]\n\n";

fn error_info(code: u16) -> (&'static str, &'static str) {
    match code {
        499 => ("invalid_request_error", "request_aborted"),
        502 => ("server_error", "upstream_error"),
        504 => ("server_error", "gateway_timeout"),
        500.. => ("server_error", "internal_server_error"),
        _ => ("invalid_request_error", ""),
    }
}

pub fn build_stream_error(code: u16, message: &str, format: StreamErrorFormat) -> Bytes {
    if format == StreamErrorFormat::Gemini {
        return build_gemini_stream_error(i32::from(code), message);
    }
    let (kind, error_code) = error_info(code);
    // Hand-built so the member order matches Go's struct encoding (message, type, code).
    let quote = |text: &str| serde_json::to_string(text).unwrap_or_else(|_| "\"\"".into());
    let error = format!(
        "{{\"message\":{},\"type\":{},\"code\":{}}}",
        quote(message),
        quote(kind),
        quote(error_code)
    );
    if format == StreamErrorFormat::Claude {
        return Bytes::from(format!(
            "event: error\ndata: {{\"type\":\"error\",\"error\":{error}}}\n\n"
        ));
    }
    Bytes::from(format!("data: {{\"error\":{error}}}\n\n{SSE_DONE_FRAME}"))
}

/// Single-line Google RPC error object with no `event:`/`data:` wrapping and no `[DONE]`.
/// An upstream RPC envelope is preserved once its status and message are filled in; anything
/// else (plain text, an OpenAI error object, a one-element array) is normalized into it.
pub fn build_gemini_stream_error(code: i32, message: &str) -> Bytes {
    let code = if code <= 0 { 500 } else { code };
    let mut trimmed = message.trim().to_owned();
    if trimmed.is_empty() {
        trimmed = status_text(code);
    }
    let detail = parse_rpc_error(&trimmed).unwrap_or_else(|| {
        if let Some(message) = nested_message(&trimmed) {
            trimmed = message;
        }
        json!({"code": code, "message": trimmed, "status": rpc_status(code)})
    });
    Bytes::from(serde_json::to_vec(&json!({"error": detail})).unwrap_or_default())
}

fn status_text(code: i32) -> String {
    u16::try_from(code)
        .ok()
        .and_then(|code| http::StatusCode::from_u16(code).ok())
        .and_then(|status| status.canonical_reason())
        .unwrap_or_default()
        .to_owned()
}

/// An upstream Google RPC envelope, or the first element of an array of them, with the two
/// fields the SDK switches on filled in when the provider left them out.
fn parse_rpc_error(raw: &str) -> Option<Value> {
    let mut value: Value = serde_json::from_str(raw).ok()?;
    if let Value::Array(mut list) = value {
        if list.is_empty() {
            return None;
        }
        value = list.swap_remove(0);
    }
    let mut detail = value.get("error")?.as_object()?.clone();
    let code = detail.get("code")?.as_i64().filter(|code| *code > 0)?;
    let blank = |detail: &Map<String, Value>, key: &str| {
        detail
            .get(key)
            .and_then(Value::as_str)
            .is_none_or(|text| text.trim().is_empty())
    };
    if blank(&detail, "status") {
        detail.insert(
            "status".into(),
            rpc_status(i32::try_from(code).ok()?).into(),
        );
    }
    if blank(&detail, "message") {
        detail.insert(
            "message".into(),
            status_text(i32::try_from(code).ok()?).into(),
        );
    }
    Some(Value::Object(detail))
}

/// The provider's own message out of a non-Gemini JSON body; plain text is already the message.
fn nested_message(raw: &str) -> Option<String> {
    let value: Value = serde_json::from_str(raw).ok()?;
    let text = |value: Option<&Value>| {
        value
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
    };
    text(value.pointer("/error/message")).or_else(|| text(value.get("message")))
}

/// Maps an HTTP status onto `google.rpc.Code` names; 499 is the gateway's own client-abort.
fn rpc_status(code: i32) -> &'static str {
    match code {
        401 => "UNAUTHENTICATED",
        403 => "PERMISSION_DENIED",
        404 => "NOT_FOUND",
        408 | 504 => "DEADLINE_EXCEEDED",
        409 => "ABORTED",
        429 => "RESOURCE_EXHAUSTED",
        499 => "CANCELLED",
        501 => "UNIMPLEMENTED",
        502 | 503 => "UNAVAILABLE",
        500.. => "INTERNAL",
        402..=499 => "INVALID_ARGUMENT",
        _ => "UNKNOWN",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_error_uses_error_event_without_done() {
        let frame = build_stream_error(504, "timeout", StreamErrorFormat::Claude);
        assert!(frame.starts_with(b"event: error\ndata: "));
        assert!(!frame.windows(6).any(|window| window == b"[DONE]"));
    }

    #[test]
    fn openai_error_terminates_event_stream() {
        let frame = build_stream_error(502, "lost", StreamErrorFormat::OpenAi);
        assert!(frame.windows(6).any(|window| window == b"[DONE]"));
        assert!(frame.windows(14).any(|window| window == b"upstream_error"));
    }
}
