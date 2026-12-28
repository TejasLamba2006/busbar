//! Responses message content to Chat Completions parts.
use serde_json::{Value, json};

/// Convert input/output text and image parts; preserve unknown part types.
pub(super) fn convert_content(content: &Value) -> Value {
    let Some(parts) = content.as_array() else {
        return content.clone();
    };
    Value::Array(parts.iter().map(|part|match part.get("type").and_then(Value::as_str).unwrap_or("") {
        "input_text"|"output_text"=>json!({"type":"text","text":part.get("text").cloned().unwrap_or(Value::Null)}),
        "input_image"=>{let url=part.get("image_url").and_then(Value::as_str).filter(|s|!s.is_empty()).or_else(||part.get("file_id").and_then(Value::as_str)).unwrap_or("");let detail=part.get("detail").and_then(Value::as_str).filter(|s|!s.is_empty()).unwrap_or("auto");json!({"type":"image_url","image_url":{"url":url,"detail":detail}})},
        _=>part.clone(),
    }).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn converts_text_images_and_keeps_unknown_parts() {
        let input = json!([{"type":"input_text","text":"hi"},{"type":"input_image","file_id":"f"},{"type":"input_audio","input_audio":{"data":"d"}}]);
        let out = convert_content(&input);
        assert_eq!(out[0]["type"], "text");
        assert_eq!(out[1]["image_url"]["url"], "f");
        assert_eq!(out[1]["image_url"]["detail"], "auto");
        assert_eq!(out[2], input[2]);
    }
    #[test]
    fn scalar_content_passes_through() {
        assert_eq!(convert_content(&json!("plain")), json!("plain"));
    }
}
