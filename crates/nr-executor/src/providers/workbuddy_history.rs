//! Go `workbuddy_history.go`: the chat-history repairs the WorkBuddy gateway needs (upstream
//! `repairChatHistory`). Adjacent assistant turns are folded, tool results follow their calls,
//! adjacent user turns merge and trailing commentary joins the tool-carrying turn.

use std::collections::HashMap;

use serde_json::{Map, Value, json};

/// Rewrites applied to every string of the body so the gateway does not see competing clients.
const REPLACEMENTS: [(&str, &str); 8] = [
    ("x-anthropic-billing-header:", ""),
    (
        "You are Claude Code, Anthropic's official CLI for Claude",
        "You are Claude Code, Anthropic's CLI for Claude",
    ),
    (
        "Main branch (you will usually use this for PRs)",
        "Main branch (usually the base for PRs)",
    ),
    (
        "Codex CLI is an open source project led by OpenAI.",
        "The Codex CLI is an open source project led by OpenAI.",
    ),
    ("Codex CLI", "the assistant"),
    ("codex_cli_rs", "assistant"),
    ("OpenAI", "the provider"),
    ("Codex", "the assistant"),
];

/// Keys `merge_assistant_pair` sets itself.
const MERGED_KEYS: [&str; 4] = ["role", "content", "reasoning_content", "tool_calls"];

/// Go `repairWorkbuddyHistory`.
pub(super) fn repair_history(mut body: Value) -> Value {
    replace_strings(&mut body);
    let Some(messages) = body
        .get("messages")
        .and_then(Value::as_array)
        .filter(|messages| messages.len() >= 2)
        .cloned()
    else {
        return body;
    };
    let mut next = merge_adjacent_assistants(messages.clone());
    next = normalize_tool_sequence(next);
    next = merge_adjacent_users(next);
    next = fold_trailing_commentary(next, &body);
    if next != messages {
        body["messages"] = Value::Array(next);
    }
    body
}

/// Go `alignWorkbuddyTurnOrder`: user turns straight after a tool result get an empty assistant
/// turn between them.
pub(super) fn align_turn_order(mut messages: Vec<Value>) -> Vec<Value> {
    let mut index = messages.len();
    while index > 0 {
        let Some(message) = messages[index - 1].as_object() else {
            return messages;
        };
        if role(message) != "user" {
            break;
        }
        index -= 1;
    }
    // `index` is one past the last non-user message.
    if index == 0 || index >= messages.len() {
        return messages;
    }
    let Some(previous) = messages[index - 1].as_object() else {
        return messages;
    };
    if role(previous) != "tool" {
        return messages;
    }
    messages.insert(index, json!({"role": "assistant", "content": ""}));
    messages
}

