use crate::combo::capacity::model_capabilities;
use crate::combo::routing::{
    ModelCapabilities, RequiredCapabilities, capacity_adapter_models, reorder_by_capabilities,
};
use serde_json::Value;
use std::collections::HashMap;

/// Capabilities a request needs (Go `DetectRequiredCapabilitiesMap`).
///
/// Modalities are scanned only on the current user turn, the trailing run after
/// the last assistant/model entry; `tools` is request-wide.
pub fn required_capabilities(body: &Value) -> RequiredCapabilities {
    let mut required = RequiredCapabilities::default();
    for message in trailing_user_items(body.get("messages")) {
        scan_message(message, &mut required);
    }
    for item in trailing_user_items(body.get("input")) {
        scan_content_blocks(item.get("content"), &mut required);
    }
    let contents = body
        .get("contents")
        .filter(|c| c.as_array().is_some_and(|a| !a.is_empty()))
        .or_else(|| body.pointer("/request/contents"));
    for content in trailing_user_items(contents) {
        scan_content_blocks(content.get("parts"), &mut required);
    }
    required.tools = body
        .get("tools")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
        .any(|tool| {
            tool.get("type").and_then(Value::as_str) == Some("function")
                || ["function", "functionDeclarations", "name", "input_schema"]
                    .iter()
                    .any(|key| tool.get(*key).is_some_and(|v| !v.is_null()))
        });
    required
}

/// The conversation array a request carries: `messages`, `input`, `contents` or
/// `request.contents`, with the key it was found under.
pub fn history_array(body: &Value) -> Option<(&'static str, &Vec<Value>)> {
    for key in ["messages", "input", "contents"] {
        if let Some(items) = body.get(key).and_then(Value::as_array) {
            return Some((key, items));
        }
    }
    body.pointer("/request/contents")
        .and_then(Value::as_array)
        .map(|items| ("contents", items))
}

/// Media requirements of the WHOLE conversation (the history-wide counterpart of
/// [`required_capabilities`]' trailing-only scan).
pub fn history_media_capabilities(body: &Value) -> RequiredCapabilities {
    let mut required = RequiredCapabilities::default();
    if let Some((_, items)) = history_array(body) {
        for item in items {
            scan_message(item, &mut required);
            scan_content_blocks(item.get("parts"), &mut required);
        }
    }
    required
}

fn trailing_user_items(items: Option<&Value>) -> &[Value] {
    let Some(list) = items.and_then(Value::as_array) else {
        return &[];
    };
    let start = list
        .iter()
        .rposition(|item| {
            matches!(
                item.get("role").and_then(Value::as_str),
                Some("assistant" | "model")
            )
        })
        .map_or(0, |at| at + 1);
    &list[start..]
}

fn scan_message(message: &Value, required: &mut RequiredCapabilities) {
    let Some(m) = message.as_object() else { return };
    if m.get("images")
        .and_then(Value::as_array)
        .is_some_and(|images| !images.is_empty())
    {
        required.vision = true;
    }
    let non_empty = |key: &str| {
        m.get(key)
            .and_then(Value::as_array)
            .filter(|a| !a.is_empty())
    };
    let attachments = non_empty("experimental_attachments").or_else(|| non_empty("attachments"));
    for attachment in attachments
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
    {
        let text = |key: &str| {
            attachment
                .get(key)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        };
        let mime = text("contentType")
            .or_else(|| text("mediaType"))
            .map(str::to_owned)
            .or_else(|| text("url").map(data_uri_mime).filter(|m| !m.is_empty()));
        match mime {
            Some(mime) => add_by_mime(required, &mime),
            None => {
                let present = |key: &str| attachment.get(key).is_some_and(|v| !v.is_null());
                if present("url") || present("data") {
                    required.vision = true;
                }
            }
        }
    }
    let present = |key: &str| m.get(key).is_some_and(|v| !v.is_null());
    if present("image_url") || present("image") {
        required.vision = true;
    }
    if present("audio_url") || present("audio") {
        required.audio_input = true;
    }
    scan_content_blocks(m.get("content"), required);
    if let Some(text) = m.get("content").and_then(Value::as_str) {
        if text.contains("data:image/") {
            required.vision = true;
        } else if text.contains("data:audio/") {
            required.audio_input = true;
        } else if text.contains("data:application/pdf") {
            required.pdf = true;
        }
    }
}

fn scan_content_blocks(content: Option<&Value>, required: &mut RequiredCapabilities) {
    for block in content.and_then(Value::as_array).into_iter().flatten() {
        scan_content_block(block, required);
    }
}

fn scan_content_block(block: &Value, required: &mut RequiredCapabilities) {
    let Some(b) = block.as_object() else { return };
    match b.get("type").and_then(Value::as_str).unwrap_or_default() {
        "image_url" | "image" | "input_image" => required.vision = true,
        "input_audio" | "audio_url" | "audio" => required.audio_input = true,
        "input_video" | "video_url" | "video" => required.video_input = true,
        "file" | "document" | "input_file" => match file_block_mime(b) {
            Some(mime) => add_by_mime(required, &mime),
            None => required.pdf = true,
        },
        _ => {}
    }
    for key in ["inlineData", "fileData"] {
        if let Some(mime) = b
            .get(key)
            .and_then(|inner| inner.get("mimeType"))
            .and_then(Value::as_str)
        {
            add_by_mime(required, mime);
        }
    }
}

