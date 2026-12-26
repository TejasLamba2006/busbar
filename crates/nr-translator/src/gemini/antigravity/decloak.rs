use std::collections::BTreeMap;

use serde_json::Value;

/// Restores a cloaked tool name on Claude `content_block_start` event.
pub fn decloak_claude_stream_event(event: &Value, names: &BTreeMap<String, String>) -> Value {
    let Some(name) = event.pointer("/content_block/name").and_then(Value::as_str) else {
        return event.clone();
    };
    if event.get("type").and_then(Value::as_str) != Some("content_block_start")
        || event.pointer("/content_block/type").and_then(Value::as_str) != Some("tool_use")
    {
        return event.clone();
    }
    let Some(original) = names.get(name) else {
        return event.clone();
    };
    let mut output = event.clone();
    output["content_block"]["name"] = Value::String(original.clone());
    output
}
