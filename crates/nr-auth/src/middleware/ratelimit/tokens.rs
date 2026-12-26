//! Prompt-size estimate used to reserve TPM before the real usage is known.

use serde_json::{Map, Value};

/// ~4 bytes per token over the prompt-bearing fields; unparseable bodies count whole.
pub fn estimate_prompt_tokens(body: &[u8]) -> i64 {
    if body.is_empty() {
        return 0;
    }
    let whole = (body.len() as i64 + 3) / 4;
    match serde_json::from_slice::<Map<String, Value>>(body) {
        Ok(payload) => match estimate_prompt_tokens_from_map(&payload) {
            0 => whole,
            tokens => tokens,
        },
        Err(_) => whole,
    }
}

pub fn estimate_prompt_tokens_from_map(payload: &Map<String, Value>) -> i64 {
    let mut chars: usize = ["messages", "system", "tools", "input", "contents"]
        .iter()
        .filter_map(|key| payload.get(*key))
        .map(value_chars)
        .sum();
    if chars == 0
        && let Some(prompt) = payload.get("prompt")
    {
        chars += value_chars(prompt);
    }
    if chars == 0 {
        return 0;
    }
    chars.div_ceil(4).max(1) as i64
}

fn value_chars(value: &Value) -> usize {
    match value {
        Value::String(text) => text.len(),
        Value::Number(_) | Value::Bool(_) | Value::Null => 4,
        Value::Array(items) => items.iter().map(value_chars).sum(),
        Value::Object(map) => map
            .iter()
            .map(|(key, item)| key.len() + value_chars(item))
            .sum(),
    }
}
