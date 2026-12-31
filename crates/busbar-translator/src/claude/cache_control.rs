//! Anthropic prompt-cache breakpoint placement and four-marker budget.

use serde_json::{Value, json};

const MARKER_BUDGET: usize = 4;
const TYPED_TAIL_CACHE_MIN_BODY: usize = 200_000;

/// Returns the final tool index that may carry a cache breakpoint.
pub fn last_cacheable_tool_index(tools: &[Value]) -> Option<usize> {
    tools
        .iter()
        .rposition(|tool| tool.get("defer_loading").and_then(Value::as_bool) != Some(true))
}

/// Places head anchors, caches eligible tail results, and enforces Claude's four-marker limit.
pub fn anchor_claude_cache(body: &Value, body_len: usize, ttl: &str) -> Value {
    let mut request = body.clone();
    normalize_message_content(&mut request);
    if let Some(tools) = request.get_mut("tools").and_then(Value::as_array_mut) {
        if let Some(last) = last_cacheable_tool_index(tools) {
            for (index, tool) in tools.iter_mut().enumerate() {
                if let Some(tool) = tool.as_object_mut() {
                    if tool.get("defer_loading").and_then(Value::as_bool) == Some(true) {
                        tool.remove("cache_control");
                    } else if index == last {
                        if tool
                            .get("cache_control")
                            .and_then(Value::as_object)
                            .is_none_or(|marker| {
                                marker.get("type").and_then(Value::as_str) != Some("ephemeral")
                                    || marker.get("ttl").and_then(Value::as_str)
                                        != (ttl == "1h").then_some("1h")
                            })
                        {
                            tool.insert("cache_control".into(), anchor(ttl));
                        }
                    } else {
                        tool.remove("cache_control");
                    }
                }
            }
        } else {
            for tool in tools {
                if let Some(tool) = tool.as_object_mut() {
                    tool.remove("cache_control");
                }
            }
        }
    }
    if let Some(system) = request.get_mut("system").and_then(Value::as_array_mut) {
        let last = system.len().saturating_sub(1);
        for (index, block) in system.iter_mut().enumerate() {
            if let Some(block) = block.as_object_mut() {
                if index == last {
                    if block
                        .get("cache_control")
                        .and_then(Value::as_object)
                        .is_none_or(|marker| {
                            marker.get("type").and_then(Value::as_str) != Some("ephemeral")
                                || marker.get("ttl").and_then(Value::as_str)
                                    != (ttl == "1h").then_some("1h")
                        })
                    {
                        block.insert("cache_control".into(), anchor(ttl));
                    }
                } else {
                    block.remove("cache_control");
                }
            }
        }
    }
    mark_final_tool_results(&mut request, body_len);
    cap_cache_markers(&mut request);
    request
}

/// Marks a body made from a Chat or Responses request, whose client cannot place cache marks:
/// the head as [`anchor_claude_cache`] does, and the conversation up to the last answer.
pub fn anchor_converted_cache(body: &Value, ttl: &str) -> Value {
    let mut request = body.clone();
    if let Some(system) = request.get_mut("system")
        && let Some(text) = system.as_str().filter(|text| !text.trim().is_empty())
    {
        *system = json!([{"type":"text","text":text}]);
    }
    let answer = request
        .get_mut("messages")
        .and_then(Value::as_array_mut)
        .and_then(|messages| {
            messages
                .iter_mut()
                .rev()
                .find(|message| message.get("role").and_then(Value::as_str) == Some("assistant"))
        });
    if let Some(content) = answer.and_then(|message| message.get_mut("content")) {
        if let Some(text) = content.as_str().filter(|text| !text.trim().is_empty()) {
            *content = json!([{"type":"text","text":text}]);
        }
        if let Some(block) = content.as_array_mut().and_then(|blocks| {
            blocks.iter_mut().rev().find(|block| {
                block.is_object()
                    && !matches!(
                        block.get("type").and_then(Value::as_str),
                        Some("thinking" | "redacted_thinking")
                    )
            })
        }) {
            block["cache_control"] = anchor("5m");
        }
    }
    let length = serde_json::to_vec(&request).map_or(0, |bytes| bytes.len());
    anchor_claude_cache(&request, length, ttl)
}

