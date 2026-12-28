//! Removes content blocks unsupported by a target provider.

use serde_json::Value;

/// Removes selected image/audio blocks from OpenAI message arrays in place.
/// Returns false and leaves input untouched when no selected block exists.
pub fn strip_content_types(body: &mut Value, strip: &[&str]) -> bool {
    let strip_image = strip.contains(&"image");
    let strip_audio = strip.contains(&"audio");
    if !strip_image && !strip_audio {
        return false;
    }
    let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) else {
        return false;
    };
    let mut changed = false;
    for message in messages {
        let Some(content) = message.get_mut("content").and_then(Value::as_array_mut) else {
            continue;
        };
        let mut message_changed = false;
        content.retain(|block| {
            let kind = block
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let remove = (strip_image && matches!(kind, "image_url" | "image"))
                || (strip_audio && matches!(kind, "audio_url" | "input_audio"));
            changed |= remove;
            message_changed |= remove;
            !remove
        });
        if content.is_empty() && message_changed {
            message["content"] = Value::String(String::new());
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn strips_selected_media_only_and_preserves_other_content_shapes() {
        let mut body = json!({"messages":[
            {"content":[{"type":"text","text":"hi"},{"type":"image_url"},{"type":"input_audio"}]},
            {"content":"plain"}
        ]});
        assert!(strip_content_types(&mut body, &["image", "audio"]));
        assert_eq!(
            body["messages"][0]["content"],
            json!([{"type":"text","text":"hi"}])
        );
        assert_eq!(body["messages"][1]["content"], "plain");
        assert!(!strip_content_types(&mut body, &["image"]));
    }

    #[test]
    fn emptied_content_becomes_empty_string() {
        let mut body = json!({"messages":[{"content":[{"type":"image"}]}]});
        assert!(strip_content_types(&mut body, &["image"]));
        assert_eq!(body["messages"][0]["content"], "");
    }
}
