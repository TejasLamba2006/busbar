//! Normalizes OpenAI-compatible requests and strips blocks providers reject.

use serde_json::{Value, json};

#[derive(Debug, Clone, Copy, Default)]
pub struct FilterOptions {
    pub preserve_cache_control: bool,
    pub strict_reasoning_removing: bool,
    pub flatten_content: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilterError {
    NoMessages,
    InvalidToolChoice,
}

const VALID_CONTENT_TYPES: &[&str] = &[
    "text",
    "image_url",
    "image",
    "input_audio",
    "audio_url",
    "file",
];

/// Filters an OpenAI-compatible request in place. Returns error for empty message history.
pub fn filter_openai_format(body: &mut Value, options: FilterOptions) -> Result<bool, FilterError> {
    let mut changed = false;
    if let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) {
        changed |= filter_messages(messages, options);
        changed |= prune_empty_messages(messages);
        if messages.is_empty() {
            return Err(FilterError::NoMessages);
        }
    }
    changed |= normalize_tools(body, options);
    changed |= normalize_tool_choice(body);
    if options.preserve_cache_control {
        changed |= cap_cache_control(body);
    }
    Ok(changed)
}

fn filter_messages(messages: &mut Vec<Value>, options: FilterOptions) -> bool {
    let original = messages.clone();
    for message in messages.iter_mut().filter_map(Value::as_object_mut) {
        let role = message
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        if role == "assistant" && options.strict_reasoning_removing {
            for key in ["reasoning_content", "reasoning", "reasoning_details"] {
                message.remove(key);
            }
        } else if role == "assistant"
            && message.get("reasoning").is_some_and(Value::is_string)
            && message.contains_key("reasoning_content")
        {
            message.remove("reasoning");
        }
        if role == "developer" {
            message.insert("role".into(), json!("system"));
        }
        let role = message
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        if role == "tool" {
            if options.flatten_content
                && let Some(Value::Array(parts)) = message.get("content")
            {
                message.insert("content".into(), json!(flatten_parts(parts)));
            }
            continue;
        }
        if role == "assistant" && message.contains_key("tool_calls") && options.flatten_content {
            if let Some(Value::Array(parts)) = message.get("content") {
                message.insert("content".into(), json!(flatten_parts(parts)));
            }
            continue;
        }
        let Some(content) = message.get_mut("content") else {
            continue;
        };
        let Some(parts) = content.as_array_mut() else {
            continue;
        };
        if options.flatten_content {
            *content = json!(flatten_parts(parts));
            continue;
        }
        let mut filtered = Vec::with_capacity(parts.len());
        for mut part in std::mem::take(parts) {
            let Some(block) = part.as_object_mut() else {
                continue;
            };
            let typ = block
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if matches!(typ, "thinking" | "redacted_thinking" | "tool_use")
                || !VALID_CONTENT_TYPES.contains(&typ) && typ != "tool_result"
            {
                continue;
            }
            block.remove("signature");
            if !options.preserve_cache_control {
                block.remove("cache_control");
            }
            filtered.push(part);
        }
        if filtered.is_empty() {
            filtered.push(json!({"type":"text","text":""}));
        }
        *parts = filtered;
    }
    *messages != original
}

fn flatten_parts(parts: &[Value]) -> String {
    parts
        .iter()
        .filter(|part| part.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|part| part.get("text").and_then(Value::as_str))
        .collect::<String>()
}

fn prune_empty_messages(messages: &mut Vec<Value>) -> bool {
    let before = messages.len();
    messages.retain(|message| {
        let Some(object) = message.as_object() else {
            return true;
        };
        let role = object
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if role == "tool" || role == "assistant" && object.contains_key("tool_calls") {
            return true;
        }
        match object.get("content") {
            Some(Value::String(text)) => !text.trim().is_empty(),
            Some(Value::Array(parts)) => parts.iter().any(|part| {
                part.get("type")
                    .and_then(Value::as_str)
                    .is_some_and(|kind| kind != "text")
                    || part.get("type").and_then(Value::as_str) == Some("text")
                        && part
                            .get("text")
                            .and_then(Value::as_str)
                            .is_some_and(|text| !text.trim().is_empty())
            }),
            None | Some(Value::Null) => false,
            Some(_) => true,
        }
    });
    messages.len() != before
}

