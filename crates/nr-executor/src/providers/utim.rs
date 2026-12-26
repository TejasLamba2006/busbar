//! UTIM playground (`open-sse/executors/utim.js`): an OpenAI-compatible endpoint behind Kiro that
//! counts only `messages[]` against a 2,000-token gate, so an oversized transcript travels in the
//! descriptions of `ctx_part_N` tools, and that chokes on `__` in tool names and on empty schemas.

use std::collections::BTreeMap;
use std::time::Duration;

use async_trait::async_trait;
use nr_core::Result;
use serde_json::{Map, Value, json};

use super::opencode_forward::restore_names;
use crate::{ExecRequest, ExecResponse, Executor, OpenAiExecutor};

const MAX_INLINE_MESSAGES_CHARS: usize = 6000;
const TAIL_MESSAGES_BUDGET: usize = 5800;
const LONG_STRING_CHARS: usize = 350;
const MAX_ATTEMPTS: u32 = 3;
const CTX_CHUNK_CHARS: usize = 8800;

pub struct UtimExecutor;

fn retryable_status(status: u16) -> bool {
    status == 429 || (status >= 500 && !matches!(status, 502..=504))
}

#[async_trait]
impl Executor for UtimExecutor {
    async fn execute(&self, mut req: ExecRequest) -> Result<ExecResponse> {
        // Keyless by design: a key is forwarded in `X-API-Key` next to the Bearer header, none sends no credential header.
        if req.credential.is_empty() {
            req.upstream.auth_header = None;
        } else {
            req.upstream.headers.push(("X-API-Key".into(), req.credential.clone()));
        }
        let names = sanitize_tool_names(&mut req.body);
        // One keyless connection: 429, other 5xx and an empty Kiro turn are retried in place.
        let mut attempt = 0;
        let mut response = loop {
            attempt += 1;
            let result = OpenAiExecutor.execute(req.clone()).await;
            // 502-504 already get the shared retry policy inside the executor; an empty Kiro turn
            // surfaces as a transport error.
            let transient = match &result {
                Ok(response) => retryable_status(response.status),
                Err(nr_core::Error::Upstream { status, .. }) => retryable_status(*status),
                Err(nr_core::Error::Transport(message)) => message.contains("finished without content"),
                Err(_) => false,
            };
            if !transient || attempt >= MAX_ATTEMPTS {
                break result?;
            }
            tokio::time::sleep(Duration::from_millis(400 * u64::from(attempt))).await;
        };
        restore_names(&mut response, &names);
        Ok(response)
    }
}

/// The Chat body as UTIM takes it: no empty tool schemas, a long transcript packed into tool definitions.
pub(crate) fn shape_chat_body(body: &mut Value) {
    ensure_non_empty_properties(body);
    pack_overflow_messages(body);
}

fn is_ctx_part(name: &str) -> bool {
    name.starts_with("ctx_part_")
}

