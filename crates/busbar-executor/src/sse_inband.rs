//! Provider-injected error events inside an HTTP 200 event stream (Go `sse_inband.go`).

use busbar_core::Error;
use serde_json::{Map, Value};

use crate::lenient_json::{field, parse};

/// Reported when an injected error event carries no usable status of its own.
const DEFAULT_INBAND_ERROR_STATUS: u16 = 502;

/// Gateway wording for a turn killed by a provider-injected error event; the provider's own
/// message is appended after a colon.
pub const INBAND_STREAM_ERROR_MESSAGE: &str = "upstream event stream carried an error";

/// Structured billing codes that make a stream's first frame credential-scoped (issue #1774).
const PRE_OUTPUT_QUOTA_CODES: [&str; 3] = [
    "insufficient_quota",
    "credit_balance_exhausted",
    "insufficient_points",
];

/// Inspect one raw SSE line for a provider-injected error event: a `data:` payload (or bare
/// JSON line) whose top-level `error` is present and non-null, a Responses `response.error`,
/// or a `type: "error"` event. Returns the status and the gateway-worded message.
pub fn detect_inband_error(line: &[u8]) -> Option<(u16, String)> {
    parse_inband_error(inband_payload(line)?)
}

/// Converts an injected error payload into the upstream failure the fallback layer acts on.
/// The status follows the envelope's own `status`, never a numeric `code`.
pub fn inband_error_failure(line: &[u8]) -> Option<Error> {
    let payload = inband_payload(line)?;
    let (_, message) = parse_inband_error(payload)?;
    let envelope = parse(payload)?;
    let status = envelope_status(field(envelope.as_object()?, "error"));
    Some(upstream_failure(status, &message))
}

/// The error an unusable 200 body is reported as (Go `UpstreamFailure`).
pub fn upstream_failure(code: u16, message: &str) -> Error {
    let body = serde_json::json!({
        "error": {"message": message, "type": "upstream_error", "code": code}
    });
    Error::Upstream {
        status: code,
        body: body.to_string(),
    }
}

/// The structured billing-quota code carried by an injected error frame, read from
/// `error.code` then `error.type`. A numeric code is an application status, never a budget verdict.
pub fn inband_billing_quota_code(line: &[u8]) -> Option<&'static str> {
    let envelope = parse(inband_payload(line)?)?;
    let raw = error_member(envelope.as_object()?)?;
    let object = raw.as_object()?;
    ["code", "type"]
        .into_iter()
        .filter_map(|key| field(object, key).and_then(Value::as_str))
        .find_map(|candidate| {
            PRE_OUTPUT_QUOTA_CODES
                .into_iter()
                .find(|code| code.eq_ignore_ascii_case(candidate))
        })
}

/// A standalone `event: error` label line. Swallowing it with its data line keeps the client
/// from seeing a dangling event.
pub fn is_event_error_line(line: &[u8]) -> bool {
    line.trim_ascii()
        .strip_prefix(b"event:")
        .is_some_and(|rest| rest.trim_ascii() == b"error")
}

/// JSON document of one SSE line, or `None` when the line cannot carry an error event. The
/// `"error"` substring is a cheap prefilter; the parse stays authoritative.
fn inband_payload(line: &[u8]) -> Option<&[u8]> {
    let trimmed = line.trim_ascii();
    if trimmed.is_empty() || trimmed[0] == b':' || trimmed.starts_with(b"event:") {
        return None;
    }
    let payload = trimmed
        .strip_prefix(b"data:")
        .map_or(trimmed, |rest| rest.trim_ascii());
    if payload == b"[DONE]" || payload.first() != Some(&b'{') {
        return None;
    }
    payload
        .windows(7)
        .any(|window| window == b"\"error\"")
        .then_some(payload)
}

/// The `error` member, or the Responses-API `response.error` when the top level has none.
fn error_member(envelope: &Map<String, Value>) -> Option<&Value> {
    field(envelope, "error")
        .filter(|value| !value.is_null())
        .or_else(|| {
            let response = field(envelope, "response")?.as_object()?;
            field(response, "error").filter(|value| !value.is_null())
        })
}

fn parse_inband_error(payload: &[u8]) -> Option<(u16, String)> {
    let envelope = parse(payload)?;
    let envelope = envelope.as_object()?;
    let Some(raw) = error_member(envelope) else {
        // OpenAI error-event shape: no error object, `type` carries the verdict.
        if field(envelope, "type").and_then(Value::as_str) != Some("error") {
            return None;
        }
        return Some(error_object_verdict(envelope, false));
    };
    match raw {
        Value::String(text) if text.trim().is_empty() => None,
        Value::String(text) => Some((DEFAULT_INBAND_ERROR_STATUS, inband_message(text))),
        Value::Object(object) => Some(error_object_verdict(object, true)),
        _ => Some((DEFAULT_INBAND_ERROR_STATUS, inband_message(""))),
    }
}

/// Status and message from an error object. A non-string `message`/`type` makes Go's typed
/// decode fail, which reads as the generic failure.
fn error_object_verdict(object: &Map<String, Value>, use_type: bool) -> (u16, String) {
    let text = |name| match field(object, name) {
        None | Some(Value::Null) => Some(String::new()),
        Some(Value::String(text)) => Some(text.clone()),
        Some(_) => None,
    };
    let (Some(mut message), Some(kind)) = (text("message"), text("type")) else {
        return (DEFAULT_INBAND_ERROR_STATUS, inband_message(""));
    };
    if message.is_empty() && use_type {
        message = kind;
    }
    (
        inband_status_code([field(object, "code"), field(object, "status")]),
        inband_message(&message),
    )
}

fn inband_message(provider_message: &str) -> String {
    let trimmed = provider_message.trim();
    if trimmed.is_empty() {
        INBAND_STREAM_ERROR_MESSAGE.to_owned()
    } else {
        format!("{INBAND_STREAM_ERROR_MESSAGE}: {trimmed}")
    }
}

/// First usable HTTP status among the candidates; non-numeric and out-of-range values never pass.
fn inband_status_code<'a>(candidates: impl IntoIterator<Item = Option<&'a Value>>) -> u16 {
    candidates
        .into_iter()
        .flatten()
        .find_map(http_status_from_json)
        .unwrap_or(DEFAULT_INBAND_ERROR_STATUS)
}

/// A JSON number or numeric string in 400..=599.
fn http_status_from_json(value: &Value) -> Option<u16> {
    let status = match value {
        Value::Number(number) => number.as_f64()? as i64,
        Value::String(text) => text.trim().parse().ok()?,
        _ => return None,
    };
    (400..600).contains(&status).then_some(status as u16)
}

/// Status of a `{"error":{...}}` envelope inside a 200 body: only `status` is read, 502 otherwise.
pub(crate) fn envelope_status(error: Option<&Value>) -> u16 {
    error
        .and_then(Value::as_object)
        .and_then(|object| field(object, "status"))
        .and_then(http_status_from_json)
        .unwrap_or(DEFAULT_INBAND_ERROR_STATUS)
}
