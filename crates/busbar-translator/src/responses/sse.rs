//! SSE frame rendering for Responses events.
use serde_json::{Value, json};

/// Renders one Responses event object as an `event:`/`data:` SSE frame named by its `type`.
pub fn format_responses_sse(event: &Value) -> String {
    let name = event
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let payload = serde_json::to_string(event).unwrap_or_else(|_| "{}".into());
    format!("event: {name}\ndata: {payload}\n\n")
}

/// Renders a terminal `response.failed` frame for a failure that happens before any chunk or
/// completion (for example `context_length_exceeded`).
pub fn format_responses_failed_sse(error: &Value) -> String {
    format_responses_sse(&json!({
        "type": "response.failed",
        "response": {
            "id": format!("resp_{}", chrono::Utc::now().timestamp_millis()),
            "status": "failed",
            "error": error,
        },
    }))
}
