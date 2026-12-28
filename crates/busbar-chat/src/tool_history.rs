//! Tool-turn hygiene on the inbound body: ids a strict upstream demands (Go `tool_repair.go`).

use serde_json::Value;

/// Whether the walk below has anything to do: an assistant tool call with an empty id, or a
/// `role: "tool"` message with no `tool_call_id` (Go `toolCallIDsNeedRepair`). A shape the
/// repair's own typed read cannot decode also answers yes, so the walk decides.
pub fn tool_call_ids_need_repair(body: &Value) -> bool {
    let messages = match body.get("messages") {
        None | Some(Value::Null) => return false,
        Some(Value::Array(messages)) => messages,
        Some(_) => return true,
    };
    fn string_or_absent(value: Option<&Value>) -> Option<&str> {
        match value {
            None | Some(Value::Null) => Some(""),
            Some(Value::String(text)) => Some(text),
            Some(_) => None,
        }
    }
    for message in messages {
        let Some(message) = message.as_object() else {
            return true;
        };
        let Some(role) = string_or_absent(message.get("role")) else {
            return true;
        };
        let Some(tool_call_id) = string_or_absent(message.get("tool_call_id")) else {
            return true;
        };
        let calls = match message.get("tool_calls") {
            None | Some(Value::Null) => &[][..],
            Some(Value::Array(calls)) => calls.as_slice(),
            Some(_) => return true,
        };
        for call in calls {
            let Some(call) = call.as_object() else {
                return true;
            };
            let Some(id) = string_or_absent(call.get("id")) else {
                return true;
            };
            if role == "assistant" && id.is_empty() {
                return true;
            }
        }
        if role == "tool" && tool_call_id.is_empty() {
            return true;
        }
    }
    false
}

/// Ensures every assistant tool call carries an id and every tool message names one (strict
/// upstreams answer 400 otherwise). A body that needs nothing is left untouched.
pub fn repair_tool_call_ids(body: &mut Value) {
    if !tool_call_ids_need_repair(body) {
        return;
    }
    if let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) {
        busbar_translator::shared::ensure_tool_call_ids(messages);
    }
}

