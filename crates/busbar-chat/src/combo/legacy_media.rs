//! Strips media that no candidate can serve from a request's old turns (Go `legacy_media.go`).
//!
//! Capability detection scans only the trailing user run, so old media never pins a text
//! conversation to a vision model; but the generic passthrough forwards the history verbatim and
//! a text-only upstream answers 400. When the history carries media and NO candidate can serve
//! it, every media block before the trailing user run is replaced with a text placeholder. The
//! trailing run is never touched.

use serde_json::{Map, Value, json};

use crate::combo::capability::{capability_index, history_array, history_media_capabilities};
use crate::combo::routing::RequiredCapabilities;

pub const LEGACY_MEDIA_PLACEHOLDER: &str =
    "[media from an earlier turn removed: the serving model does not accept this media type]";

const MEDIA_BLOCK_TYPES: [&str; 12] = [
    "image_url",
    "image",
    "input_image",
    "audio",
    "input_audio",
    "audio_url",
    "video",
    "input_video",
    "video_url",
    "file",
    "document",
    "input_file",
];

const MESSAGE_MEDIA_KEYS: [&str; 8] = [
    "image_url",
    "image",
    "audio_url",
    "audio",
    "video_url",
    "video",
    "experimental_attachments",
    "attachments",
];

fn is_assistant_role(role: &str) -> bool {
    matches!(role, "assistant" | "model")
}

/// Index of the first message of the trailing user run — everything from there on is the
/// current turn and keeps its media.
pub fn trailing_run_start(items: &[Value]) -> usize {
    items
        .iter()
        .rposition(|item| is_assistant_role(item.get("role").and_then(Value::as_str).unwrap_or("")))
        .map_or(0, |at| at + 1)
}

fn is_media_block(block: &Map<String, Value>) -> bool {
    block
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(|kind| MEDIA_BLOCK_TYPES.contains(&kind))
        || block.contains_key("inlineData")
        || block.contains_key("fileData")
}

fn strip_message(message: &mut Map<String, Value>) -> bool {
    let mut changed = false;
    if message
        .get("images")
        .and_then(Value::as_array)
        .is_some_and(|images| !images.is_empty())
    {
        message.remove("images");
        changed = true;
    }
    for key in MESSAGE_MEDIA_KEYS {
        changed |= message.remove(key).is_some();
    }
    for key in ["content", "parts"] {
        let Some(Value::Array(blocks)) = message.get_mut(key) else {
            continue;
        };
        let mut replaced_any = false;
        for block in blocks.iter_mut() {
            if block.as_object().is_some_and(is_media_block) {
                *block = json!({"type": "text", "text": LEGACY_MEDIA_PLACEHOLDER});
                replaced_any = true;
            }
        }
        changed |= replaced_any;
    }
    changed
}

fn strip_history(body: &mut Value) -> bool {
    let key = {
        let Some((key, _)) = history_array(body) else {
            return false;
        };
        key
    };
    let items = if body.get(key).is_some_and(Value::is_array) {
        body.get_mut(key).and_then(Value::as_array_mut)
    } else {
        body.pointer_mut("/request/contents")
            .and_then(Value::as_array_mut)
    };
    let Some(items) = items else { return false };
    let boundary = trailing_run_start(items);
    let mut changed = false;
    for item in &mut items[..boundary] {
        if let Some(message) = item.as_object_mut() {
            changed |= strip_message(message);
        }
    }
    changed
}

fn hard_caps(history: &RequiredCapabilities) -> RequiredCapabilities {
    RequiredCapabilities {
        vision: history.vision,
        pdf: history.pdf,
        audio_input: history.audio_input,
        video_input: history.video_input,
        ..RequiredCapabilities::default()
    }
}

/// Strips unservable media from a request's old turns; reports whether anything changed.
/// `candidates` are `provider/model` entries: a model that satisfies the media makes the strip
/// unnecessary because the chain can serve the history as-is. A custom-node seat has no
/// capability table, so it counts as able to serve (the reorder treats it the same way).
pub fn maybe_strip_legacy_media(
    body: &mut Value,
    candidates: &[String],
    custom_seat: &dyn Fn(&str) -> bool,
) -> bool {
    let history = history_media_capabilities(body);
    if history == RequiredCapabilities::default() {
        return false;
    }
    let hard = hard_caps(&history);
    let index = capability_index(candidates);
    if candidates.iter().any(|candidate| {
        custom_seat(candidate)
            || index
                .get(candidate)
                .is_some_and(|caps| caps.satisfies(&hard))
    }) {
        return false;
    }
    strip_history(body)
}
