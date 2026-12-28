//! Tool declaration de-duplication for providers with conflicting tool names.

use serde_json::Value;
use std::collections::HashSet;

/// Removes duplicate same-named tools from DeepSeek requests, keeping the first.
pub fn dedupe_tools_deepseek(body: &[u8], model: &str) -> Vec<u8> {
    if !is_deepseek_model(model) {
        return body.to_vec();
    }
    let Ok(mut value) = serde_json::from_slice::<Value>(body) else {
        return body.to_vec();
    };
    if !dedupe_tools_deepseek_value(&mut value, model) {
        return body.to_vec();
    }
    serde_json::to_vec(&value).unwrap_or_else(|_| body.to_vec())
}

fn is_deepseek_model(model: &str) -> bool {
    let trimmed = model.trim();
    let without_override = trimmed
        .rfind('(')
        .filter(|&start| {
            trimmed.ends_with(')') && !trimmed[start + 1..trimmed.len() - 1].contains('(')
        })
        .map_or(trimmed, |start| trimmed[..start].trim_end());
    let clean_model = without_override
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    clean_model.starts_with("deepseek-")
}

/// `dedupe_tools_deepseek` over a decoded request; returns whether a tool was dropped.
pub fn dedupe_tools_deepseek_value(value: &mut Value, model: &str) -> bool {
    if !is_deepseek_model(model) {
        return false;
    }
    let Some(tools) = value.get_mut("tools").and_then(Value::as_array_mut) else {
        return false;
    };
    let mut seen = HashSet::new();
    let mut dropped = HashSet::new();
    let before = tools.len();
    tools.retain(|tool| {
        let name = declared_name(tool);
        if name.is_empty() {
            return true;
        }
        if seen.insert(name.clone()) {
            true
        } else {
            dropped.insert(name);
            false
        }
    });
    if tools.len() == before {
        return false;
    }
    if let Some(messages) = value.get_mut("messages") {
        clean_stripped_tool_references(messages, &dropped);
    }
    true
}

/// Removes built-in web tools superseded by declared Claude MCP web tools.
pub fn dedupe_claude_mcp_tools(body: &[u8]) -> Vec<u8> {
    if !body.windows(7).any(|window| window == b"\"tools\"") {
        return body.to_vec();
    }
    let Ok(mut value) = serde_json::from_slice::<Value>(body) else {
        return body.to_vec();
    };
    let Some(tools) = value.get("tools").and_then(Value::as_array) else {
        return body.to_vec();
    };
    if tools.is_empty() {
        return body.to_vec();
    }
    let names: Vec<String> = tools.iter().map(declared_name).collect();
    let forced = value
        .get("tool_choice")
        .and_then(Value::as_object)
        .and_then(|choice| {
            choice
                .get("function")
                .and_then(|function| function.get("name"))
                .or_else(|| choice.get("name"))
        })
        .and_then(Value::as_str)
        .unwrap_or_default();
    let exa = names.iter().any(|name| {
        matches!(
            name.as_str(),
            "mcp__exa__web_search_exa" | "mcp__exa__web_fetch_exa"
        )
    });
    let tavily = names.iter().any(|name| {
        matches!(
            name.as_str(),
            "mcp__tavily__tavily_search" | "mcp__tavily__tavily_extract"
        )
    });
    let browser = names
        .iter()
        .any(|name| name.starts_with("mcp__browsermcp__"));
    let strips: HashSet<String> = names
        .iter()
        .filter(|name| {
            name.as_str() != forced
                && ((exa || tavily)
                    && matches!(
                        name.as_str(),
                        "WebSearch" | "WebFetch" | "mcp__workspace__web_fetch"
                    )
                    || browser && name.starts_with("mcp__Claude_in_Chrome__"))
        })
        .cloned()
        .collect();
    if strips.is_empty() {
        return body.to_vec();
    }
    if let Some(messages) = value.get_mut("messages") {
        clean_stripped_tool_references(messages, &strips);
    }
    if let Some(tools) = value.get_mut("tools").and_then(Value::as_array_mut) {
        tools.retain(|tool| !strips.contains(&declared_name(tool)));
    }
    serde_json::to_vec(&value).unwrap_or_else(|_| body.to_vec())
}