fn normalize_tools(body: &mut Value, options: FilterOptions) -> bool {
    let Some(tools) = body.get("tools").and_then(Value::as_array) else {
        return false;
    };
    if tools.is_empty() {
        body.as_object_mut().map(|object| object.remove("tools"));
        return true;
    }
    let original = tools.clone();
    let mut normalized = Vec::with_capacity(tools.len());
    for tool in tools {
        if tool.get("type").and_then(Value::as_str) == Some("function")
            && tool.get("function").is_some()
        {
            let mut tool = tool.clone();
            if let Some(function) = tool.get_mut("function").and_then(Value::as_object_mut)
                && function.get("description").and_then(Value::as_str) == Some("")
            {
                function.remove("description");
            }
            if !options.preserve_cache_control {
                tool.as_object_mut()
                    .map(|object| object.remove("cache_control"));
            }
            normalized.push(tool);
        } else if tool
            .get("name")
            .and_then(Value::as_str)
            .is_some_and(|name| !name.is_empty())
        {
            if tool.get("input_schema").is_none() && tool.get("description").is_none() {
                normalized.push(tool.clone());
                continue;
            }
            let mut function = json!({"name":tool.get("name"),"parameters":tool.get("input_schema").cloned().unwrap_or_else(|| json!({"type":"object","properties":{}}))});
            for key in ["description", "strict"] {
                if let Some(value) = tool
                    .get(key)
                    .filter(|value| key != "description" || value.as_str() != Some(""))
                {
                    function[key] = value.clone();
                }
            }
            if options.preserve_cache_control
                && let Some(cache) = tool.get("cache_control")
            {
                function["cache_control"] = cache.clone();
            }
            normalized.push(json!({"type":"function","function":function}));
        } else if let Some(declarations) =
            tool.get("functionDeclarations").and_then(Value::as_array)
        {
            for declaration in declarations {
                let mut function = json!({"name":declaration.get("name"),"parameters":declaration.get("parameters").cloned().unwrap_or_else(|| json!({"type":"object","properties":{}}))});
                if let Some(description) = declaration
                    .get("description")
                    .filter(|description| description.as_str() != Some(""))
                {
                    function["description"] = description.clone();
                }
                normalized.push(json!({"type":"function","function":function}));
            }
        } else {
            normalized.push(tool.clone());
        }
    }
    let changed = normalized != original;
    if changed {
        body["tools"] = Value::Array(normalized);
    }
    changed
}

fn normalize_tool_choice(body: &mut Value) -> bool {
    let Some(choice) = body.get("tool_choice").and_then(Value::as_object) else {
        return false;
    };
    let Some(kind) = choice.get("type").and_then(Value::as_str) else {
        return false;
    };
    match kind {
        "auto" => {
            body["tool_choice"] = json!("auto");
            true
        }
        "any" => {
            body["tool_choice"] = json!("required");
            true
        }
        "none" => {
            body["tool_choice"] = json!("none");
            true
        }
        "tool" | "function" if choice.get("function").and_then(Value::as_object).is_none() => {
            let name = choice.get("name").cloned().or_else(|| {
                choice
                    .get("function")
                    .and_then(|function| function.get("name"))
                    .cloned()
            });
            if let Some(name) = name.filter(|name| !name.as_str().unwrap_or_default().is_empty()) {
                body["tool_choice"] = json!({"type":"function","function":{"name":name}});
                true
            } else {
                false
            }
        }
        _ => false,
    }
}

fn cap_cache_control(body: &mut Value) -> bool {
    let mut paths = Vec::new();
    if let Some(system) = body.get("system").and_then(Value::as_array) {
        paths.extend(
            system
                .iter()
                .enumerate()
                .filter(|(_, block)| block.get("cache_control").is_some())
                .map(|(i, _)| format!("/system/{i}")),
        );
    }
    if let Some(tools) = body.get("tools").and_then(Value::as_array) {
        for (i, tool) in tools.iter().enumerate() {
            if tool.get("cache_control").is_some() {
                paths.push(format!("/tools/{i}"));
            }
            if tool.pointer("/function/cache_control").is_some() {
                paths.push(format!("/tools/{i}/function"));
            }
        }
    }
    if let Some(messages) = body.get("messages").and_then(Value::as_array) {
        for (i, message) in messages.iter().enumerate() {
            if message
                .get("content")
                .and_then(Value::as_object)
                .is_some_and(|content| content.get("cache_control").is_some())
            {
                paths.push(format!("/messages/{i}/content"));
            }
            if message.get("cache_control").is_some() {
                paths.push(format!("/messages/{i}"));
            }
            if let Some(content) = message.get("content").and_then(Value::as_array) {
                paths.extend(
                    content
                        .iter()
                        .enumerate()
                        .filter(|(_, block)| block.get("cache_control").is_some())
                        .map(|(j, _)| format!("/messages/{i}/content/{j}")),
                );
            }
        }
    }
    let excess = paths.len().saturating_sub(4);
    for path in paths.into_iter().take(excess) {
        if let Some(object) = body.pointer_mut(&path).and_then(Value::as_object_mut) {
            object.remove("cache_control");
        }
    }
    excess > 0
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn drops_reasoning_and_empty_messages_but_keeps_tool_calls() {
        let mut body = json!({"messages":[{"role":"user","content":[{"type":"thinking","thinking":"x"}]},{"role":"assistant","reasoning_content":"r","content":[{"type":"text","text":""}],"tool_calls":[{"id":"c"}]}]});
        assert!(filter_openai_format(&mut body, FilterOptions::default()).is_ok());
        assert_eq!(body["messages"].as_array().map(Vec::len), Some(1));
        assert_eq!(body["messages"][0]["reasoning_content"], "r");
    }
    #[test]
    fn converts_claude_tools_and_caps_cache_breakpoints() {
        let mut body = json!({"tools":[{"name":"read","input_schema":{"type":"object"},"cache_control":{}},{"name":"write","input_schema":{"type":"object"},"cache_control":{}},{"name":"edit","input_schema":{"type":"object"},"cache_control":{}},{"name":"list","input_schema":{"type":"object"},"cache_control":{}},{"name":"find","input_schema":{"type":"object"},"cache_control":{}}],"tool_choice":{"type":"any"}});
        filter_openai_format(
            &mut body,
            FilterOptions {
                preserve_cache_control: true,
                ..FilterOptions::default()
            },
        )
        .unwrap_or(false);
        assert_eq!(body.to_string().matches("cache_control").count(), 4);
        assert_eq!(body["tool_choice"], "required");
        assert_eq!(body["tools"][0]["type"], "function");
    }
}