fn file_block_mime(b: &serde_json::Map<String, Value>) -> Option<String> {
    let text = |value: Option<&Value>, key: &str| {
        value
            .and_then(|v| v.get(key))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    if let Some(format) = text(b.get("input_audio"), "format") {
        return Some(format!("audio/{format}"));
    }
    if let Some(data) = text(b.get("file"), "file_data") {
        return Some(data_uri_mime(&data)).filter(|m| !m.is_empty());
    }
    let source = b.get("source");
    if let Some(mime) = text(source, "media_type") {
        return Some(mime);
    }
    text(source, "data")
        .map(|data| data_uri_mime(&data))
        .filter(|m| !m.is_empty())
}

fn add_by_mime(required: &mut RequiredCapabilities, mime: &str) {
    if mime.starts_with("image/") {
        required.vision = true;
    } else if mime == "application/pdf" {
        required.pdf = true;
    } else if mime.starts_with("audio/") {
        required.audio_input = true;
    } else if mime.starts_with("video/") {
        required.video_input = true;
    }
}

/// `data:<mime>;base64,...` -> `<mime>`; empty when not a data URI.
fn data_uri_mime(url: &str) -> String {
    let Some((mime, _)) = url
        .strip_prefix("data:")
        .and_then(|rest| rest.split_once(','))
    else {
        return String::new();
    };
    mime.split(';').next().unwrap_or_default().to_owned()
}

pub fn capability_index(models: &[String]) -> HashMap<String, ModelCapabilities> {
    models
        .iter()
        .filter_map(|entry| model_capabilities(entry).map(|caps| (entry.clone(), caps)))
        .collect()
}

/// Go `reorderComboByCapabilities`: members that satisfy the request float ahead. A custom seat
/// has no capability table, so it counts as capable (tier 0).
pub fn reorder_for_request(
    models: &[String],
    body: &Value,
    custom_seat: &dyn Fn(&str) -> bool,
) -> Vec<String> {
    let required = required_capabilities(body);
    let mut caps = capability_index(models);
    for model in models.iter().filter(|model| custom_seat(model)) {
        caps.insert(
            model.clone(),
            crate::combo::routing::ModelCapabilities {
                vision: true,
                pdf: true,
                audio_input: true,
                video_input: true,
                tools: true,
                reasoning: true,
            },
        );
    }
    reorder_by_capabilities(models, &required, &caps)
}

/// Prepends the capacity-adapter pool models when none of `models` can serve the request.
/// `custom_seat` names the entries that dispatch through
/// a custom provider node. They score tier 0: no capability table describes them, so a missing
/// flag is absence of knowledge, not incapability (Go `capabilityTier`).
pub fn capacity_adapter_for_settings_with(
    models: &[String],
    body: &Value,
    raw_settings: &Value,
    allowed: Option<&dyn Fn(&str) -> bool>,
    custom_seat: &dyn Fn(&str) -> bool,
) -> (Vec<String>, String) {
    let pools = crate::combo::capacity::pools_from_settings(raw_settings);
    capacity_adapter_for_request_with(models, body, &pools, allowed, custom_seat)
}

fn capacity_adapter_for_request_with(
    models: &[String],
    body: &Value,
    pools: &Value,
    allowed: Option<&dyn Fn(&str) -> bool>,
    custom_seat: &dyn Fn(&str) -> bool,
) -> (Vec<String>, String) {
    let required = required_capabilities(body);
    let pool_models = crate::combo::capacity::flatten_models(pools);
    let mut all = models.to_vec();
    for model in &pool_models {
        if !all.contains(model) {
            all.push(model.clone());
        }
    }
    let mut caps = capability_index(&all);
    for (entry, capability) in pool_models
        .iter()
        .filter_map(|entry| model_capabilities(entry).map(|caps| (entry, caps)))
    {
        caps.insert(entry.clone(), capability);
    }
    let augmented = capacity_adapter_models(models, &required, &caps, &pool_models, allowed);
    for entry in augmented.iter().filter(|entry| custom_seat(entry)) {
        caps.insert(
            entry.clone(),
            crate::combo::routing::ModelCapabilities {
                vision: true,
                pdf: true,
                audio_input: true,
                video_input: true,
                tools: true,
                reasoning: true,
            },
        );
    }
    let ordered = reorder_by_capabilities(&augmented, &required, &caps);
    let strategy = crate::combo::capacity::CAPABILITY_KEYS
        .iter()
        .find(|key| enabled(key, &required))
        .map(|key| {
            crate::combo::capacity::strategy_for(&crate::combo::capacity::config_for(key, pools))
        })
        .unwrap_or("fallback")
        .to_owned();
    (ordered, strategy)
}

#[cfg(test)]
#[path = "capability_tests.rs"]
mod parity_tests;

fn enabled(key: &str, required: &RequiredCapabilities) -> bool {
    match key {
        "vision" => required.vision,
        "pdf" => required.pdf,
        "audioInput" => required.audio_input,
        "videoInput" => required.video_input,
        _ => false,
    }
}