fn anchor(ttl: &str) -> Value {
    if ttl == "1h" {
        json!({"type":"ephemeral","ttl":"1h"})
    } else {
        json!({"type":"ephemeral"})
    }
}

fn normalize_message_content(request: &mut Value) {
    let Some(messages) = request.get_mut("messages").and_then(Value::as_array_mut) else {
        return;
    };
    for message in messages {
        if let Some(Value::Object(block)) = message.get_mut("content") {
            let mut block = std::mem::take(block);
            block.remove("cache_control");
            message["content"] = Value::Array(vec![Value::Object(block)]);
        }
    }
}

#[cfg(test)]
fn marker_count(request: &Value) -> usize {
    let system = request
        .get("system")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|block| block.get("cache_control").is_some())
        .count();
    let tools = request
        .get("tools")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|tool| tool.get("cache_control").is_some())
        .count();
    let messages = request
        .get("messages")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|message| message.get("content").and_then(Value::as_array))
        .flatten()
        .filter(|block| block.get("cache_control").is_some())
        .count();
    system + tools + messages
}

fn mark_final_tool_results(request: &mut Value, body_len: usize) {
    let Some(messages) = request.get_mut("messages").and_then(Value::as_array_mut) else {
        return;
    };
    let Some(tail) = messages.last_mut() else {
        return;
    };
    if tail.get("role").and_then(Value::as_str) != Some("user") {
        return;
    }
    let content = match tail.get("content") {
        Some(Value::Array(blocks)) => blocks.clone(),
        Some(Value::Object(block)) => vec![Value::Object(block.clone())],
        Some(Value::String(text))
            if body_len >= TYPED_TAIL_CACHE_MIN_BODY && !text.trim().is_empty() =>
        {
            vec![json!({"type":"text","text":text})]
        }
        _ => return,
    };
    if content
        .iter()
        .any(|block| block.get("cache_control").is_some())
    {
        return;
    }
    let has_result = content
        .iter()
        .any(|block| block.get("type").and_then(Value::as_str) == Some("tool_result"));
    if !has_result && body_len < TYPED_TAIL_CACHE_MIN_BODY {
        return;
    }
    let mut content = content;
    if let Some(block) = content.iter_mut().rev().find(|block| {
        block.get("type").and_then(Value::as_str) != Some("thinking")
            && block.get("type").and_then(Value::as_str) != Some("redacted_thinking")
    }) {
        block["cache_control"] = anchor("5m");
        tail["content"] = Value::Array(content);
    }
}

