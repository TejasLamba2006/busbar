//! Conversation trimming shared by the capacity adapter and the per-key context ceiling
//! (Go `capacity_adapter_history.go`, `tool_pairing.go`).

use std::collections::HashSet;

use serde_json::{Map, Value};

const CHARS_PER_TOKEN: f64 = 4.0;
/// Messages after the system ones kept verbatim before the middle starts being dropped.
const HEAD_KEEP: usize = 6;
/// Share of the window the history may use; the rest is room for the response.
const HISTORY_BUDGET_FRACTION: f64 = 0.8;
const DEFAULT_WINDOW: usize = 200_000;

/// The conversation array of a request and the key holding it (Go `historyArray`).
fn history_key(body: &Value) -> Option<&'static str> {
    ["messages", "input", "contents"]
        .into_iter()
        .find(|key| body.get(*key).is_some_and(Value::is_array))
}

fn role_of(item: &Value) -> &str {
    item.get("role").and_then(Value::as_str).unwrap_or_default()
}

fn block_len(content: Option<&Value>) -> usize {
    match content {
        Some(Value::String(text)) => text.len(),
        Some(Value::Array(blocks)) => blocks
            .iter()
            .map(|block| match block.get("text").and_then(Value::as_str) {
                Some(text) if !text.is_empty() => text.len(),
                _ => 50,
            })
            .sum(),
        _ => 0,
    }
}

fn item_len(item: &Value) -> usize {
    block_len(item.get("content").or_else(|| item.get("parts")))
}

/// Trims the conversation to fit `context_window` by dropping the MIDDLE: every system turn, the
/// first few older turns and the trailing user run are kept. Returns whether anything was dropped.
pub fn strip_history_for_context(body: &mut Value, context_window: usize) -> bool {
    let Some(key) = history_key(body) else {
        return false;
    };
    let items = body[key].as_array().cloned().unwrap_or_default();
    let (system, rest): (Vec<Value>, Vec<Value>) = items
        .into_iter()
        .partition(|item| matches!(role_of(item), "system" | "developer"));
    if rest.is_empty() {
        return false;
    }
    let tail_start = rest
        .iter()
        .rposition(|item| matches!(role_of(item), "assistant" | "model"))
        .map_or(0, |at| at + 1);
    let (older, tail) = rest.split_at(tail_start);
    if older.is_empty() {
        return false;
    }
    let window = if context_window == 0 {
        DEFAULT_WINDOW
    } else {
        context_window
    };
    let budget = (window as f64 * HISTORY_BUDGET_FRACTION * CHARS_PER_TOKEN) as usize;
    let mut head = &older[..HEAD_KEEP.min(older.len())];
    let mut total: usize = system.iter().chain(head).chain(tail).map(item_len).sum();
    while total > budget && !head.is_empty() {
        total -= item_len(&head[head.len() - 1]);
        head = &head[..head.len() - 1];
    }
    if head.len() == older.len() {
        return false;
    }
    let trimmed: Vec<Value> = system.iter().chain(head).chain(tail).cloned().collect();
    body[key] = Value::Array(trimmed);
    // Dropping a middle turn can take the assistant turn that made a tool call with it, leaving
    // the result orphaned: upstream answers that with a 400.
    repair_tool_pairing(body);
    true
}

fn tool_call_ids(message: &Value, known: &mut HashSet<String>) {
    for block in message
        .get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if block.get("type").and_then(Value::as_str) == Some("tool_use")
            && let Some(id) = block
                .get("id")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
        {
            known.insert(id.to_owned());
        }
    }
    for call in message
        .get("tool_calls")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if let Some(id) = call
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
        {
            known.insert(id.to_owned());
        }
    }
}

/// Removes tool results whose call is no longer earlier in the conversation, for both the
/// OpenAI (`role: "tool"`) and Anthropic (`tool_result` block) spellings. Returns whether
/// anything was removed.
pub fn repair_tool_pairing(body: &mut Value) -> bool {
    let Some(key) = history_key(body) else {
        return false;
    };
    let messages = body[key].as_array().cloned().unwrap_or_default();
    let mut known = HashSet::new();
    let mut changed = false;
    let mut out = Vec::with_capacity(messages.len());
    for message in messages {
        let Some(object) = message.as_object() else {
            out.push(message);
            continue;
        };
        if object.get("role").and_then(Value::as_str) == Some("tool")
            && let Some(id) = object
                .get("tool_call_id")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
            && !known.contains(id)
        {
            changed = true;
            continue;
        }
        if let Some(blocks) = object.get("content").and_then(Value::as_array) {
            let kept: Vec<Value> = blocks
                .iter()
                .filter(|block| {
                    block.get("type").and_then(Value::as_str) != Some("tool_result")
                        || block
                            .get("tool_use_id")
                            .and_then(Value::as_str)
                            .is_none_or(|id| id.is_empty() || known.contains(id))
                })
                .cloned()
                .collect();
            if kept.len() != blocks.len() {
                changed = true;
                if kept.is_empty() {
                    continue;
                }
                let mut cloned: Map<String, Value> = object.clone();
                cloned.insert("content".into(), Value::Array(kept));
                let cloned = Value::Object(cloned);
                tool_call_ids(&cloned, &mut known);
                out.push(cloned);
                continue;
            }
        }
        tool_call_ids(&message, &mut known);
        out.push(message);
    }
    if changed {
        body[key] = Value::Array(out);
    }
    changed
}
