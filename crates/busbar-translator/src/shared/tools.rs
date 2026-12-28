//! Tool-call identity, deduplication, and fit helpers.

use serde_json::{Value, json};
use std::collections::HashSet;

/// Repairs missing tool call IDs and pairs ID-less tool results in order.
pub fn ensure_tool_call_ids(messages: &mut [Value]) {
    let mut pending = Vec::<String>::new();
    let mut sequence = 0;
    for (index, message) in messages.iter_mut().enumerate() {
        match message.get("role").and_then(Value::as_str) {
            Some("assistant") => {
                if let Some(calls) = message
                    .get_mut("tool_calls")
                    .and_then(Value::as_array_mut)
                    .filter(|calls| !calls.is_empty())
                {
                    for (call_index, call) in calls.iter_mut().enumerate() {
                        if !call.is_object() {
                            continue;
                        }
                        if call
                            .get("id")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .is_empty()
                        {
                            call["id"] = json!(format!("call_{sequence}_{call_index}"));
                        }
                        if let Some(id) = call.get("id").and_then(Value::as_str) {
                            pending.push(id.to_owned());
                        }
                    }
                    sequence += 1;
                }
            }
            Some("tool") => {
                let id = message
                    .get("tool_call_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if id.is_empty() {
                    if !pending.is_empty() {
                        message["tool_call_id"] = json!(pending.remove(0));
                    } else {
                        message["tool_call_id"] = json!(format!("call_tool_{index}"));
                    }
                } else if let Some(position) = pending.iter().position(|candidate| candidate == id)
                {
                    pending.remove(position);
                }
            }
            _ => {}
        }
    }
}

/// Inserts synthetic tool messages for assistant calls lacking results.
pub fn add_missing_tool_responses(messages: &mut Vec<Value>) {
    ensure_tool_call_ids(messages);
    let mut index = 0;
    while index < messages.len() {
        let Some(calls) = messages[index].get("tool_calls").and_then(Value::as_array) else {
            index += 1;
            continue;
        };
        if messages[index].get("role").and_then(Value::as_str) != Some("assistant") {
            index += 1;
            continue;
        }
        let pending: Vec<String> = calls
            .iter()
            .filter_map(|call| call.get("id").and_then(Value::as_str).map(str::to_owned))
            .collect();
        let mut cursor = index + 1;
        let mut responded = HashSet::new();
        while cursor < messages.len()
            && messages[cursor].get("role").and_then(Value::as_str) == Some("tool")
        {
            if let Some(id) = messages[cursor].get("tool_call_id").and_then(Value::as_str) {
                responded.insert(id.to_owned());
            }
            cursor += 1;
        }
        let missing: Vec<Value> = pending
            .into_iter()
            .filter(|id| !responded.contains(id))
            .map(|id| json!({"role":"tool","tool_call_id":id,"content":"[No response received]"}))
            .collect();
        if missing.is_empty() {
            index = cursor.max(index + 1)
        } else {
            let added = missing.len();
            messages.splice(cursor..cursor, missing);
            index = cursor + added;
        }
    }
}

/// Deduplicates repeated calls by stable ID, retaining first occurrence.
pub fn dedupe_tool_calls(calls: &mut Vec<Value>) {
    let mut seen = HashSet::new();
    calls.retain(|call| {
        call.get("id")
            .and_then(Value::as_str)
            .is_none_or(|id| seen.insert(id.to_owned()))
    });
}

/// Reports whether a tool definition fits within serialized-byte budget.
pub fn tool_fits(tool: &Value, max_bytes: usize) -> bool {
    serde_json::to_vec(tool).is_ok_and(|encoded| encoded.len() <= max_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pairs_ids_and_inserts_missing_results() {
        let mut messages = vec![
            json!({"role":"assistant","tool_calls":[{"id":""},{"id":"known"}]}),
            json!({"role":"tool","content":"ok"}),
        ];
        add_missing_tool_responses(&mut messages);
        assert_eq!(messages[0]["tool_calls"][0]["id"], "call_0_0");
        assert_eq!(messages[1]["tool_call_id"], "call_0_0");
        assert_eq!(messages[2]["tool_call_id"], "known");
        assert_eq!(messages[2]["content"], "[No response received]");
    }
    #[test]
    fn dedupes_stable_call_ids() {
        let mut calls = vec![json!({"id":"x","value":1}), json!({"id":"x","value":2})];
        dedupe_tool_calls(&mut calls);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0]["value"], 1);
    }
    #[test]
    fn tool_fit_uses_serialized_bytes() {
        let tool = json!({"name":"x"});
        assert!(tool_fits(&tool, tool.to_string().len()));
        assert!(!tool_fits(&tool, 1));
    }
}