fn declared_name(tool: &Value) -> String {
    tool.get("name")
        .and_then(Value::as_str)
        .or_else(|| tool.pointer("/function/name").and_then(Value::as_str))
        .unwrap_or_default()
        .to_owned()
}

fn clean_stripped_tool_references(messages: &mut Value, stripped: &HashSet<String>) {
    let Some(messages) = messages.as_array_mut() else {
        return;
    };
    for message in messages {
        let Some(blocks) = message.get_mut("content").and_then(Value::as_array_mut) else {
            continue;
        };
        for block in blocks {
            if block.get("type").and_then(Value::as_str) != Some("tool_result") {
                continue;
            }
            let Some(content) = block.get_mut("content").and_then(Value::as_array_mut) else {
                continue;
            };
            let removed: Vec<String> = content
                .iter()
                .filter(|item| item.get("type").and_then(Value::as_str) == Some("tool_reference"))
                .filter_map(|item| {
                    item.get("tool_name")
                        .and_then(Value::as_str)
                        .filter(|name| stripped.contains(*name))
                        .map(str::to_owned)
                })
                .collect();
            if removed.is_empty() {
                continue;
            }
            content.retain(|item| {
                !(item.get("type").and_then(Value::as_str) == Some("tool_reference")
                    && item
                        .get("tool_name")
                        .and_then(Value::as_str)
                        .is_some_and(|name| stripped.contains(name)))
            });
            if content.is_empty() {
                block["content"] = Value::Array(vec![
                    serde_json::json!({"type":"text","text":removed.iter().map(|name| format!("[Tool {name} is unavailable]")).collect::<Vec<_>>().join("\n")}),
                ]);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    #[test]
    fn deepseek_duplicate_definitions_keep_first_and_other_models_stay_unchanged() {
        let body = br#"{"tools":[{"name":"read"},{"name":"read"}]}"#;
        let result: Value =
            serde_json::from_slice(&dedupe_tools_deepseek(body, "openrouter/deepseek-chat"))
                .unwrap_or(Value::Null);
        assert_eq!(result["tools"].as_array().map(Vec::len), Some(1));
        assert_eq!(dedupe_tools_deepseek(body, "glm-4"), body);
    }

    #[test]
    fn deepseek_dedupe_cleans_reference_and_keeps_unrelated_tools() {
        let body = br#"{"tools":[{"name":"exa"},{"name":"exa"},{"name":"read"}],"messages":[{"role":"user","content":[{"type":"tool_result","content":[{"type":"tool_reference","tool_name":"exa"},{"type":"text","text":"ok"}]}]}]}"#;
        let value: Value =
            serde_json::from_slice(&dedupe_tools_deepseek(body, "deepseek-v4-flash(max)"))
                .unwrap_or(Value::Null);
        assert_eq!(value["tools"].as_array().map(Vec::len), Some(2));
        assert_eq!(
            value["messages"][0]["content"][0]["content"]
                .as_array()
                .map(Vec::len),
            Some(1)
        );
    }

    #[test]
    fn mcp_dedupe_preserves_forced_tool_and_rewrites_references() {
        let body = br#"{"tools":[{"name":"mcp__exa__web_search_exa"},{"name":"WebSearch"},{"name":"WebFetch"}],"tool_choice":{"type":"tool","name":"WebSearch"},"messages":[{"role":"user","content":[{"type":"tool_result","content":[{"type":"tool_reference","tool_name":"WebFetch"}]}]}]}"#;
        let value: Value =
            serde_json::from_slice(&dedupe_claude_mcp_tools(body)).unwrap_or(Value::Null);
        assert_eq!(value["tools"].as_array().map(Vec::len), Some(2));
        assert_eq!(
            value["messages"][0]["content"][0]["content"][0]["text"],
            "[Tool WebFetch is unavailable]"
        );
    }
}
