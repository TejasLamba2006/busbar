//! Claude and OpenAI usage wire conversions.

use busbar_core::Usage;
use serde_json::{Value, json};

use crate::claude::types::{ClaudeUsageWire, OpenAiUsageWire};

/// Reads cache-inclusive OpenAI usage, including Anthropic cache-write split shapes.
pub fn parse_openai_usage(source: &Value) -> Usage {
    let wire = serde_json::from_value::<OpenAiUsageWire>(source.clone()).unwrap_or_default();
    let cached = wire.prompt_tokens_details.cached_tokens;
    let creation = crate::shared::cache_write::cache_creation_tokens(source)
        .or_else(|| crate::claude::response_usage::cache_creation_tokens(source))
        .unwrap_or(wire.cache_creation_input_tokens);
    Usage {
        prompt_tokens: wire.prompt_tokens,
        completion_tokens: wire.completion_tokens,
        cached_tokens: cached,
        cache_creation_tokens: creation,
        reasoning_tokens: wire.completion_tokens_details.reasoning_tokens,
    }
}

/// Reads Claude usage and folds separate cache counters into canonical prompt usage.
pub fn parse_claude_usage(source: &Value) -> Usage {
    let wire = serde_json::from_value::<ClaudeUsageWire>(source.clone()).unwrap_or_default();
    let cached = wire.cache_read_input_tokens;
    let creation = crate::shared::cache_write::cache_creation_tokens(source)
        .or_else(|| crate::claude::response_usage::cache_creation_tokens(source))
        .unwrap_or_else(|| wire.cache_creation_tokens());
    Usage {
        prompt_tokens: wire
            .input_tokens
            .saturating_add(cached)
            .saturating_add(creation),
        completion_tokens: wire.output_tokens,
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
