//! Repairs streamed OpenAI chunks whose tool-call fragments open a new index without an id
//! (Go `sse_toolcall.go`, upstream decolua/9router 95c9d03e `ensureStreamToolCallIds`).
//!
//! The streaming contract puts the id and name on the first fragment of a call and only
//! index + argument deltas on the rest; some providers open a brand-new index late and omit
//! the id, which strict clients answer with "Expected 'id' to be a string". The id is
//! remembered per index so later fragments of the same call reuse it.

use std::{
    collections::HashMap,
    time::{SystemTime, UNIX_EPOCH},
};

use serde_json::{Map, Value};

const NO_INDEX: i64 = -1;

#[derive(Debug, Default)]
pub struct ToolCallIdFill {
    pub(crate) seen: HashMap<i64, String>,
    /// Counter for no-index fragments, which upstream tracks under the JS `undefined` key.
    next: u64,
}

impl ToolCallIdFill {
    /// One instance per client stream: ids stay stable for the life of the stream.
    pub fn new() -> Self {
        Self::default()
    }

    /// Patch one chat-completion data payload; `Some` carries the rewritten payload. Payloads
    /// without `"tool_calls"` skip parsing entirely and an unparseable payload is untouched.
    pub fn fill(&mut self, payload: &[u8]) -> Option<Vec<u8>> {
        if !payload
            .windows(12)
            .any(|window| window == b"\"tool_calls\"")
        {
            return None;
        }
        let mut chunk: Value = serde_json::from_slice(payload).ok()?;
        let mut changed = false;
        for choice in chunk.get_mut("choices").and_then(Value::as_array_mut)? {
            let Some(delta) = choice.get_mut("delta").and_then(Value::as_object_mut) else {
                continue;
            };
            let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) else {
                continue;
            };
            let kept: Vec<Value> = calls
                .iter()
                .filter(|call| call.as_object().is_none_or(is_non_empty_delta))
                .cloned()
                .collect();
            if kept.len() != calls.len() {
                changed = true;
                if kept.is_empty() {
                    delta.remove("tool_calls");
                    continue;
                }
                delta.insert("tool_calls".into(), Value::Array(kept));
            }
            let Some(calls) = delta.get_mut("tool_calls").and_then(Value::as_array_mut) else {
                continue;
            };
            for call in calls {
                if let Some(call) = call.as_object_mut() {
                    changed |= self.assign_id(call);
                }
            }
        }
        changed.then(|| serde_json::to_vec(&chunk).ok()).flatten()
    }

    /// Records a provider-sent id or mints one; returns whether the call changed.
    fn assign_id(&mut self, call: &mut Map<String, Value>) -> bool {
        let index = tool_call_index(call);
        if let Some(id) = call
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
        {
            if let Some(index) = index {
                self.seen.insert(index, id.to_owned());
            }
            return false;
        }
        let key = index.unwrap_or(NO_INDEX);
        let id = match self.seen.get(&key) {
            Some(id) => id.clone(),
            None => {
                let millis = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |elapsed| elapsed.as_millis());
                let id = match index {
                    Some(index) => format!("call_{index}_{millis}"),
                    None => {
                        self.next += 1;
                        format!("call_{}_{millis}", self.next - 1)
                    }
                };
                self.seen.insert(key, id.clone());
                id
            }
        };
        call.insert("id".into(), Value::String(id));
        true
    }
}

/// Whether a tool-call delta carries client-meaningful data (id, name, arguments), a
/// non-function tool type or a provider extension. Empty function placeholders are dropped
/// before any id is allocated.
fn is_non_empty_delta(call: &Map<String, Value>) -> bool {
    if call
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(|kind| !kind.is_empty() && kind != "function")
    {
        return true;
    }
    if call
        .keys()
        .any(|key| !matches!(key.as_str(), "index" | "id" | "type" | "function"))
    {
        return true;
    }
    let function = call.get("function").and_then(Value::as_object);
    if function.is_some_and(|function| {
        function
            .keys()
            .any(|key| key != "name" && key != "arguments")
    }) {
        return true;
    }
    let text = |value: Option<&Value>| {
        value
            .and_then(Value::as_str)
            .is_some_and(|text| !text.is_empty())
    };
    text(call.get("id"))
        || function
            .is_some_and(|function| text(function.get("name")) || text(function.get("arguments")))
}

fn tool_call_index(call: &Map<String, Value>) -> Option<i64> {
    match call.get("index")? {
        Value::Number(number) => number.as_f64().map(|value| value as i64),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
}
