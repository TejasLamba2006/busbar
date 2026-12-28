//! Claude OAuth tool-cloak response decloaking (Go `claude_decloak.go`): the chat layer cloaks outgoing
//! tool names; these helpers restore the original names before a response reaches the client.

use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};

/// Go `CCDecoyTools`: Claude Code tool names declared as unusable decoys for OAuth cloaking.
pub const CC_DECOY_TOOLS: [&str; 20] = [
    "Task",
    "TaskOutput",
    "TaskStop",
    "TaskCreate",
    "TaskGet",
    "TaskUpdate",
    "TaskList",
    "Bash",
    "Glob",
    "Grep",
    "Read",
    "Edit",
    "Write",
    "NotebookEdit",
    "WebFetch",
    "WebSearch",
    "AskUserQuestion",
    "Skill",
    "EnterPlanMode",
    "ExitPlanMode",
];

const CLAUDE_TOOL_SUFFIX: &str = "_ide";

fn is_decoy_tool(name: &str) -> bool {
    CC_DECOY_TOOLS.contains(&name)
}

/// Recovers a tool name from a cloaked one when the map misses it (a retry or reconnect lost the map).
/// Decoy names are exempt: they reach the client unresolved so it sees "tool unavailable".
fn strip_cloak_suffix(name: &str) -> Option<&str> {
    if is_decoy_tool(name) {
        return None;
    }
    name.strip_suffix(CLAUDE_TOOL_SUFFIX)
        .filter(|original| !original.is_empty())
}

/// Restores original tool names in a non-streaming Claude response body.
pub fn decloak_claude_response_body(
    body: &[u8],
    tool_name_map: &HashMap<String, String>,
) -> Vec<u8> {
    let Ok(mut resp) = serde_json::from_slice::<Value>(body) else {
        return body.to_vec();
    };
    if !decloak_claude_response_value(&mut resp, tool_name_map) {
        return body.to_vec();
    }
    serde_json::to_vec(&resp).unwrap_or_else(|_| body.to_vec())
}

/// Restores original tool names in a parsed non-streaming Claude response; reports whether it changed.
pub fn decloak_claude_response_value(
    resp: &mut Value,
    tool_name_map: &HashMap<String, String>,
) -> bool {
    let Some(content) = resp.get_mut("content").and_then(Value::as_array_mut) else {
        return false;
    };
    let (mut has_valid_tools, mut saw_decoy, mut changed) = (false, false, false);
    for block in content.iter_mut() {
        if block.get("type").and_then(Value::as_str) != Some("tool_use") {
            continue;
        }
        let Some(name) = block.get("name").and_then(Value::as_str).map(str::to_owned) else {
            has_valid_tools = true;
            continue;
        };
        if let Some(original) = tool_name_map.get(&name) {
            block["name"] = json!(original);
            has_valid_tools = true;
            changed = true;
        } else if is_decoy_tool(&name) {
            decoy_to_text(block, &name);
            saw_decoy = true;
            changed = true;
        } else if let Some(stripped) = strip_cloak_suffix(&name) {
            block["name"] = json!(stripped);
            has_valid_tools = true;
            changed = true;
        } else {
            has_valid_tools = true;
        }
    }
    if !has_valid_tools
        && saw_decoy
        && resp.get("stop_reason").and_then(Value::as_str) == Some("tool_use")
    {
        resp["stop_reason"] = json!("end_turn");
        changed = true;
    }
    changed
}

fn decoy_to_text(block: &mut Value, name: &str) {
    block["type"] = json!("text");
    block["text"] = json!(format!("[Tool {name} is unavailable]"));
    if let Some(object) = block.as_object_mut() {
        for key in ["name", "input", "id"] {
            object.remove(key);
        }
    }
}

/// One processed SSE event ready to forward; `payload` is bare JSON without a `data:` prefix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecloakedEvent {
    /// The SSE `event:` header value; empty means a plain data line.
    pub event_type: String,
    pub payload: Vec<u8>,
}

impl DecloakedEvent {
    fn new(event_type: &str, payload: &[u8]) -> Self {
        Self {
            event_type: event_type.to_owned(),
            payload: payload.to_vec(),
        }
    }
}

/// Per-stream decloaking state across SSE chunks.
#[derive(Debug)]
pub struct ClaudeStreamDecloaker {
    tool_name_map: HashMap<String, String>,
    pub(crate) decoy_blocks: HashSet<i64>,
    has_valid_tools: bool,
    saw_decoy: bool,
}

impl ClaudeStreamDecloaker {
    /// Build only when cloaking was applied at all; an empty map still has the suffix fallback to do.
    pub fn new(tool_name_map: HashMap<String, String>) -> Self {
        Self {
            tool_name_map,
            decoy_blocks: HashSet::new(),
            has_valid_tools: false,
            saw_decoy: false,
        }
    }

