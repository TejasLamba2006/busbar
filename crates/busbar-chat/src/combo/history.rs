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

fn is_assistant(item: &Value) -> bool {
    matches!(role_of(item), "assistant" | "model")
        || is_type(item, &["function_call", "custom_tool_call", "reasoning"])
}

/// Where the current turn starts: after the last assistant item, or further back at the calls
/// (and the reasoning before them) whose results the turn carries.
fn current_turn_start(items: &[Value]) -> usize {
    let mut start = items.iter().rposition(is_assistant).map_or(0, |at| at + 1);
    loop {
        let earliest = items[start..]
            .iter()
            .flat_map(result_ids)
            .filter_map(|id| items[..start].iter().rposition(|item| call_ids(item).any(|call| call == id)))
            .min();
        let Some(call) = earliest else {
            break;
        };
        start = call;
    }
    while start > 0 && start < items.len() && is_type(&items[start - 1], &["reasoning"]) {
        start -= 1;
    }
    start
}

/// `head` up to the first call whose result it does not hold.
fn answered_head(head: &[Value]) -> &[Value] {
    let results: HashSet<&str> = head.iter().flat_map(result_ids).collect();
    let cut = head
        .iter()
        .position(|item| call_ids(item).any(|id| !results.contains(id)))
        .unwrap_or(head.len());
    &head[..cut]
}

/// Trims the conversation to fit `context_window` by dropping the MIDDLE: every system turn, the
/// first few older turns and the trailing user run are kept, each tool call with its result.
/// Returns whether anything was dropped.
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
    let tail_start = current_turn_start(&rest);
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
    let mut head = answered_head(&older[..HEAD_KEEP.min(older.len())]);
    let fixed: usize = system.iter().chain(tail).map(item_len).sum();
    while !head.is_empty() && fixed + head.iter().map(item_len).sum::<usize>() > budget {
        head = answered_head(&head[..head.len() - 1]);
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

/// The non-empty id a call or a result goes by; Gemini may leave it out, and then matches by name.
fn id_of<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|key| value.get(*key).and_then(Value::as_str).filter(|id| !id.is_empty()))
}

fn list<'a>(item: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    item.get(key).and_then(Value::as_array).into_iter().flatten()
}

fn is_type(value: &Value, kinds: &[&str]) -> bool {
    value.get("type").and_then(Value::as_str).is_some_and(|kind| kinds.contains(&kind))
}

/// The tool calls one item makes, in the OpenAI, Anthropic, Responses or Gemini spelling.
fn call_ids(item: &Value) -> impl Iterator<Item = &str> {
    let own = is_type(item, &["function_call", "custom_tool_call"])
        .then(|| id_of(item, &["call_id"]))
        .flatten();
    let calls = list(item, "tool_calls").filter_map(|call| id_of(call, &["id"]));
    let blocks = list(item, "content")
        .filter(|block| is_type(block, &["tool_use"]))
        .filter_map(|block| id_of(block, &["id"]));
    let parts = list(item, "parts")
        .filter_map(|part| part.get("functionCall"))
        .filter_map(|call| id_of(call, &["id", "name"]));
    own.into_iter().chain(calls).chain(blocks).chain(parts)
}

/// The call an item that is nothing but a tool result answers.
fn answered_id(item: &Value) -> Option<&str> {
    if role_of(item) == "tool" {
        id_of(item, &["tool_call_id"])
    } else if is_type(item, &["function_call_output", "custom_tool_call_output"]) {
        id_of(item, &["call_id"])
    } else {
        None
    }
}

/// The tool calls one item answers.
fn result_ids(item: &Value) -> impl Iterator<Item = &str> {
    let blocks = list(item, "content")
        .filter(|block| is_type(block, &["tool_result"]))
        .filter_map(|block| id_of(block, &["tool_use_id"]));
    let parts = list(item, "parts")
        .filter_map(|part| part.get("functionResponse"))
        .filter_map(|result| id_of(result, &["id", "name"]));
    answered_id(item).into_iter().chain(blocks).chain(parts)
}

fn tool_call_ids(message: &Value, known: &mut HashSet<String>) {
    known.extend(call_ids(message).map(str::to_owned));
}

/// Removes tool results whose call is no longer earlier in the conversation, for both the
/// OpenAI (`role: "tool"`), Responses (`*_output` item) and Anthropic (`tool_result` block) spellings. Returns whether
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
        if answered_id(&message).is_some_and(|id| !known.contains(id)) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Calls and results left in `items`, by id.
    fn ids(items: &Value) -> (Vec<String>, Vec<String>) {
        let (mut calls, mut results) = (Vec::new(), Vec::new());
        for item in items.as_array().unwrap() {
            calls.extend(call_ids(item).map(str::to_owned));
            results.extend(result_ids(item).map(str::to_owned));
        }
        (calls, results)
    }

    /// A turn of `kind` in which `id` is called and answered, with filler that must be dropped.
    fn turn(kind: &str, id: &str, filler: &str) -> Vec<Value> {
        match kind {
            "messages" => vec![
                json!({"role":"assistant","content":filler,"tool_calls":[{"id":id,"type":"function","function":{"name":"view","arguments":"{}"}}]}),
                json!({"role":"tool","tool_call_id":id,"content":"ok"}),
            ],
            "claude" => vec![
                json!({"role":"assistant","content":[{"type":"text","text":filler},{"type":"tool_use","id":id,"name":"view","input":{}}]}),
                json!({"role":"user","content":[{"type":"tool_result","tool_use_id":id,"content":"ok"}]}),
            ],
            "contents" => vec![
                json!({"role":"model","parts":[{"text":filler},{"functionCall":{"id":id,"name":"view","args":{}}}]}),
                json!({"role":"user","parts":[{"functionResponse":{"id":id,"name":"view","response":{}}}]}),
            ],
            _ => vec![
                json!({"role":"assistant","type":"message","content":filler}),
                json!({"type":"function_call","call_id":id,"name":"view","arguments":"{}"}),
                json!({"type":"function_call_output","call_id":id,"output":"ok"}),
            ],
        }
    }

    #[test]
    fn trimming_keeps_the_call_of_every_result_and_the_result_of_every_call() {
        let filler = "x".repeat(400);
        for kind in ["messages", "claude", "contents", "input"] {
            let key = if kind == "claude" { "messages" } else { kind };
            // Every cut position of the head, and a head that does not fit at all.
            for lead in 0..4 {
                for window in [100, 100_000] {
                    let mut items: Vec<Value> = (0..=lead).map(|n| json!({"role":"user","content":format!("{n}{filler}")})).collect();
                    for n in 0..8 {
                        items.extend(turn(kind, &format!("call_{n}"), &filler));
                    }
                    let mut body = json!({key: items});
                    assert!(strip_history_for_context(&mut body, window), "{kind} {lead} {window}");
                    let (calls, results) = ids(&body[key]);
                    assert_eq!(calls, results, "{kind} lead={lead} window={window}");
                    assert_eq!(results.last().map(String::as_str), Some("call_7"), "{kind}: the current turn keeps its call");
                }
            }
        }
    }
}
