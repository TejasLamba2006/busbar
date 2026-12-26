use serde_json::Value;

/// Reject candidate messages that alter tool, reasoning, or non-text content structure.
pub fn validate_messages_preserved(source: &[Value], candidate: &[Value]) -> bool {
    source.len() == candidate.len()
        && source.iter().zip(candidate).all(|(source, candidate)| {
            let (Some(source), Some(candidate)) = (source.as_object(), candidate.as_object())
            else {
                return false;
            };
            for key in [
                "role",
                "tool_call_id",
                "reasoning_content",
                "thought",
                "thought_signature",
                "thoughtSignature",
            ] {
                if (source.get(key).is_some() || candidate.get(key).is_some())
                    && source.get(key) != candidate.get(key)
                {
                    return false;
                }
            }
            match (source.get("tool_calls"), candidate.get("tool_calls")) {
                (None, None) => {}
                (Some(Value::Array(left)), Some(Value::Array(right)))
                    if left.len() == right.len() =>
                {
                    for (left, right) in left.iter().zip(right) {
                        if !same_tool_call(left, right) {
                            return false;
                        }
                    }
                }
                _ => return false,
            }
            validate_content(source.get("content"), candidate.get("content"))
        })
}

fn same_tool_call(source: &Value, candidate: &Value) -> bool {
    let (Some(source), Some(candidate)) = (source.as_object(), candidate.as_object()) else {
        return false;
    };
    source.get("id") == candidate.get("id")
        && source.get("type") == candidate.get("type")
        && source.get("function").and_then(|v| v.get("name"))
            == candidate.get("function").and_then(|v| v.get("name"))
        && source.get("function").and_then(|v| v.get("arguments"))
            == candidate.get("function").and_then(|v| v.get("arguments"))
        && source.get("function").is_some()
        && candidate.get("function").is_some()
}

fn validate_content(source: Option<&Value>, candidate: Option<&Value>) -> bool {
    let (Some(source), Some(candidate)) = (source, candidate) else {
        return source == candidate || candidate.is_some_and(Value::is_null);
    };
    match source {
        Value::String(_) => candidate.is_string(),
        Value::Array(source) => {
            let Value::Array(candidate) = candidate else {
                return false;
            };
            source.len() == candidate.len()
                && source
                    .iter()
                    .zip(candidate)
                    .all(|(source, candidate)| validate_block(source, candidate))
        }
        _ => source == candidate,
    }
}

fn validate_block(source: &Value, candidate: &Value) -> bool {
    let (Some(source), Some(candidate)) = (source.as_object(), candidate.as_object()) else {
        return source == candidate;
    };
    let kind = source.get("type");
    if kind != candidate.get("type") {
        return false;
    }
    match kind.and_then(Value::as_str).unwrap_or("") {
        "thinking" | "redacted_thinking" | "image" | "image_url" | "document" | "inlineData" => {
            source == candidate
        }
        "tool_use" => {
            source.get("id") == candidate.get("id")
                && source.get("name") == candidate.get("name")
                && source.get("input") == candidate.get("input")
        }
        "tool_result" => {
            source.get("tool_use_id") == candidate.get("tool_use_id")
                && source.get("is_error") == candidate.get("is_error")
                && validate_content(source.get("content"), candidate.get("content"))
        }
        "text" => {
            !(source
                .get("text")
                .and_then(Value::as_str)
                .is_some_and(|text| !text.is_empty())
                && candidate
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .is_empty())
        }
        _ => source == candidate,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn accepts_text_shrink_but_preserves_structure_and_nontext_blocks() {
        let source = json!([{"role":"user","content":[{"type":"text","text":"long text"},{"type":"image","source":{"data":"abc"}}]}]);
        let compressed = json!([{"role":"user","content":[{"type":"text","text":"short"},{"type":"image","source":{"data":"abc"}}]}]);
        assert!(validate_messages_preserved(
            source.as_array().unwrap(),
            compressed.as_array().unwrap()
        ));
        let removed = json!([{"role":"user","content":[{"type":"text","text":""},{"type":"image","source":{"data":"abc"}}]}]);
        assert!(!validate_messages_preserved(
            source.as_array().unwrap(),
            removed.as_array().unwrap()
        ));
        let changed_image = json!([{"role":"user","content":[{"type":"text","text":"short"},{"type":"image","source":{"data":"xyz"}}]}]);
        assert!(!validate_messages_preserved(
            source.as_array().unwrap(),
            changed_image.as_array().unwrap()
        ));
    }

    #[test]
    fn preserves_tool_signatures_and_thinking_fields() {
        let original = json!([{"role":"assistant","reasoning_content":"think","tool_calls":[{"id":"c1","type":"function","function":{"name":"run","arguments":"{}"}}]}]);
        let changed = json!([{"role":"assistant","reasoning_content":"think","tool_calls":[{"id":"c2","type":"function","function":{"name":"run","arguments":"{}"}}]}]);
        assert!(!validate_messages_preserved(
            original.as_array().unwrap(),
            changed.as_array().unwrap()
        ));
    }
}
