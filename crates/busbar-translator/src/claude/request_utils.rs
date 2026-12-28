//! Claude request policy helpers kept independent from wire translation.

use serde_json::{Value, json};

/// Keeps at most final four cache markers in tool/message order.
pub fn cap_cache_control(body: &mut Value) {
    let mut paths = Vec::new();
    if let Some(system) = body.get("system").and_then(Value::as_array) {
        for (index, block) in system.iter().enumerate() {
            if block.get("cache_control").is_some() {
                paths.push(format!("/system/{index}/cache_control"));
            }
        }
    }
    if let Some(tools) = body.get("tools").and_then(Value::as_array) {
        for (index, tool) in tools.iter().enumerate() {
            if tool.get("cache_control").is_some() {
                paths.push(format!("/tools/{index}/cache_control"));
            }
        }
    }
    if let Some(messages) = body.get("messages").and_then(Value::as_array) {
        for (index, message) in messages.iter().enumerate() {
            if let Some(blocks) = message.get("content").and_then(Value::as_array) {
                for (block_index, block) in blocks.iter().enumerate() {
                    if block.get("cache_control").is_some() {
                        paths.push(format!(
                            "/messages/{index}/content/{block_index}/cache_control"
                        ));
                    }
                }
            }
        }
    }
    let excess = paths.len().saturating_sub(4);
    for path in paths.into_iter().take(excess) {
        if let Some((parent, key)) = path.rsplit_once('/')
            && let Some(object) = body.pointer_mut(parent).and_then(Value::as_object_mut)
        {
            object.remove(key);
        }
    }
}

/// Defaults Claude tool type to `custom`, retaining explicit built-in types.
pub fn default_tool_types(body: &Value) -> Value {
    let mut result = body.clone();
    if let Some(tools) = result.get_mut("tools").and_then(Value::as_array_mut) {
        for tool in tools {
            if let Some(object) = tool.as_object_mut() {
                object.entry("type").or_insert_with(|| json!("custom"));
            }
        }
    }
    result
}

/// Drops leading Claude Code identity block from string or array system prompt.
pub fn drop_claude_code_identity(body: &Value) -> Value {
    let mut result = body.clone();
    let Some(system) = result.get_mut("system") else {
        return result;
    };
    if let Some(text) = system.as_str() {
        if is_identity(text) {
            let remainder = text
                .find('\n')
                .map(|index| text[index + 1..].trim())
                .filter(|remainder| !remainder.is_empty());
            if let Some(remainder) = remainder {
                result["system"] = json!(remainder);
            } else {
                result.as_object_mut().map(|object| object.remove("system"));
            }
        }
        return result;
    }
    if let Some(blocks) = system.as_array_mut() {
        let mut count = 0;
        for block in blocks.iter() {
            if block
                .get("text")
                .and_then(Value::as_str)
                .is_some_and(is_identity)
            {
                count += 1;
            } else {
                break;
            }
        }
        blocks.drain(..count);
        if blocks.is_empty() {
            result.as_object_mut().map(|object| object.remove("system"));
        }
    }
    result
}

fn is_identity(text: &str) -> bool {
    text.trim()
        .to_ascii_lowercase()
        .starts_with("you are claude code")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn caps_markers_and_defaults_tool_types() {
        let mut body = json!({"system":[{"text":"s","cache_control":{}},{"text":"s2","cache_control":{}}],"tools":[{"name":"a","cache_control":{}},{"name":"b","cache_control":{}},{"name":"c","cache_control":{}}]});
        cap_cache_control(&mut body);
        assert_eq!(body.to_string().matches("cache_control").count(), 4);
        let typed = default_tool_types(
            &json!({"tools":[{"name":"read"},{"name":"computer","type":"computer_use"}]}),
        );
        assert_eq!(typed["tools"][0]["type"], "custom");
        assert_eq!(typed["tools"][1]["type"], "computer_use");
    }
    #[test]
    fn identity_removal_is_prefix_scoped_and_keeps_following_blocks() {
        let input = json!({"system":[{"type":"text","text":"You are Claude Code, version x"},{"type":"text","text":"real prompt"}]});
        let output = drop_claude_code_identity(&input);
        assert_eq!(output["system"].as_array().map(Vec::len), Some(1));
        assert_eq!(output["system"][0]["text"], "real prompt");
    }
}