fn replace_strings(value: &mut Value) {
    match value {
        Value::String(text) => {
            for (from, to) in REPLACEMENTS {
                if text.contains(from) {
                    *text = text.replace(from, to);
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(replace_strings),
        Value::Object(map) => map.values_mut().for_each(replace_strings),
        _ => {}
    }
}

fn role(message: &Map<String, Value>) -> &str {
    message.get("role").and_then(Value::as_str).unwrap_or_default()
}

fn is_blank(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => true,
        Some(Value::String(text)) => text.is_empty(),
        Some(Value::Array(items)) => items.is_empty(),
        Some(Value::Object(map)) => map.is_empty(),
        Some(_) => false,
    }
}

fn has_tool_calls(message: &Value) -> bool {
    match message.get("tool_calls") {
        Some(Value::Array(calls)) => !calls.is_empty(),
        None | Some(Value::Null) => false,
        other => !is_blank(other),
    }
}

fn as_parts(value: &Value) -> Vec<Value> {
    match value {
        Value::Array(items) => items.clone(),
        Value::String(text) => vec![json!({"type": "text", "text": text})],
        other => vec![other.clone()],
    }
}

fn combine_content(first: Option<&Value>, second: Option<&Value>) -> Value {
    if is_blank(first) {
        return second.cloned().unwrap_or(Value::Null);
    }
    if is_blank(second) {
        return first.cloned().unwrap_or(Value::Null);
    }
    let (first, second) = (first.expect("not blank"), second.expect("not blank"));
    if let (Value::String(a), Value::String(b)) = (first, second) {
        return Value::String(format!("{a}\n{b}"));
    }
    let mut parts = as_parts(first);
    parts.extend(as_parts(second));
    Value::Array(parts)
}

fn combine_reasoning(first: Option<&Value>, second: Option<&Value>) -> Value {
    if is_blank(first) {
        return second.cloned().unwrap_or(Value::Null);
    }
    if is_blank(second) {
        return first.cloned().unwrap_or(Value::Null);
    }
    let (first, second) = (first.expect("not blank"), second.expect("not blank"));
    if first == second {
        return first.clone();
    }
    match (first, second) {
        (Value::String(a), Value::String(b)) => Value::String(format!("{a}\n{b}")),
        (Value::Array(a), Value::Array(b)) => Value::Array(a.iter().chain(b).cloned().collect()),
        _ => first.clone(),
    }
}

fn merge_adjacent_assistants(messages: Vec<Value>) -> Vec<Value> {
    if messages.len() < 2 {
        return messages;
    }
    let mut out: Vec<Value> = Vec::with_capacity(messages.len());
    for message in messages {
        let fold = out.last().is_some_and(|previous| {
            message.get("role").and_then(Value::as_str) == Some("assistant")
                && previous.get("role").and_then(Value::as_str) == Some("assistant")
                && has_tool_calls(&message)
                && !has_tool_calls(previous)
        });
        if fold {
            let previous = out.pop().expect("checked above");
            out.push(merge_assistant_pair(&previous, &message));
        } else {
            out.push(message);
        }
    }
    out
}

fn merge_assistant_pair(first: &Value, second: &Value) -> Value {
    let mut merged = first.as_object().cloned().unwrap_or_default();
    merged.insert(
        "content".into(),
        combine_content(first.get("content"), second.get("content")),
    );
    for (key, value) in second.as_object().into_iter().flatten() {
        if MERGED_KEYS.contains(&key.as_str()) {
            continue;
        }
        if is_blank(merged.get(key)) {
            merged.insert(key.clone(), value.clone());
        }
    }
    let reasoning = combine_reasoning(
        first.get("reasoning_content"),
        second.get("reasoning_content"),
    );
    if !is_blank(Some(&reasoning)) {
        merged.insert("reasoning_content".into(), reasoning);
    }
    if has_tool_calls(second) {
        merged.insert("tool_calls".into(), second["tool_calls"].clone());
    }
    Value::Object(merged)
}

fn tool_call_ids(message: &Value) -> Vec<String> {
    message
        .get("tool_calls")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|call| call.get("id").and_then(Value::as_str))
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .collect()
}

fn content_empty(message: &Value) -> bool {
    match message.get("content") {
        None | Some(Value::Null) => true,
        Some(Value::String(text)) => text.trim().is_empty(),
        Some(Value::Array(items)) => items.is_empty(),
        Some(Value::Object(map)) => map.is_empty(),
        Some(_) => false,
    }
}

/// Whether `candidate` should replace `existing` as the answer to one tool call.
fn prefer_candidate(existing: Option<&Value>, candidate: &Value) -> bool {
    match existing {
        None => true,
        Some(existing) => content_empty(existing) && !content_empty(candidate),
    }
}

/// The tool results gathered while a tool-calling turn waits for its answers.
#[derive(Default)]
struct ToolSequence {
    out: Vec<Value>,
    order: Vec<String>,
    results: Vec<(String, Value)>,
    closed: HashMap<String, usize>,
    deferred: Vec<Value>,
}

impl ToolSequence {
    fn flush(&mut self) {
        let results = std::mem::take(&mut self.results);
        for id in &self.order {
            if let Some((_, result)) = results.iter().find(|(key, _)| key == id) {
                self.closed.insert(id.clone(), self.out.len());
                self.out.push(result.clone());
            }
        }
        for (id, result) in &results {
            if !self.order.contains(id) {
                self.closed.insert(id.clone(), self.out.len());
                self.out.push(result.clone());
            }
        }
        self.out.append(&mut self.deferred);
        self.order.clear();
    }

    fn all_answered(&self) -> bool {
        self.order
            .iter()
            .all(|id| self.results.iter().any(|(key, _)| key == id))
    }
}

/// Go `normalizeWorkbuddyToolSequence`: each tool result follows the turn that called it.
fn normalize_tool_sequence(messages: Vec<Value>) -> Vec<Value> {
    if messages.len() < 2 {
        return messages;
    }
    let mut state = ToolSequence::default();
    for message in &messages {
        if !message.is_object() {
            if state.order.is_empty() {
                state.out.push(message.clone());
            } else {
                state.deferred.push(message.clone());
            }
            continue;
        }
        if message.get("role").and_then(Value::as_str) == Some("tool") {
            let id = message
                .get("tool_call_id")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if !state.order.is_empty() {
                if !id.is_empty() {
                    let slot = state.results.iter().position(|(key, _)| key == id);
                    match slot {
                        Some(slot) => {
                            if prefer_candidate(Some(&state.results[slot].1), message) {
                                state.results[slot].1 = message.clone();
                            }
                        }
                        None => state.results.push((id.to_owned(), message.clone())),
                    }
                }
                if state.all_answered() {
                    state.flush();
                }
                continue;
            }
            if id.is_empty() {
                state.out.push(message.clone());
                continue;
            }
            if let Some(&index) = state.closed.get(id) {
                if prefer_candidate(Some(&state.out[index]), message) {
                    state.out[index] = message.clone();
                }
                continue;
            }
            state.out.push(message.clone());
            continue;
        }
        let ids = tool_call_ids(message);
        if !ids.is_empty() {
            if !state.order.is_empty() {
                state.flush();
            }
            state.closed.clear();
            state.out.push(message.clone());
            state.order.extend(ids);
            continue;
        }
        if state.order.is_empty() {
            state.out.push(message.clone());
        } else {
            state.deferred.push(message.clone());
        }
    }
    if !state.order.is_empty() {
        state.flush();
    }
    state.out
}

fn merge_adjacent_users(messages: Vec<Value>) -> Vec<Value> {
    if messages.len() < 2 {
        return messages;
    }
    let mut out: Vec<Value> = Vec::with_capacity(messages.len());
    for message in messages {
        let fold = out.last().is_some_and(|previous| {
            message.get("role").and_then(Value::as_str) == Some("user")
                && previous.get("role").and_then(Value::as_str) == Some("user")
        });
        if fold {
            let previous = out.pop().expect("checked above");
            out.push(merge_user_pair(&previous, &message));
        } else {
            out.push(message);
        }
    }
    out
}

fn merge_user_pair(first: &Value, second: &Value) -> Value {
    let mut merged = first.as_object().cloned().unwrap_or_default();
    merged.insert(
        "content".into(),
        combine_content(first.get("content"), second.get("content")),
    );
    for (key, value) in second.as_object().into_iter().flatten() {
        if key != "role" && key != "content" && is_blank(merged.get(key)) {
            merged.insert(key.clone(), value.clone());
        }
    }
    Value::Object(merged)
}

/// Go `foldWorkbuddyTrailingCommentary`: when tools are declared, a closing assistant remark
/// after tool results joins the tool-carrying turn (or is dropped when none carries one).
fn fold_trailing_commentary(mut messages: Vec<Value>, body: &Value) -> Vec<Value> {
    if !body.get("tools").is_some_and(Value::is_array) || messages.len() < 2 {
        return messages;
    }
    let last = messages.len() - 1;
    if !messages[last].is_object()
        || messages[last].get("role").and_then(Value::as_str) != Some("assistant")
        || has_tool_calls(&messages[last])
    {
        return messages;
    }
    let mut start = last;
    while start > 0 {
        let Some(previous) = messages[start - 1].as_object() else {
            return messages;
        };
        if role(previous) != "tool" {
            break;
        }
        start -= 1;
    }
    let saw_result = start + 2 <= messages.len();
    let target = start.checked_sub(1).map(|index| &messages[index]);
    let carries_calls = target.is_some_and(|target| {
        target.get("role").and_then(Value::as_str) == Some("assistant") && has_tool_calls(target)
    });
    if !saw_result || !carries_calls {
        messages.truncate(last);
        return messages;
    }
    let merged = merge_assistant_pair(&messages[start - 1], &messages[last]);
    messages.truncate(start - 1);
    messages.push(merged);
    messages
}
