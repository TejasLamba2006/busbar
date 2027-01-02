//! Claude and OpenAI usage wire conversions.

use busbar_core::Usage;
use serde_json::{Value, json};

/// Reads cache-inclusive OpenAI usage, including Anthropic cache-write split shapes.
pub fn parse_openai_usage(source: &Value) -> Usage {
    // Field by field: one null or odd member must not zero the others.
    let count = |pointer: &str| source.pointer(pointer).and_then(Value::as_u64);
    let cached = count("/prompt_tokens_details/cached_tokens")
        .filter(|tokens| *tokens > 0)
        .or_else(|| count("/cached_tokens"))
        .unwrap_or(0);
    let creation = crate::shared::cache_write::cache_creation_tokens(source)
        .or_else(|| crate::claude::response_usage::cache_creation_tokens(source))
        .unwrap_or(0);
    let mut usage = Usage {
        prompt_tokens: count("/prompt_tokens").unwrap_or(0),
        completion_tokens: count("/completion_tokens").unwrap_or(0),
        cached_tokens: cached,
        cache_creation_tokens: creation,
        reasoning_tokens: count("/completion_tokens_details/reasoning_tokens").unwrap_or(0),
    };
    usage.include_reasoning(count("/total_tokens"));
    usage
}

/// Reads Claude usage and folds separate cache counters into canonical prompt usage.
pub fn parse_claude_usage(source: &Value) -> Usage {
    let count = |pointer: &str| source.pointer(pointer).and_then(Value::as_u64).unwrap_or(0);
    let cached = count("/cache_read_input_tokens");
    let creation = crate::shared::cache_write::cache_creation_tokens(source)
        .or_else(|| crate::claude::response_usage::cache_creation_tokens(source))
        .unwrap_or_else(|| {
            count("/cache_creation/ephemeral_5m_input_tokens")
                .saturating_add(count("/cache_creation/ephemeral_1h_input_tokens"))
        });
    Usage {
        prompt_tokens: count("/input_tokens")
            .saturating_add(cached)
            .saturating_add(creation),
        completion_tokens: count("/output_tokens"),
        cached_tokens: cached,
        cache_creation_tokens: creation,
        reasoning_tokens: 0,
    }
}

/// Renders Claude usage as OpenAI usage without discarding separate cache-write accounting.
pub fn claude_usage_to_openai(source: &Value) -> Value {
    let usage = parse_claude_usage(source);
    let mut result = json!({"prompt_tokens":usage.prompt_tokens,"completion_tokens":usage.completion_tokens,"total_tokens":usage.total()});
    if usage.cached_tokens > 0 {
        result["prompt_tokens_details"] = json!({"cached_tokens":usage.cached_tokens});
    }
    if usage.cache_creation_tokens > 0 {
        result["cache_creation_input_tokens"] = json!(usage.cache_creation_tokens);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn null_usage_details_keep_token_counts() {
        let openai = parse_openai_usage(&json!({"prompt_tokens":9,"completion_tokens":4,
            "prompt_tokens_details":null,"completion_tokens_details":null,"cached_tokens":3}));
        assert_eq!((openai.prompt_tokens, openai.completion_tokens, openai.cached_tokens), (9, 4, 3));
        let claude = parse_claude_usage(&json!({"input_tokens":9,"output_tokens":4,
            "cache_read_input_tokens":null,"cache_creation":null}));
        assert_eq!((claude.prompt_tokens, claude.completion_tokens), (9, 4));
    }

    #[test]
    fn reasoning_counted_beside_completion_is_folded_in() {
        let read = |total: u64| {
            parse_openai_usage(&json!({"prompt_tokens":10,"completion_tokens":100,"total_tokens":total,
                "completion_tokens_details":{"reasoning_tokens":80}}))
            .completion_tokens
        };
        assert_eq!(read(110), 100);
        assert_eq!(read(190), 180);
    }
}