fn cap_cache_markers(request: &mut Value) {
    let mut paths = Vec::new();
    if let Some(system) = request.get("system").and_then(Value::as_array) {
        if system
            .last()
            .is_some_and(|block| block.get("cache_control").is_some())
        {
            paths.push(("system", system.len() - 1, system.len() - 1, true));
        }
        for (index, block) in system
            .iter()
            .enumerate()
            .take(system.len().saturating_sub(1))
        {
            if block.get("cache_control").is_some() {
                paths.push(("system", index, index, false));
            }
        }
    }
    let last_tool = request
        .get("tools")
        .and_then(Value::as_array)
        .and_then(|tools| last_cacheable_tool_index(tools));
    if let Some(tools) = request.get("tools").and_then(Value::as_array) {
        if let Some(index) = last_tool
            && tools[index].get("cache_control").is_some()
        {
            paths.push(("tools", index, index, true));
        }
        for (index, tool) in tools.iter().enumerate() {
            if Some(index) != last_tool && tool.get("cache_control").is_some() {
                paths.push(("tools", index, index, false));
            }
        }
    }
    if let Some(messages) = request.get("messages").and_then(Value::as_array) {
        for (index, message) in messages.iter().enumerate() {
            if let Some(blocks) = message.get("content").and_then(Value::as_array) {
                for (block_index, block) in blocks.iter().enumerate() {
                    if block.get("cache_control").is_some() {
                        paths.push(("messages", index, block_index, false));
                    }
                }
            }
        }
    }
    let protected = paths
        .iter()
        .filter(|(_, _, _, head)| *head)
        .count()
        .min(MARKER_BUDGET);
    let removable = paths
        .iter()
        .filter(|(_, _, _, head)| !head)
        .copied()
        .collect::<Vec<_>>();
    let keep_rest = MARKER_BUDGET.saturating_sub(protected);
    let excess = removable.len().saturating_sub(keep_rest);
    for (kind, index, block_index, _) in removable.into_iter().take(excess) {
        let target = match kind {
            "system" => request
                .get_mut("system")
                .and_then(Value::as_array_mut)
                .and_then(|items| items.get_mut(index)),
            "tools" => request
                .get_mut("tools")
                .and_then(Value::as_array_mut)
                .and_then(|items| items.get_mut(index)),
            "messages" => request
                .get_mut("messages")
                .and_then(Value::as_array_mut)
                .and_then(|items| items.get_mut(index))
                .and_then(|message| message.get_mut("content"))
                .and_then(Value::as_array_mut)
                .and_then(|items| items.get_mut(block_index)),
            _ => None,
        };
        if let Some(Value::Object(block)) = target {
            block.remove("cache_control");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anchors_non_deferred_tools_system_and_tool_result_tail() {
        let body = json!({
            "system":[{"type":"text","text":"s"}],
            "tools":[{"name":"a"},{"name":"b"},{"name":"deferred","defer_loading":true}],
            "messages":[
                {"role":"user","content":"question"},
                {"role":"assistant","content":[{"type":"tool_use","id":"c","name":"tool","input":{}}]},
                {"role":"user","content":[{"type":"tool_result","tool_use_id":"c","content":"ok"}]}
            ]
        });
        let result = anchor_claude_cache(&body, 40, "1h");
        assert_eq!(result["tools"][1]["cache_control"]["ttl"], "1h");
        assert!(result["tools"][2].get("cache_control").is_none());
        assert_eq!(result["system"][0]["cache_control"]["ttl"], "1h");
        assert_eq!(
            result["messages"][2]["content"][0]["cache_control"]["type"],
            "ephemeral"
        );
        assert_eq!(marker_count(&result), 3);
    }

    #[test]
    fn preserves_head_anchors_and_last_two_user_markers_when_over_budget() {
        let marker = json!({"type":"ephemeral"});
        let body = json!({
            "system":[{"type":"text","text":"s","cache_control":marker}],
            "tools":[{"name":"tool"}],
            "messages":[
                {"role":"user","content":[{"type":"text","text":"1","cache_control":marker}]},
                {"role":"assistant","content":[{"type":"text","text":"2","cache_control":marker}]},
                {"role":"user","content":[{"type":"text","text":"3","cache_control":marker}]},
                {"role":"assistant","content":[{"type":"text","text":"4","cache_control":marker}]}
            ]
        });
        let result = anchor_claude_cache(&body, 10, "");
        assert_eq!(marker_count(&result), 4);
        assert!(result["system"][0].get("cache_control").is_some());
        assert!(result["tools"][0].get("cache_control").is_some());
        assert!(
            result["messages"][0]["content"][0]
                .get("cache_control")
                .is_none()
        );
        assert!(
            result["messages"][1]["content"][0]
                .get("cache_control")
                .is_none()
        );
        assert!(
            result["messages"][2]["content"][0]
                .get("cache_control")
                .is_some()
        );
        assert!(
            result["messages"][3]["content"][0]
                .get("cache_control")
                .is_some()
        );
    }
}
