//! Kiro message content helpers (Go `translator/kiro_content.go`).

use serde_json::{Map, Value, json};

pub(crate) fn new_uuid() -> String {
    uuid::Uuid::new_v4().to_string()
}

pub(crate) fn image_block(media_type: &str, data: &str) -> Value {
    let format = media_type
        .split_once('/')
        .map_or(media_type, |(_, rest)| rest);
    json!({"format": format, "source": {"bytes": data}})
}

fn image_from_data_uri(uri: &str) -> Option<Value> {
    let (media, data) = uri.strip_prefix("data:")?.split_once(',')?;
    let media = media.split(';').next().unwrap_or_default();
    Some(image_block(
        if media.is_empty() { "image/png" } else { media },
        data,
    ))
}

fn tool_result(id: &str, is_error: bool, content: &str) -> Value {
    let status = if is_error { "error" } else { "success" };
    json!({"toolUseId": id, "status": status, "content": [{"text": content}]})
}

/// Flattens one user/tool message into text, Kiro image blocks and tool results.
pub(crate) fn user_content(msg: &Map<String, Value>) -> (String, Vec<Value>, Vec<Value>) {
    let (mut texts, mut images, mut results) = (Vec::<String>::new(), Vec::new(), Vec::new());
    match msg.get("content") {
        Some(Value::String(content)) => {
            if let Some(id) = msg.get("tool_call_id").filter(|id| !id.is_null()) {
                let id = id.as_str().map_or_else(|| id.to_string(), str::to_owned);
                let is_error = msg
                    .get("is_error")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if !id.is_empty() {
                    results.push(tool_result(&id, is_error, content));
                }
                return (String::new(), images, results);
            }
            return (content.clone(), images, results);
        }
        Some(Value::Array(blocks)) => {
            for block in blocks.iter().filter_map(Value::as_object) {
                match block
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                {
                    "text" => {
                        texts.extend(block.get("text").and_then(Value::as_str).map(str::to_owned))
                    }
                    "image_url" => {
                        let url = block
                            .get("image_url")
                            .and_then(|i| i.get("url"))
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        if let Some(image) = image_from_data_uri(url) {
                            images.push(image);
                        } else if !url.is_empty() {
                            texts.push(format!("[Image: {url}]"));
                        }
                    }
                    // Claude shape: source.type=base64, source.media_type, source.data.
                    "image" => {
                        let Some(source) = block.get("source").and_then(Value::as_object) else {
                            continue;
                        };
                        if source.get("type").and_then(Value::as_str) != Some("base64") {
                            continue;
                        }
                        let data = source
                            .get("data")
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        let media = source
                            .get("media_type")
                            .and_then(Value::as_str)
                            .filter(|m| !m.is_empty())
                            .unwrap_or("image/png");
                        if !data.is_empty() {
                            images.push(image_block(media, data));
                        }
                    }
                    "tool_result" => {
                        let text = match block.get("content") {
                            Some(Value::String(inner)) => inner.clone(),
                            Some(Value::Array(inner)) => inner
                                .iter()
                                .filter_map(|item| item.get("text").and_then(Value::as_str))
                                .collect(),
                            _ => String::new(),
                        };
                        let is_error = block
                            .get("is_error")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        let id = block
                            .get("tool_use_id")
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        if !id.is_empty() {
                            results.push(tool_result(id, is_error, &text));
                        }
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
    (texts.join("\n"), images, results)
}

pub(crate) fn assistant_text(msg: &Map<String, Value>) -> String {
    match msg.get("content") {
        Some(Value::String(content)) => content.trim().to_owned(),
        Some(Value::Array(blocks)) => blocks
            .iter()
            .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|b| b.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n")
            .trim()
            .to_owned(),
        _ => String::new(),
    }
}

/// Normalizes OpenAI `tool_calls` (and Claude `tool_use` blocks) into Kiro `toolUses`.
pub(crate) fn assistant_tool_uses(msg: &Map<String, Value>) -> Vec<Value> {
    let mut out = Vec::new();
    let mut add = |id: &str, name: &str, input: Option<&Value>| {
        if name.is_empty() {
            return;
        }
        let id = if id.is_empty() {
            new_uuid()
        } else {
            id.to_owned()
        };
        let input = input
            .filter(|v| !v.is_null())
            .cloned()
            .unwrap_or_else(|| json!({}));
        out.push(json!({"toolUseId": id, "name": name, "input": input}));
    };
    for call in msg
        .get("tool_calls")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(function) = call.get("function").filter(|f| f.is_object()) else {
            continue;
        };
        let id = call.get("id").and_then(Value::as_str).unwrap_or_default();
        let name = function
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        add(
            id,
            name,
            parse_tool_input(function.get("arguments")).as_ref(),
        );
    }
    for block in msg
        .get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if block.get("type").and_then(Value::as_str) != Some("tool_use") {
            continue;
        }
        let id = block.get("id").and_then(Value::as_str).unwrap_or_default();
        let name = block
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        add(id, name, block.get("input"));
    }
    out
}

/// Decodes a JSON-encoded arguments string, tolerating the malformed payloads real clients emit.
fn parse_tool_input(raw: Option<&Value>) -> Option<Value> {
    match raw {
        Some(Value::String(text)) => Some(serde_json::from_str(text).unwrap_or_else(|_| json!({}))),
        Some(Value::Null) | None => Some(json!({})),
        Some(other) => Some(other.clone()),
    }
}

/// Folds adjacent user turns into one; Kiro requires strict user/assistant
/// alternation. Tool results, tools and images are carried over.
pub(crate) fn merge_consecutive_users(history: Vec<Value>) -> Vec<Value> {
    let mut merged: Vec<Value> = Vec::with_capacity(history.len());
    for mut turn in history {
        let both_user = turn.get("userInputMessage").is_some_and(Value::is_object)
            && merged
                .last()
                .is_some_and(|prev| prev.get("userInputMessage").is_some_and(Value::is_object));
        if !both_user {
            merged.push(turn);
            continue;
        }
        let Some(Value::Object(current)) = turn.get_mut("userInputMessage").map(Value::take) else {
            continue;
        };
        let Some(Value::Object(previous)) = merged
            .last_mut()
            .and_then(|p| p.get_mut("userInputMessage"))
        else {
            continue;
        };
        let text = |m: &Map<String, Value>| {
            m.get("content")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let content = format!("{}\n\n{}", text(previous), text(&current));
        previous.insert("content".into(), Value::String(content));

        if let Some(cur_ctx) = current
            .get("userInputMessageContext")
            .filter(|c| c.is_object())
        {
            if let Some(Value::Object(prev_ctx)) = previous.get_mut("userInputMessageContext") {
                for key in ["toolResults", "tools"] {
                    let extra = cur_ctx
                        .get(key)
                        .and_then(Value::as_array)
                        .filter(|a| !a.is_empty());
                    let Some(extra) = extra else { continue };
                    match prev_ctx.entry(key).or_insert_with(|| json!([])) {
                        Value::Array(existing) => existing.extend(extra.iter().cloned()),
                        slot => *slot = Value::Array(extra.clone()),
                    }
                }
            } else {
                previous.insert("userInputMessageContext".into(), cur_ctx.clone());
            }
        }
        if let Some(images) = current
            .get("images")
            .and_then(Value::as_array)
            .filter(|a| !a.is_empty())
        {
            match previous.entry("images").or_insert_with(|| json!([])) {
                Value::Array(existing) => existing.extend(images.iter().cloned()),
                slot => *slot = Value::Array(images.clone()),
            }
        }
    }
    merged
}