    /// Processes one SSE chunk (a `data: {...}` line or the bare JSON payload), restoring original tool names
    /// and turning decoy tool calls into text blocks. The `[DONE]` sentinel passes through bare.
    pub fn events(&mut self, chunk: &[u8]) -> Vec<DecloakedEvent> {
        if chunk.is_empty() {
            return vec![DecloakedEvent::new("", chunk)];
        }
        let trimmed = String::from_utf8_lossy(chunk).trim().to_owned();
        let payload = trimmed
            .strip_prefix("data:")
            .map_or(trimmed.as_str(), str::trim)
            .to_owned();
        if payload.is_empty() {
            return Vec::new();
        }
        if payload == "[DONE]" {
            return vec![DecloakedEvent::new("", payload.as_bytes())];
        }
        let mut event_type = extract_event_type(&payload).to_owned();
        let contains = |needle: &[u8]| chunk.windows(needle.len()).any(|window| window == needle);
        if !contains(br#""tool_use""#)
            && !contains(br#""message_delta""#)
            && (self.decoy_blocks.is_empty()
                || (!contains(br#""content_block_delta""#)
                    && !contains(br#""content_block_stop""#)))
        {
            return vec![DecloakedEvent::new(&event_type, payload.as_bytes())];
        }
        let Ok(mut event) = serde_json::from_str::<Value>(&payload) else {
            return vec![DecloakedEvent::new(&event_type, payload.as_bytes())];
        };
        if let Some(kind) = event
            .get("type")
            .and_then(Value::as_str)
            .filter(|kind| !kind.is_empty())
        {
            event_type = kind.to_owned();
        }
        // A missing or malformed upstream index reads as 0.
        let block_index =
            crate::json_number::json_number(&event["index"]).map_or(0, |number| number as i64);
        let mut changed = false;
        let mut synthetic_text = String::new();
        match event_type.as_str() {
            "content_block_start" => {
                if let Some(block) = event
                    .get_mut("content_block")
                    .filter(|block| block.get("type").and_then(Value::as_str) == Some("tool_use"))
                {
                    match block.get("name").and_then(Value::as_str).map(str::to_owned) {
                        Some(name) => {
                            if let Some(original) = self.tool_name_map.get(&name) {
                                block["name"] = json!(original);
                                self.has_valid_tools = true;
                                changed = true;
                            } else if is_decoy_tool(&name) {
                                self.decoy_blocks.insert(block_index);
                                self.saw_decoy = true;
                                block["type"] = json!("text");
                                if let Some(object) = block.as_object_mut() {
                                    for key in ["name", "input", "id"] {
                                        object.remove(key);
                                    }
                                }
                                synthetic_text = format!("[Tool {name} is unavailable]");
                                changed = true;
                            } else if let Some(stripped) = strip_cloak_suffix(&name) {
                                block["name"] = json!(stripped);
                                self.has_valid_tools = true;
                                changed = true;
                            } else {
                                self.has_valid_tools = true;
                            }
                        }
                        None => self.has_valid_tools = true,
                    }
                }
            }
            "content_block_delta" => {
                if self.decoy_blocks.contains(&block_index) {
                    return Vec::new();
                }
            }
            "content_block_stop" => {
                self.decoy_blocks.remove(&block_index);
            }
            "message_delta" => {
                if let Some(delta) = event.get_mut("delta").and_then(Value::as_object_mut)
                    && delta.get("stop_reason").and_then(Value::as_str) == Some("tool_use")
                    && !self.has_valid_tools
                    && self.saw_decoy
                {
                    delta.insert("stop_reason".into(), json!("end_turn"));
                    changed = true;
                }
            }
            _ => {}
        }
        if !changed {
            return vec![DecloakedEvent::new(&event_type, payload.as_bytes())];
        }
        let Ok(updated) = serde_json::to_vec(&event) else {
            return vec![DecloakedEvent::new(&event_type, payload.as_bytes())];
        };
        let mut events = vec![DecloakedEvent::new(&event_type, &updated)];
        if !synthetic_text.is_empty() {
            let delta = json!({"type":"content_block_delta","index":block_index,"delta":{"type":"text_delta","text":synthetic_text}});
            events.push(DecloakedEvent::new(
                "content_block_delta",
                delta.to_string().as_bytes(),
            ));
        }
        events
    }
}

/// Reads the top-level `"type"` of an SSE JSON payload without parsing it; nested `type` keys are
/// ignored by tracking brace depth.
pub(crate) fn extract_event_type(payload: &str) -> &str {
    let bytes = payload.as_bytes();
    let (mut depth, mut in_string, mut escaped) = (0i32, false, false);
    for (index, &byte) in bytes.iter().enumerate() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_string {
            match byte {
                b'\\' => escaped = true,
                b'"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match byte {
            b'"' => {
                in_string = true;
                if depth == 1
                    && let Some(rest) = payload[index..].strip_prefix("\"type\":")
                {
                    let value = rest.trim_start_matches([' ', '\t']);
                    if let Some(value) = value.strip_prefix('"')
                        && let Some(end) = value.find('"')
                    {
                        return &value[..end];
                    }
                }
            }
            b'{' => depth += 1,
            b'}' => depth -= 1,
            _ => {}
        }
    }
    ""
}
