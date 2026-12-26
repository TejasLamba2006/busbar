//! Tail repair and content cleanup for Claude Messages conversations.

use serde_json::{Value, json};

pub const TRAILING_USER_PLACEHOLDER: &str = "Continue.";

/// Detects a deliberate assistant prefill in the original request format.
pub fn intentional_prefill(body: &Value) -> bool {
    ["messages", "contents", "input"]
        .iter()
        .find_map(|key| {
            body.get(key)
                .and_then(Value::as_array)
                .and_then(|items| items.last())
        })
        .and_then(|item| item.get("role").or_else(|| item.get("type")))
        .and_then(Value::as_str)
        .is_some_and(|role| matches!(role.trim(), "assistant" | "model"))
}

/// Restores a user turn after assistant tail unless client explicitly requested prefill.
pub fn ensure_trailing_user_turn(body: &Value, prefill: bool) -> Value {
    if prefill {
        return body.clone();
    }
    let Some(messages) = body.get("messages").and_then(Value::as_array) else {
        return body.clone();
    };
    let Some(tail) = messages.last() else {
        return body.clone();
    };
    let role = tail.get("role").and_then(Value::as_str).unwrap_or_default();
    let empty_user = role == "user"
        && tail.get("content").is_none_or(|content| match content {
            Value::String(text) => text.trim().is_empty(),
            Value::Array(blocks) => blocks.is_empty(),
            Value::Null => true,
            _ => false,
        });
    if role != "assistant" && !empty_user {
        return body.clone();
    }
    let mut result = body.clone();
    let placeholder = json!([{"type":"text","text":TRAILING_USER_PLACEHOLDER}]);
    if empty_user {
        if let Some(tail) = result["messages"]
            .as_array_mut()
            .and_then(|items| items.last_mut())
        {
            tail["content"] = placeholder;
        }
    } else if let Some(messages) = result["messages"].as_array_mut() {
        messages.push(json!({"role":"user","content":placeholder}));
    }
    result
}

/// Drops messages and blocks known to be empty, retaining unknown and tool-pair blocks.
pub fn drop_non_contentful_messages(messages: &[Value], prefill: bool) -> Vec<Value> {
    let mut source = messages.to_vec();
    normalize_final_assistant_whitespace(&mut source);
    let mut result = Vec::with_capacity(source.len());
    for (index, raw) in source.iter().enumerate() {
        let Some(mut message) = raw.as_object().cloned() else {
            result.push(raw.clone());
            continue;
        };
        if let Some(Value::Array(blocks)) = message.get_mut("content") {
            blocks.retain(crate::claude::blocks::is_contentful_block);
        }
        let contentful = message
            .get("content")
            .is_some_and(crate::claude::blocks::is_contentful_content);
        let is_nonfinal_user =
            index + 1 < source.len() && message.get("role").and_then(Value::as_str) == Some("user");
        if contentful || is_nonfinal_user {
            result.push(Value::Object(message));
        }
    }
    if !prefill
        && let Some(tail) = result.last_mut()
        && tail.get("role").and_then(Value::as_str) == Some("assistant")
    {
        result.push(
            json!({"role":"user","content":[{"type":"text","text":TRAILING_USER_PLACEHOLDER}]}),
        );
    }
    if !prefill
        && let Some(tail) = result.last_mut()
        && tail.get("role").and_then(Value::as_str) == Some("user")
        && tail
            .get("content")
            .and_then(Value::as_array)
            .is_some_and(Vec::is_empty)
    {
        tail["content"] = json!([{"type":"text","text":TRAILING_USER_PLACEHOLDER}]);
    }
    result
}

pub(crate) fn normalize_final_assistant_whitespace(messages: &mut [Value]) {
    let Some(tail) = messages.last_mut() else {
        return;
    };
    if tail.get("role").and_then(Value::as_str) != Some("assistant") {
        return;
    }
    match tail.get_mut("content") {
        Some(Value::String(text)) => *text = text.trim_end().to_owned(),
        Some(Value::Array(blocks)) => {
            while blocks.last().is_some_and(|block| {
                block.get("type").and_then(Value::as_str) == Some("text")
                    && block
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .trim()
                        .is_empty()
            }) {
                blocks.pop();
            }
            if let Some(block) = blocks.last_mut()
                && block.get("type").and_then(Value::as_str) == Some("text")
                && let Some(text) = block.get("text").and_then(Value::as_str)
            {
                block["text"] = json!(text.trim_end());
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_client_prefill_and_repairs_empty_user_tail() {
        let assistant = json!({"messages":[{"role":"assistant","content":"draft"}]});
        assert_eq!(ensure_trailing_user_turn(&assistant, true), assistant);
        let empty = json!({"messages":[{"role":"user","content":[]}]});
        assert_eq!(
            ensure_trailing_user_turn(&empty, false)["messages"][0]["content"][0]["text"],
            TRAILING_USER_PLACEHOLDER
        );
    }

    #[test]
    fn prefill_detection_uses_source_format_tail() {
        assert!(intentional_prefill(&json!({"contents":[{"role":"model"}]})));
        assert!(!intentional_prefill(
            &json!({"input":[{"type":"function_call_output"}]})
        ));
    }
}
