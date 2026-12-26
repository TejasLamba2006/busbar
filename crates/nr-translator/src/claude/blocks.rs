//! Content and tool-result rules for Claude Messages blocks.

use serde_json::Value;

/// Reports whether a block is one of the shapes known to carry no content.
pub fn is_contentful_block(block: &Value) -> bool {
    match block.get("type").and_then(Value::as_str) {
        Some("text") => block
            .get("text")
            .and_then(Value::as_str)
            .is_some_and(|text| !text.trim().is_empty()),
        Some("thinking") => {
            let signature = block
                .get("signature")
                .and_then(Value::as_str)
                .unwrap_or_default();
            !signature.is_empty()
                && (crate::claude::signature::is_valid_claude_signature(signature)
                    || crate::claude::thinking_store::global_store()
                        .is_known_signature_any(signature))
        }
        _ => true,
    }
}

/// Reports whether message content carries any known or unknown content block.
pub fn is_contentful_content(content: &Value) -> bool {
    match content {
        Value::String(text) => !text.trim().is_empty(),
        Value::Array(blocks) => blocks.iter().any(is_contentful_block),
        Value::Object(_) => is_contentful_block(content),
        _ => false,
    }
}

/// Detects explicit and conventional tool-error encodings.
pub fn tool_result_is_error(value: &Value) -> bool {
    if value.get("is_error").and_then(Value::as_bool) == Some(true)
        || value.get("isError").and_then(Value::as_bool) == Some(true)
        || value
            .get("status")
            .and_then(Value::as_str)
            .is_some_and(|status| status.trim().eq_ignore_ascii_case("error"))
    {
        return true;
    }
    ["content", "output", "text"]
        .iter()
        .filter_map(|key| value.get(key))
        .any(content_has_error)
}

fn content_has_error(content: &Value) -> bool {
    match content {
        Value::String(text) => {
            let trimmed = text.trim();
            if (trimmed.starts_with('{') && trimmed.ends_with('}'))
                && let Ok(parsed) = serde_json::from_str::<Value>(trimmed)
                && (parsed.get("is_error").and_then(Value::as_bool) == Some(true)
                    || parsed.get("isError").and_then(Value::as_bool) == Some(true)
                    || parsed
                        .get("status")
                        .and_then(Value::as_str)
                        .is_some_and(|status| status.trim().eq_ignore_ascii_case("error"))
                    || parsed
                        .get("error")
                        .is_some_and(|error| !error.is_null() && *error != false && *error != ""))
            {
                return true;
            }
            let lower = trimmed.to_ascii_lowercase();
            lower.starts_with("error:")
                || lower.starts_with("exception:")
                || lower.starts_with("traceback (most recent call last):")
        }
        Value::Array(items) => items.iter().any(tool_result_is_error),
        Value::Object(_) => tool_result_is_error(content),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn known_empty_blocks_drop_but_unknown_blocks_survive() {
        for (block, expected) in [
            (json!({"type":"future_block","payload":1}), true),
            (json!({"type":"text","text":"  "}), false),
            (json!({"type":"text","text":"hi"}), true),
            (json!({"type":"thinking","thinking":"x"}), false),
            (json!({"type":"tool_use","input":null}), true),
            (json!({"type":"tool_result","content":[]}), true),
        ] {
            assert_eq!(is_contentful_block(&block), expected, "{block}");
        }
    }

    #[test]
    fn detects_tool_errors_in_all_supported_shapes() {
        for value in [
            json!({"is_error":true}),
            json!({"status":"ERROR"}),
            json!({"content":"Error: failed"}),
            json!({"content":"{\"error\":\"failed\"}"}),
            json!({"content":[{"text":"exception: failed"}]}),
        ] {
            assert!(tool_result_is_error(&value), "{value}");
        }
        assert!(!tool_result_is_error(&json!({"content":"done"})));
        assert!(!tool_result_is_error(
            &json!({"content":"{\"error\":false}"})
        ));
        assert!(!is_contentful_content(
            &json!([{"type":"thinking","thinking":"x","signature":"bad"}])
        ));
    }
}