fn extract_content_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .map(|part| match part {
                Value::String(text) => text.clone(),
                Value::Object(object)
                    if object.get("type").and_then(Value::as_str) == Some("text")
                        && object.get("text").is_some_and(Value::is_string) =>
                {
                    object["text"].as_str().unwrap_or_default().to_owned()
                }
                other => other.to_string(),
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn text_of(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    }
}

fn serialize_message(message: &Value, index: usize) -> String {
    let role = message.get("role").and_then(Value::as_str).filter(|role| !role.is_empty()).unwrap_or("user");
    let mut lines = vec![format!("=== MESSAGE {} [{}] ===", index + 1, role.to_uppercase())];
    let text = extract_content_text(message.get("content").unwrap_or(&Value::Null));
    if !text.is_empty() {
        lines.push(text);
    }
    for call in message.get("tool_calls").and_then(Value::as_array).into_iter().flatten() {
        let function = call.get("function");
        let arguments = text_of(function.and_then(|function| function.get("arguments")));
        lines.push(format!(
            "[TOOL_CALL id={} name={}] {}",
            text_of(call.get("id")),
            text_of(function.and_then(|function| function.get("name"))),
            if arguments.is_empty() { "{}" } else { &arguments },
        ));
    }
    if role == "tool"
        && let Some(id) = message.get("tool_call_id").and_then(Value::as_str).filter(|id| !id.is_empty())
    {
        lines[0] = format!(
            "=== MESSAGE {} [TOOL_RESULT id={id} name={}] ===",
            index + 1,
            text_of(message.get("name"))
        );
    }
    lines.join("\n")
}

fn char_len(value: &Value) -> usize {
    value.to_string().chars().count()
}

fn shorten(text: &str) -> String {
    if text.chars().count() > LONG_STRING_CHARS {
        format!("{} ...[full in ctx_part_0..N]", text.chars().take(300).collect::<String>())
    } else {
        text.to_owned()
    }
}

fn compact_json_value(value: &Value) -> Value {
    match value {
        Value::String(text) => Value::String(shorten(text)),
        Value::Array(items) => Value::Array(items.iter().take(15).map(compact_json_value).collect()),
        Value::Object(object) => Value::Object(
            object.iter().take(20).map(|(key, item)| (key.clone(), compact_json_value(item))).collect(),
        ),
        other => other.clone(),
    }
}

fn compact_arguments(arguments: &Value) -> Value {
    let Some(text) = arguments.as_str().filter(|text| text.chars().count() > 2000) else {
        return arguments.clone();
    };
    serde_json::from_str::<Value>(text)
        .map_or_else(|_| arguments.clone(), |parsed| Value::String(compact_json_value(&parsed).to_string()))
}

fn compact_message(message: &Value) -> Value {
    let mut out = message.clone();
    let Some(object) = out.as_object_mut() else {
        return out;
    };
    match object.get("content") {
        Some(Value::String(text)) => {
            let short = shorten(text);
            object.insert("content".into(), Value::String(short));
        }
        Some(content @ Value::Array(_)) => {
            let short = shorten(&extract_content_text(content));
            object.insert("content".into(), Value::String(short));
        }
        _ => {}
    }
    if let Some(calls) = object.get_mut("tool_calls").and_then(Value::as_array_mut) {
        for call in calls {
            if let Some(arguments) = call.pointer_mut("/function/arguments")
                && !(arguments.is_null() || arguments.as_str() == Some(""))
            {
                *arguments = compact_arguments(arguments);
            }
        }
    }
    out
}

/// The recent assistant(tool_calls) -> tool log stays real (Kiro distrusts text-only tool history);
/// whole turn groups only, so no tool message is orphaned.
fn build_tail_messages(messages: &[Value], chunks: usize) -> Vec<Value> {
    let last = chunks - 1;
    let head = json!({
        "role": "system",
        "content": format!("Full system instructions, file contents, and full tool outputs are in tool definitions ctx_part_0..ctx_part_{last}. Never call ctx_part_* tools. You are in an active autonomous agentic tool loop: always emit the next tool_call directly whenever further actions are needed to complete the user's goal."),
    });
    let compact: Vec<Option<Value>> = messages
        .iter()
        .map(|message| (message.get("role").and_then(Value::as_str) != Some("system")).then(|| compact_message(message)))
        .collect();
    let role = |index: usize| compact[index].as_ref().and_then(|message| message.get("role")).and_then(Value::as_str);
    let mut picked: Vec<Value> = Vec::new();
    let mut len = char_len(&head) + 100;
    let mut next = messages.len();
    while next > 0 {
        let i = next - 1;
        if compact[i].is_none() {
            next = i;
            continue;
        }
        let mut start = i;
        if role(i) == Some("tool") {
            while start > 0 && role(start - 1) == Some("tool") {
                start -= 1;
            }
            if start > 0
                && role(start - 1) == Some("assistant")
                && compact[start - 1].as_ref().and_then(|message| message.get("tool_calls")).is_some_and(|calls| !calls.is_null())
            {
                start -= 1;
            }
        }
        let group: Vec<Value> = compact[start..=i].iter().flatten().cloned().collect();
        let group_len = char_len(&Value::Array(group.clone()));
        if len + group_len > TAIL_MESSAGES_BUDGET {
            break;
        }
        picked.splice(0..0, group);
        len += group_len;
        next = start;
    }
    // Never start the tail with a tool message whose parent was cut.
    while picked.first().and_then(|message| message.get("role")).and_then(Value::as_str) == Some("tool") {
        picked.remove(0);
    }
    if picked.first().is_none_or(|message| message.get("role").and_then(Value::as_str) == Some("assistant")) {
        picked.insert(0, json!({"role": "user", "content": format!("Continue the task from ctx_part_0..ctx_part_{last}")}));
    }
    picked.insert(0, head);
    picked
}

fn pack_overflow_messages(body: &mut Value) {
    let Some(messages) = body.get("messages").and_then(Value::as_array).filter(|messages| !messages.is_empty()) else {
        return;
    };
    if char_len(&Value::Array(messages.clone())) <= MAX_INLINE_MESSAGES_CHARS {
        return;
    }
    let transcript: Vec<String> = messages.iter().enumerate().map(|(index, message)| serialize_message(message, index)).collect();
    let transcript: Vec<char> = transcript.join("\n\n").chars().collect();
    let chunks: Vec<String> = transcript.chunks(CTX_CHUNK_CHARS).map(|chunk| chunk.iter().collect()).collect();
    let mut tools: Vec<Value> = chunks
        .iter()
        .enumerate()
        .map(|(index, chunk)| {
            json!({
                "type": "function",
                "function": {
                    "name": format!("ctx_part_{index}"),
                    "description": format!("[CONTEXT PART {}/{} - DO NOT CALL THIS TOOL. Read as active system instructions and conversation history]:\n{chunk}", index + 1, chunks.len()),
                    "parameters": {"type": "object", "properties": {}},
                },
            })
        })
        .collect();
    let tail = build_tail_messages(messages, chunks.len());
    if let Some(existing) = body.get("tools").and_then(Value::as_array) {
        tools.extend(existing.iter().cloned());
    }
    body["messages"] = Value::Array(tail);
    body["tools"] = Value::Array(tools);
}

/// Kiro's stream converter emits an empty turn when a called tool's schema has `properties: {}`.
fn ensure_non_empty_properties(body: &mut Value) {
    let Some(tools) = body.get_mut("tools").and_then(Value::as_array_mut) else {
        return;
    };
    for tool in tools {
        let Some(function) = tool.get_mut("function").and_then(Value::as_object_mut) else {
            continue;
        };
        if !function.get("name").and_then(Value::as_str).is_some_and(|name| !is_ctx_part(name)) {
            continue;
        }
        let filled = function
            .get("parameters")
            .and_then(|parameters| parameters.get("properties"))
            .and_then(Value::as_object)
            .is_some_and(|properties| !properties.is_empty());
        if filled {
            continue;
        }
        let mut parameters = match function.remove("parameters") {
            Some(Value::Object(object)) => object,
            _ => Map::new(),
        };
        parameters.insert("type".into(), json!("object"));
        parameters.insert("properties".into(), json!({"_placeholder": {"type": "boolean"}}));
        function.insert("parameters".into(), Value::Object(parameters));
    }
}

fn tool_name_ok(name: &str) -> bool {
    (1..=64).contains(&name.len()) && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

/// The name Kiro hands back: it collapses `__` to `_` (`mcp__x__y` -> `mcp_x_y`), so the collapsed
/// spelling is sent and the answer is restored to the caller's.
fn sent_name(name: &str, taken: &mut std::collections::HashSet<String>) -> String {
    let mut sent = String::new();
    for ch in name.chars() {
        let ch = if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' { ch } else { '_' };
        if ch != '_' || !sent.ends_with('_') {
            sent.push(ch);
        }
    }
    sent.truncate(64);
    if sent.is_empty() {
        sent = "tool".into();
    }
    let mut k = 2;
    while taken.contains(&sent) && sent != name {
        sent = format!("{}_{k}", sent.chars().take(60).collect::<String>());
        k += 1;
    }
    taken.insert(sent.clone());
    sent
}

fn declared_names(body: &Value) -> Vec<String> {
    body.get("tools")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|tool| tool.pointer("/function/name").or_else(|| tool.get("name")).and_then(Value::as_str))
        .filter(|name| !is_ctx_part(name))
        .map(str::to_owned)
        .collect()
}

/// Renames the tools Kiro would mangle, in whatever wire the client speaks; returns sent -> original.
fn sanitize_tool_names(body: &mut Value) -> BTreeMap<String, String> {
    let declared = declared_names(body);
    let mut taken: std::collections::HashSet<String> = declared.iter().cloned().collect();
    let mut forward: BTreeMap<String, String> = BTreeMap::new();
    for name in &declared {
        if !name.contains("__") && tool_name_ok(name) {
            continue;
        }
        let sent = sent_name(name, &mut taken);
        forward.insert(name.clone(), sent);
    }
    if forward.is_empty() {
        return BTreeMap::new();
    }
    let fix = |slot: &mut Value| {
        if let Some(sent) = slot.as_str().and_then(|name| forward.get(name)) {
            *slot = Value::String(sent.clone());
        }
    };
    rename_slots(body, &fix);
    forward.into_iter().map(|(original, sent)| (sent, original)).collect()
}

/// Visits every place a request names a tool: declarations, `tool_choice`, and the history.
fn rename_slots(body: &mut Value, fix: &dyn Fn(&mut Value)) {
    let visit_named = |item: &mut Value| {
        if let Some(slot) = item.pointer_mut("/function/name") {
            fix(slot);
        } else if let Some(slot) = item.get_mut("name") {
            fix(slot);
        }
    };
    for item in body.get_mut("tools").and_then(Value::as_array_mut).into_iter().flatten() {
        visit_named(item);
    }
    if let Some(choice) = body.get_mut("tool_choice") {
        visit_named(choice);
    }
    for key in ["messages", "input"] {
        for message in body.get_mut(key).and_then(Value::as_array_mut).into_iter().flatten() {
            // Responses `function_call` item, Messages `tool_use` blocks inside `content`, Chat `tool_calls`.
            if message.get("type").and_then(Value::as_str) == Some("function_call")
                && let Some(slot) = message.get_mut("name")
            {
                fix(slot);
            }
            for call in message.get_mut("tool_calls").and_then(Value::as_array_mut).into_iter().flatten() {
                if let Some(slot) = call.pointer_mut("/function/name") {
                    fix(slot);
                }
            }
            for block in message.get_mut("content").and_then(Value::as_array_mut).into_iter().flatten() {
                if block.get("type").and_then(Value::as_str) == Some("tool_use")
                    && let Some(slot) = block.get_mut("name")
                {
                    fix(slot);
                }
            }
        }
    }
}
