//! Claude/Responses cache-write usage normalization.

use serde_json::Value;

/// Resolves cache-creation count with flat/nested spelling precedence and presence.
pub fn cache_creation_tokens(usage: &Value) -> Option<u64> {
    usage
        .get("cache_creation_input_tokens")
        .and_then(Value::as_u64)
        .or_else(|| nested_write(usage, "cache_creation_tokens"))
        .or_else(|| nested_write(usage, "cache_creation_input_tokens"))
        .or_else(|| nested_write(usage, "cache_write_tokens"))
        .or_else(|| usage.get("cache_write_tokens").and_then(Value::as_u64))
}

/// Reads cache creation and inclusion status from raw JSON, preserving explicit zero.
pub fn cache_creation_source(usage: &Value) -> Option<(u64, Option<bool>)> {
    if !usage.is_object() {
        return None;
    }
    let presence = [
        usage.get("cache_creation_input_tokens"),
        usage.get("cache_write_tokens"),
        usage.pointer("/prompt_tokens_details/cache_creation_tokens"),
        usage.pointer("/prompt_tokens_details/cache_creation_input_tokens"),
        usage.pointer("/prompt_tokens_details/cache_write_tokens"),
        usage.pointer("/input_tokens_details/cache_creation_tokens"),
        usage.pointer("/input_tokens_details/cache_creation_input_tokens"),
        usage.pointer("/input_tokens_details/cache_write_tokens"),
    ]
    .into_iter()
    .any(|value| value.is_some());
    let tokens = cache_creation_tokens(usage).or_else(|| presence.then_some(0))?;
    let explicit_inclusive = usage
        .pointer("/prompt_tokens_details/cache_creation_in_prompt")
        .and_then(Value::as_bool)
        .or_else(|| {
            usage
                .pointer("/input_tokens_details/cache_creation_in_prompt")
                .and_then(Value::as_bool)
        });
    let has_flat_or_named_write = usage
        .get("cache_creation_input_tokens")
        .and_then(Value::as_u64)
        .is_some()
        || nested_write(usage, "cache_creation_tokens").is_some()
        || nested_write(usage, "cache_creation_input_tokens").is_some();
    let inclusive = explicit_inclusive.or_else(|| {
        (!has_flat_or_named_write
            && (usage
                .pointer("/prompt_tokens_details/cache_write_tokens")
                .is_some()
                || usage
                    .pointer("/input_tokens_details/cache_write_tokens")
                    .is_some()))
        .then_some(true)
    });
    Some((tokens, inclusive))
}

/// Folds separate write tokens into Responses input and total exactly once.
pub fn normalize_responses_context_usage(usage: &Value) -> Value {
    let mut result = usage.clone();
    let Some((creation, inclusive)) = cache_creation_source(usage) else {
        return result;
    };
    if inclusive != Some(false) {
        return result;
    }
    let input = usage
        .get("input_tokens")
        .and_then(Value::as_u64)
        .unwrap_or_default();
    if creation == 0 || input == 0 {
        return result;
    }
    let output = usage
        .get("output_tokens")
        .and_then(Value::as_u64)
        .unwrap_or_default();
    let total = usage
        .get("total_tokens")
        .and_then(Value::as_u64)
        .filter(|total| *total > 0)
        .unwrap_or(input.saturating_add(output));
    result["input_tokens"] = Value::from(input.saturating_add(creation));
    result["total_tokens"] = Value::from(total.saturating_add(creation));
    result["input_tokens_details"]["cache_creation_in_prompt"] = Value::Bool(true);
    result
}

fn nested_write(usage: &Value, key: &str) -> Option<u64> {
    usage
        .pointer(&format!("/prompt_tokens_details/{key}"))
        .and_then(Value::as_u64)
        .or_else(|| {
            usage
                .pointer(&format!("/input_tokens_details/{key}"))
                .and_then(Value::as_u64)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn preserves_precedence_explicit_zero_and_in_prompt_metadata() {
        let usage = json!({"cache_creation_input_tokens":3,"prompt_tokens_details":{"cache_creation_tokens":5,"cache_write_tokens":9}});
        assert_eq!(cache_creation_tokens(&usage), Some(3));
        assert_eq!(
            cache_creation_source(
                &json!({"input_tokens_details":{"cache_write_tokens":0,"cache_creation_in_prompt":false}})
            ),
            Some((0, Some(false)))
        );
    }
    #[test]
    fn folds_separate_cache_writes_once() {
        let usage = json!({"input_tokens":3,"output_tokens":2,"total_tokens":5,"input_tokens_details":{"cache_creation_tokens":7,"cache_creation_in_prompt":false}});
        let normalized = normalize_responses_context_usage(&usage);
        assert_eq!(normalized["input_tokens"], 10);
        assert_eq!(normalized["total_tokens"], 12);
        assert_eq!(normalize_responses_context_usage(&normalized), normalized);
    }
}
