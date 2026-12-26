//! Folding unsupported mid-history system turns into adjacent user content.

use serde_json::{Value, json};

/// Moves unsupported system turns into neighboring user content or top-level system prompt.
pub fn lift_mid_array_system_turns(body: &mut Value, model: &str, provider: &str) -> bool {
    let keep = provider == "claude" && should_use_mid_conversation_system(body, model);
    if keep {
        return false;
    }
    let Some(messages) = body.get("messages").and_then(Value::as_array).cloned() else {
        return false;
    };
    let mut kept: Vec<Value> = Vec::with_capacity(messages.len());
    let mut pending: Vec<String> = Vec::new();
    let mut moved = Vec::new();
    let mut changed = false;
    for (index, message) in messages.iter().enumerate() {
        let role = message
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if role != "system" || index == 0 {
            if !pending.is_empty() {
                if role == "user" {
                    let mut user = message.clone();
                    append_reminders(&mut user, &pending);
                    kept.push(user);
                } else {
                    moved.append(&mut pending);
                    kept.push(message.clone());
                }
                pending.clear();
            } else {
                kept.push(message.clone());
            }
            continue;
        }
        if message.get("output_config").is_some() {
            kept.push(message.clone());
            continue;
        }
        changed = true;
        let text = plain_text(message.get("content"));
        if text.trim().is_empty() {
            continue;
        }
        if kept
            .last()
            .is_some_and(|previous| previous.get("role").and_then(Value::as_str) == Some("user"))
        {
            if let Some(previous) = kept.last_mut() {
                append_reminder(previous, &text);
            }
        } else if messages[index + 1..]
            .iter()
            .any(|next| next.get("role").and_then(Value::as_str) == Some("user"))
        {
            pending.push(text);
        } else {
            moved.push(text);
        }
    }
    moved.append(&mut pending);
    if !changed || kept.is_empty() {
        return false;
    }
    if !moved.is_empty() {
        append_system_text(body, &moved.join("\n\n"));
    }
    body["messages"] = Value::Array(kept);
    true
}

/// Checks all conditions required by Anthropic's mid-history-system beta.
pub fn should_use_mid_conversation_system(body: &Value, model: &str) -> bool {
    let has_system = body.get("system").is_some_and(|system| match system {
        Value::String(text) => !text.trim().is_empty(),
        Value::Array(blocks) => !blocks.is_empty(),
        _ => false,
    });
    let has_tools = body
        .get("tools")
        .and_then(Value::as_array)
        .is_some_and(|tools| !tools.is_empty());
    let Some(messages) = body.get("messages").and_then(Value::as_array) else {
        return false;
    };
    let Some(first_system) = messages
        .iter()
        .position(|message| message.get("role").and_then(Value::as_str) == Some("system"))
    else {
        return false;
    };
    let capable = [
        "claude-opus",
        "claude-fable",
        "claude-sonnet-5-5",
        "claude-haiku-5-5",
    ]
    .iter()
    .any(|prefix| model.to_ascii_lowercase().starts_with(prefix));
    first_system > 0
        && has_system
        && has_tools
        && capable
        && messages[..first_system]
            .iter()
            .any(|message| message.get("role").and_then(Value::as_str) == Some("user"))
}

fn plain_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(blocks)) => blocks
            .iter()
            .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|block| block.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n\n"),
        Some(Value::Object(block)) if block.get("type").and_then(Value::as_str) == Some("text") => {
            block
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        }
        _ => String::new(),
    }
}

fn append_reminders(message: &mut Value, texts: &[String]) {
    for text in texts {
        append_reminder(message, text);
    }
}

fn append_reminder(message: &mut Value, text: &str) {
    let reminder = format!("<system-reminder>\n{text}\n</system-reminder>");
    match message.get_mut("content") {
        Some(Value::String(content)) => {
            let mut blocks = Vec::with_capacity(2);
            if !content.is_empty() {
                blocks.push(json!({"type":"text","text":std::mem::take(content)}));
            }
            blocks.push(json!({"type":"text","text":reminder}));
            message["content"] = Value::Array(blocks);
        }
        Some(Value::Array(blocks)) => blocks.push(json!({"type":"text","text":reminder})),
        Some(Value::Object(block)) => {
            let first = Value::Object(std::mem::take(block));
            message["content"] = json!([first,{"type":"text","text":reminder}]);
        }
        _ => message["content"] = json!([{"type":"text","text":reminder}]),
    }
}

fn append_system_text(body: &mut Value, text: &str) {
    match body.get_mut("system") {
        Some(Value::String(system)) if system.trim().is_empty() => *system = text.to_owned(),
        Some(Value::String(system)) => {
            system.push_str("\n\n");
            system.push_str(text);
        }
        Some(Value::Array(blocks)) => blocks.push(json!({"type":"text","text":text})),
        _ => body["system"] = json!(text),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsupported_middle_system_falls_back_to_top_level_prompt() {
        let request = json!({"system":"base","tools":[{"name":"read"}],"messages":[{"role":"user","content":"ask"},{"role":"system","content":"remind"}]});
        assert!(should_use_mid_conversation_system(
            &request,
            "claude-opus-5-5"
        ));
        assert!(!should_use_mid_conversation_system(
            &request,
            "claude-3-5-haiku"
        ));
        let mut request = request;
        assert!(lift_mid_array_system_turns(
            &mut request,
            "claude-opus-5-5",
            ""
        ));
        assert_eq!(request["system"], "base");
        assert_eq!(request["messages"].as_array().map(Vec::len), Some(1));
        assert!(
            request["messages"][0]["content"]
                .to_string()
                .contains("remind")
        );
    }
}
