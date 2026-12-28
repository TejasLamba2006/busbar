//! Cleanup and replay of Claude inline tool-call history.

use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

/// Applies argumentless-call and inline-tool edits before request conversion.
pub fn prepare_request(body: &Value) -> Value {
    let mut result = body.clone();
    if let Some(messages) = result.get_mut("messages").and_then(Value::as_array_mut) {
        drop_argumentless_tool_uses(messages);
    }
    apply_inline_tool_edits(&mut result);
    result
}

fn drop_argumentless_tool_uses(messages: &mut Vec<Value>) {
    let mut named_with_arguments = HashSet::new();
    for block in messages
        .iter()
        .filter_map(|message| message.get("content").and_then(Value::as_array))
        .flatten()
    {
        if block.get("type").and_then(Value::as_str) == Some("tool_use")
            && let Some(name) = block.get("name").and_then(Value::as_str)
            && !empty_input(block.get("input"))
        {
            named_with_arguments.insert(name.to_owned());
        }
    }
    if named_with_arguments.is_empty() {
        return;
    }
    let mut dropped_ids = HashSet::new();
    for message in messages.iter_mut() {
        let Some(blocks) = message.get_mut("content").and_then(Value::as_array_mut) else {
            continue;
        };
        blocks.retain(|block| {
            let drop = block.get("type").and_then(Value::as_str) == Some("tool_use")
                && block
                    .get("name")
                    .and_then(Value::as_str)
                    .is_some_and(|name| named_with_arguments.contains(name))
                && empty_input(block.get("input"));
            if drop && let Some(id) = block.get("id").and_then(Value::as_str) {
                dropped_ids.insert(id.to_owned());
            }
            !drop
        });
    }
    if dropped_ids.is_empty() {
        return;
    }
    for message in messages {
        if let Some(blocks) = message.get_mut("content").and_then(Value::as_array_mut) {
            blocks.retain(|block| {
                !matches!(
                    block.get("type").and_then(Value::as_str),
                    Some("tool_result" | "web_search_tool_result")
                ) || !block
                    .get("tool_use_id")
                    .and_then(Value::as_str)
                    .is_some_and(|id| dropped_ids.contains(id))
            });
        }
    }
}

fn empty_input(input: Option<&Value>) -> bool {
    match input {
        None | Some(Value::Null) => true,
        Some(Value::Object(object)) => object.is_empty(),
        Some(Value::String(text)) => matches!(text.trim(), "" | "{}" | "null"),
        _ => false,
    }
}

fn apply_inline_tool_edits(body: &mut Value) {
    let Some(messages) = body.get("messages").and_then(Value::as_array) else {
        return;
    };
    let mut added = HashMap::new();
    let mut order = Vec::new();
    let mut removed = HashSet::new();
    let mut changed = false;
    let mut kept_messages = Vec::with_capacity(messages.len());
    for raw in messages {
        let Some(mut message) = raw.as_object().cloned() else {
            kept_messages.push(raw.clone());
            continue;
        };
        let Some(blocks) = message.get("content").and_then(Value::as_array) else {
            kept_messages.push(raw.clone());
            continue;
        };
        let mut kept_blocks = Vec::with_capacity(blocks.len());
        for block in blocks {
            match block.get("type").and_then(Value::as_str) {
                Some("tool_addition") => {
                    changed = true;
                    let Some(tool) = block.get("tool") else {
                        continue;
                    };
                    let Some(name) = tool
                        .get("name")
                        .and_then(Value::as_str)
                        .filter(|name| !name.is_empty())
                    else {
                        continue;
                    };
                    let mut replacement = json!({"name":name,"input_schema":tool.get("input_schema").cloned().unwrap_or_else(|| json!({"type":"object","properties":{}}))});
                    if let Some(description) = tool
                        .get("description")
                        .and_then(Value::as_str)
                        .filter(|text| !text.is_empty())
                    {
                        replacement["description"] = json!(description);
                    }
                    if !added.contains_key(name) {
                        order.push(name.to_owned());
                    }
                    added.insert(name.to_owned(), replacement);
                }
                Some("tool_removal") => {
                    changed = true;
                    if let Some(name) = block
                        .get("name")
                        .and_then(Value::as_str)
                        .filter(|name| !name.is_empty())
                    {
                        removed.insert(name.to_owned());
                    }
                }
                _ => kept_blocks.push(block.clone()),
            }
        }
        if !kept_blocks.is_empty() {
            message.insert("content".into(), Value::Array(kept_blocks));
            kept_messages.push(Value::Object(message));
        }
    }
    if !changed {
        return;
    }
    let mut tools = Vec::new();
    if let Some(existing) = body.get("tools").and_then(Value::as_array) {
        for tool in existing {
            let Some(name) = tool.get("name").and_then(Value::as_str) else {
                tools.push(tool.clone());
                continue;
            };
            if removed.contains(name) {
                continue;
            }
            if let Some(replacement) = added.remove(name) {
                tools.push(replacement);
            } else {
                tools.push(tool.clone());
            }
        }
    }
    for name in order {
        if let Some(tool) = added.remove(&name) {
            tools.push(tool);
        }
    }
    body["messages"] = Value::Array(kept_messages);
    if tools.is_empty() {
        body.as_object_mut().map(|object| object.remove("tools"));
    } else {
        body["tools"] = Value::Array(tools);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removes_bare_calls_only_when_same_tool_has_argumentful_call() {
        let input = json!({"messages":[
            {"role":"assistant","content":[{"type":"tool_use","id":"bare","name":"shell","input":{}},{"type":"tool_use","id":"good","name":"shell","input":{"cmd":"ls"}},{"type":"tool_use","id":"todo","name":"todo","input":{}}]},
            {"role":"user","content":[{"type":"tool_result","tool_use_id":"bare","content":"bad"},{"type":"tool_result","tool_use_id":"good","content":"ok"}]}
        ]});
        let result = prepare_request(&input);
        assert_eq!(
            result
                .pointer("/messages/0/content/0/id")
                .and_then(Value::as_str),
            Some("good")
        );
        assert_eq!(
            result
                .pointer("/messages/0/content/1/id")
                .and_then(Value::as_str),
            Some("todo")
        );
        assert_eq!(
            result
                .pointer("/messages/1/content/0/tool_use_id")
                .and_then(Value::as_str),
            Some("good")
        );
    }

    #[test]
    fn replays_tool_edits_and_removes_edit_blocks() {
        let input = json!({"tools":[{"name":"remove"},{"name":"replace"}],"messages":[{"role":"user","content":[{"type":"tool_removal","name":"remove"},{"type":"tool_addition","tool":{"name":"replace","description":"new","input_schema":{"type":"object"}}},{"type":"tool_addition","tool":{"name":"new","input_schema":{"type":"object"}}},{"type":"text","text":"hi"}]}]});
        let result = prepare_request(&input);
        assert_eq!(result["tools"].as_array().map(Vec::len), Some(2));
        assert_eq!(result["tools"][0]["description"], "new");
        assert_eq!(result["tools"][1]["name"], "new");
        assert_eq!(
            result["messages"][0]["content"].as_array().map(Vec::len),
            Some(1)
        );
    }
}
