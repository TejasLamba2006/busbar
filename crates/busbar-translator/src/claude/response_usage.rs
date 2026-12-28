use busbar_core::Usage;
use serde_json::{Value, json};

use crate::claude::usage::{parse_claude_usage, parse_openai_usage};

pub(crate) fn openai_usage(source: &Value) -> Usage {
    parse_openai_usage(source)
}

pub(crate) fn claude_usage(source: &Value) -> Usage {
    parse_claude_usage(source)
}

/// Accumulates usage from Claude stream events. Non-usage events leave current state unchanged.
pub fn accumulate_claude_stream_usage(current: Option<Usage>, chunk: &[u8]) -> Option<Usage> {
    let Ok(event) = serde_json::from_slice::<Value>(chunk) else {
        return current;
    };
    match event.get("type").and_then(Value::as_str) {
        Some("message_start") => {
            let source = event
                .pointer("/message/usage")
                .filter(|value| !value.is_null());
            Some(source.map_or_else(Usage::default, parse_claude_usage))
        }
        Some("message_delta") => {
            let mut usage = current.unwrap_or_default();
            if let Some(source) = event.get("usage").filter(|value| !value.is_null()) {
                usage.completion_tokens = source
                    .get("output_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or_default();
                if usage.cached_tokens == 0 && usage.cache_creation_tokens == 0 {
                    let cached = source
                        .get("cache_read_input_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or_default();
                    let creation = cache_creation_tokens(source).unwrap_or_default();
                    if cached > 0 || creation > 0 {
                        let input = source
                            .get("input_tokens")
                            .and_then(Value::as_u64)
                            .unwrap_or_default();
                        usage.cached_tokens = cached;
                        usage.cache_creation_tokens = creation;
                        usage.prompt_tokens = usage
                            .prompt_tokens
                            .max(input.saturating_add(cached).saturating_add(creation));
                    }
                }
            }
            Some(usage)
        }
        _ => current,
    }
}

pub(crate) fn cache_creation_tokens(source: &Value) -> Option<u64> {
    crate::shared::cache_write::cache_creation_tokens(source).or_else(|| {
        let five_minute = source
            .pointer("/cache_creation/ephemeral_5m_input_tokens")
            .and_then(Value::as_u64)?;
        let one_hour = source
            .pointer("/cache_creation/ephemeral_1h_input_tokens")
            .and_then(Value::as_u64)
            .unwrap_or_default();
        Some(five_minute.saturating_add(one_hour))
    })
}

pub(crate) fn claude_output_usage(source: &Value) -> Value {
    let usage = claude_usage(source);
    let mut result = json!({
        "prompt_tokens": usage.prompt_tokens,
        "completion_tokens": usage.completion_tokens,
        "total_tokens": usage.total(),
    });
    if usage.cached_tokens > 0 {
        result["prompt_tokens_details"] = json!({"cached_tokens": usage.cached_tokens});
    }
    if usage.cache_creation_tokens > 0 {
        result["cache_creation_input_tokens"] = json!(usage.cache_creation_tokens);
    }
    result
}
