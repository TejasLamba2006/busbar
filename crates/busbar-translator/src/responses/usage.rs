//! Chat usage conversion to the Responses API usage shape.
use crate::shared::cache_write::{cache_creation_tokens, normalize_responses_context_usage};
use serde_json::{Value, json};

/// Parse Responses-native usage counters into workspace's Chat usage shape, or return `None` if absent or invalid.
pub fn parse_responses_usage(body: &[u8]) -> Option<busbar_core::Usage> {
    let envelope = serde_json::from_slice::<Value>(body).ok()?;
    let usage = envelope
        .get("usage")
        .filter(|value| !value.is_null())
        .or_else(|| envelope.pointer("/response/usage"))?;
    let input = usage
        .get("input_tokens")
        .and_then(Value::as_u64)
        .or_else(|| usage.get("prompt_tokens").and_then(Value::as_u64))
        .unwrap_or(0);
    let output = usage
        .get("output_tokens")
        .and_then(Value::as_u64)
        .or_else(|| usage.get("completion_tokens").and_then(Value::as_u64))
        .unwrap_or(0);
    let cache_creation = cache_creation_tokens(usage).unwrap_or(0);
    let cached = usage
        .pointer("/input_tokens_details/cached_tokens")
        .or_else(|| usage.pointer("/prompt_tokens_details/cached_tokens"))
        .or_else(|| usage.get("cached_tokens"))
        .or_else(|| usage.get("cache_read_input_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let reasoning = usage
        .pointer("/output_tokens_details/reasoning_tokens")
        .or_else(|| usage.pointer("/completion_tokens_details/reasoning_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let has_details = usage
        .get("input_tokens_details")
        .is_some_and(|v| !v.is_null())
        || usage
            .get("prompt_tokens_details")
            .is_some_and(|v| !v.is_null())
        || usage
            .get("output_tokens_details")
            .is_some_and(|v| !v.is_null())
        || usage
            .get("completion_tokens_details")
            .is_some_and(|v| !v.is_null());
    if input == 0
        && output == 0
        && cached == 0
        && reasoning == 0
        && cache_creation == 0
        && !has_details
    {
        return None;
    }
    let mut parsed = busbar_core::Usage {
        prompt_tokens: input,
        completion_tokens: output,
        cached_tokens: cached,
        reasoning_tokens: reasoning,
        cache_creation_tokens: cache_creation,
    };
    parsed.include_reasoning(usage.get("total_tokens").and_then(Value::as_u64));
    Some(parsed)
}

/// Convert upstream Chat token counts and selected detail counters.
pub(super) fn to_responses_usage(usage: &Value) -> Value {
    let input = usage
        .get("prompt_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let output = usage
        .get("completion_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cached = usage
        .pointer("/prompt_tokens_details/cached_tokens")
        .and_then(Value::as_u64)
        .or_else(|| usage.get("cached_tokens").and_then(Value::as_u64))
        .unwrap_or(0);
    let reasoning = usage
        .pointer("/completion_tokens_details/reasoning_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cache_creation = cache_creation_tokens(usage).unwrap_or(0);
    let mut counts = busbar_core::Usage {
        prompt_tokens: input,
        completion_tokens: output,
        reasoning_tokens: reasoning,
        ..busbar_core::Usage::default()
    };
    counts.include_reasoning(usage.get("total_tokens").and_then(Value::as_u64));
    let output = counts.completion_tokens;
    let mut result = json!({"input_tokens":input,"output_tokens":output,"total_tokens":input.saturating_add(output)});
    if cached > 0 || cache_creation > 0 {
        result["input_tokens_details"] =
            json!({"cached_tokens":cached,"cache_creation_tokens":cache_creation});
        if cache_creation > 0
            && usage
                .pointer("/prompt_tokens_details/cache_creation_in_prompt")
                .and_then(Value::as_bool)
                .is_some_and(|in_prompt| !in_prompt)
        {
            result["input_tokens_details"]["cache_creation_in_prompt"] = Value::Bool(false);
        }
    }
    if reasoning > 0 {
        result["output_tokens_details"] = json!({"reasoning_tokens":reasoning});
    }
    normalize_responses_context_usage(&result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn carries_cached_and_reasoning_details() {
        let usage = to_responses_usage(
            &json!({"prompt_tokens":10,"completion_tokens":4,"prompt_tokens_details":{"cached_tokens":3},"completion_tokens_details":{"reasoning_tokens":2}}),
        );
        assert_eq!(usage["total_tokens"], 14);
        assert_eq!(usage["input_tokens_details"]["cached_tokens"], 3);
        assert_eq!(usage["output_tokens_details"]["reasoning_tokens"], 2);

        let normalized = to_responses_usage(
            &json!({"prompt_tokens":110,"completion_tokens":7,"cache_creation_input_tokens":20,"prompt_tokens_details":{"cached_tokens":100,"cache_creation_in_prompt":false}}),
        );
        assert_eq!(normalized["input_tokens"], 130);
        assert_eq!(normalized["total_tokens"], 137);
        assert_eq!(
            normalized["input_tokens_details"]["cache_creation_tokens"],
            20
        );
        assert_eq!(
            normalized["input_tokens_details"]["cache_creation_in_prompt"],
            true
        );
    }

    #[test]
    fn parses_native_and_nested_responses_usage_with_details() {
        for body in [
            br#"{"usage":{"input_tokens":25421,"output_tokens":120,"input_tokens_details":{"cached_tokens":24320},"output_tokens_details":{"reasoning_tokens":65}}}"#.as_slice(),
            br#"{"type":"response.completed","response":{"usage":{"input_tokens":25421,"output_tokens":120,"input_tokens_details":{"cached_tokens":24320},"output_tokens_details":{"reasoning_tokens":65}}}}"#,
        ] {
            let usage = parse_responses_usage(body).unwrap();
            assert_eq!(usage.prompt_tokens, 25421);
            assert_eq!(usage.completion_tokens, 120);
            assert_eq!(usage.cached_tokens, 24320);
            assert_eq!(usage.reasoning_tokens, 65);
        }
        let zero_cache = parse_responses_usage(br#"{"usage":{"input_tokens":10,"output_tokens":4,"input_tokens_details":{"cached_tokens":0}}}"#).unwrap();
        assert_eq!(zero_cache.cached_tokens, 0);
        assert!(parse_responses_usage(br#"{"usage":{"input_tokens":"bad"}}"#).is_none());
        assert!(parse_responses_usage(br#"{"usage":5}"#).is_none());
        assert!(parse_responses_usage(b"upstream exploded").is_none());
    }

    #[test]
    fn reads_reasoning_cached_zeros_and_legacy_counter_spellings() {
        let usage = parse_responses_usage(br#"{"usage":{"input_tokens":10,"output_tokens":4,"output_tokens_details":{"reasoning_tokens":0}}}"#).unwrap();
        assert_eq!(usage.reasoning_tokens, 0);
        let legacy = parse_responses_usage(br#"{"usage":{"prompt_tokens":12,"completion_tokens":6,"cached_tokens":3,"completion_tokens_details":{"reasoning_tokens":2}}}"#).unwrap();
        assert_eq!(legacy.prompt_tokens, 12);
        assert_eq!(legacy.completion_tokens, 6);
        assert_eq!(legacy.cached_tokens, 3);
        assert_eq!(legacy.reasoning_tokens, 2);
        assert!(parse_responses_usage(br#"{"usage":null}"#).is_none());
        assert!(parse_responses_usage(br#"{"usage":{}}"#).is_none());
        let creation =
            parse_responses_usage(br#"{"usage":{"cache_creation_input_tokens":17}}"#).unwrap();
        assert_eq!(creation.cache_creation_tokens, 17);
    }
}
