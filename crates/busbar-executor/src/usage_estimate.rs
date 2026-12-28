use busbar_core::Usage;
use serde_json::Value;

pub(crate) fn from_body_and_content(body: &Value, content: &str) -> Usage {
    fill_missing_lengths(body, content.len(), Usage::default())
}

pub(crate) fn fill_missing_lengths(body: &Value, content_len: usize, mut usage: Usage) -> Usage {
    let body_chars = request_chars(body);
    let prompt_tokens = body_chars / 4;
    let completion_tokens = content_len / 4;
    if usage.prompt_tokens == 0 {
        usage.prompt_tokens = prompt_tokens.max(usize::from(body_chars > 0)) as u64;
    }
    if usage.completion_tokens == 0 {
        usage.completion_tokens = completion_tokens.max(usize::from(content_len > 0)) as u64;
    }
    usage
}

fn request_chars(body: &Value) -> usize {
    let mut count = 0;
    if let Some(system) = body.get("system") {
        count += value_chars(system);
    }
    if let Some(messages) = body.get("messages").and_then(Value::as_array) {
        for message in messages {
            count += message_content_chars(message.get("content").unwrap_or(&Value::Null));
        }
    }
    if let Some(tools) = body.get("tools").and_then(Value::as_array) {
        count += tools.iter().map(value_chars).sum::<usize>();
    }
    if count == 0 {
        count = serde_json::to_vec(body).map_or(0, |bytes| bytes.len());
    }
    count
}

fn message_content_chars(value: &Value) -> usize {
    match value {
        Value::String(text) => text.len(),
        Value::Array(items) => items.iter().map(|item| match item.get("type").and_then(Value::as_str) {
            Some("text") => item.get("text").map(value_chars).unwrap_or_default(),
            Some("tool_use") => item.get("name").map(value_chars).unwrap_or_default() + item.get("input").map(value_chars).unwrap_or_default(),
            Some("tool_result") => item.get("content").map(value_chars).unwrap_or_default(),
            Some("thinking") => item.get("thinking").map(value_chars).unwrap_or_default(),
            _ => value_chars(item),
        }).sum(),
        other => value_chars(other),
    }
}

fn value_chars(value: &Value) -> usize {
    match value {
        Value::Null => 0,
        Value::Bool(value) => value.to_string().len(),
        Value::Number(value) => value.to_string().len(),
        Value::String(value) => value.len(),
        Value::Array(values) => values.iter().map(value_chars).sum(),
        Value::Object(values) => values.iter().map(|(key, value)| key.len() + value_chars(value)).sum(),
    }
}
