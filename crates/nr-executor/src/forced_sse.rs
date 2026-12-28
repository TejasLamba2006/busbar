//! Go `sseToClaudeJSON` (`handlers/chat/forward_response.go`): aggregates OpenAI SSE chunks into
//! one `chat.completion` for an upstream that ignored `stream:false`.

use serde_json::{Map, Value, json};

/// Folds the event stream into one completion. A stream error frame survives as a bare error
/// envelope so the caller rejects it instead of reading an empty answer. `None` when the stream
/// carried no chunk at all.
pub(crate) fn sse_to_chat_json(raw: &[u8]) -> Option<Value> {
    let mut chunks: Vec<Value> = Vec::new();
    let mut stream_error: Option<Value> = None;
    for line in String::from_utf8_lossy(raw).split('\n') {
        let Some(payload) = line.trim().strip_prefix("data:") else {
            continue;
        };
        let payload = payload.trim();
        if payload.is_empty() || payload == "[DONE]" {
            continue;
        }
        let Ok(Value::Object(chunk)) = serde_json::from_str::<Value>(payload) else {
            continue;
        };
        if let Some(error) = chunk.get("error") {
            stream_error = error.is_object().then(|| error.clone());
            continue;
        }
        chunks.push(Value::Object(chunk));
    }
    if let Some(error) = stream_error {
        return Some(json!({"error": error}));
    }
    let first = chunks.first()?;
    let (mut content, mut reasoning) = (String::new(), String::new());
    let mut calls: Vec<(i64, Map<String, Value>)> = Vec::new();
    let mut finish = "stop".to_owned();
    let mut usage = Value::Null;
    for chunk in &chunks {
        if let Some(value) = chunk.get("usage").filter(|usage| !usage.is_null()) {
            usage = value.clone();
        }
        let Some(choice) = chunk
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|choices| choices.first())
        else {
            continue;
        };
        let delta = choice.get("delta").unwrap_or(&Value::Null);
        if let Some(text) = delta.get("content").and_then(Value::as_str) {
            content.push_str(text);
        }
        if let Some(text) = delta.get("reasoning_content").and_then(Value::as_str) {
            reasoning.push_str(text);
        }
        // Only a non-blank reason latches: a trailing usage-only or keep-alive frame carrying
        // "", whitespace or null must not mask the terminal reason an earlier chunk reported.
        if let Some(reason) = choice
            .get("finish_reason")
            .and_then(Value::as_str)
            .filter(|reason| !reason.trim().is_empty())
        {
            finish = reason.to_owned();
        }
        for call in delta
            .get("tool_calls")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let index = call.get("index").and_then(Value::as_f64).unwrap_or(0.0) as i64;
            let found = calls.iter().position(|(existing, _)| *existing == index);
            let at = match found {
                Some(at) => at,
                None => {
                    let entry = json!({"id": "", "type": "function", "function": {"name": "", "arguments": ""}});
                    calls.push((index, entry.as_object().cloned().unwrap_or_default()));
                    calls.len() - 1
                }
            };
            let entry = &mut calls[at].1;
            if let Some(id) = call.get("id").and_then(Value::as_str).filter(|id| !id.is_empty()) {
                entry.insert("id".into(), json!(id));
            }
            let Some(function) = call.get("function").and_then(Value::as_object) else {
                continue;
            };
            let Some(Value::Object(held)) = entry.get_mut("function") else {
                continue;
            };
            for key in ["name", "arguments"] {
                if let Some(piece) = function
                    .get(key)
                    .and_then(Value::as_str)
                    .filter(|piece| !piece.is_empty())
                {
                    let existing = held.get(key).and_then(Value::as_str).unwrap_or_default();
                    let joined = format!("{existing}{piece}");
                    held.insert(key.into(), json!(joined));
                }
            }
        }
    }
    let has_calls = !calls.is_empty();
    let mut message = json!({"role": "assistant"});
    message["content"] = match (content.is_empty(), has_calls) {
        (true, true) => Value::Null,
        _ => json!(content),
    };
    if has_calls {
        message["tool_calls"] = Value::Array(
            calls
                .into_iter()
                .map(|(_, call)| Value::Object(call))
                .collect(),
        );
    }
    if !reasoning.is_empty() {
        message["reasoning_content"] = json!(reasoning);
    }
    if usage.is_null() {
        usage = json!({"prompt_tokens": 0, "completion_tokens": content.len() / 4});
    }
    let text = |key: &str, default: &str| {
        first
            .get(key)
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .unwrap_or(default)
            .to_owned()
    };
    Some(json!({
        "id": text("id", "chatcmpl-0"),
        "object": "chat.completion",
        "created": first.get("created").and_then(Value::as_f64).unwrap_or(0.0) as i64,
        "model": text("model", "gpt-4o"),
        "choices": [{"index": 0, "message": message, "finish_reason": finish}],
        "usage": usage,
    }))
}
