use serde_json::value::RawValue;
use std::collections::BTreeMap;

pub(crate) fn normalize_flat_cache_hit_payload(payload: &str) -> Option<String> {
    if !payload.contains("prompt_cache_hit_tokens") && !payload.contains("cache_read_input_tokens")
    {
        return None;
    }
    let mut chunk: BTreeMap<String, Box<RawValue>> = serde_json::from_str(payload).ok()?;
    if chunk.contains_key("response")
        || chunk
            .get("type")
            .is_some_and(|value| value.get().contains("response."))
    {
        return None;
    }
    let mut usage: BTreeMap<String, Box<RawValue>> =
        serde_json::from_str(chunk.get("usage")?.get()).ok()?;
    let hit = match usage.get("prompt_cache_hit_tokens") {
        Some(value) => Some(cache_count(value.get())?),
        None => None,
    };
    let read = match usage.get("cache_read_input_tokens") {
        Some(value) => Some(cache_count(value.get())?),
        None => None,
    };
    let cached = hit
        .filter(|count| *count != 0)
        .or_else(|| read.filter(|count| *count != 0))
        .or(hit)?;
    let mut details: BTreeMap<String, Box<RawValue>> = match usage.get("prompt_tokens_details") {
        Some(value) => {
            let parsed: BTreeMap<String, Box<RawValue>> = serde_json::from_str(value.get()).ok()?;
            if parsed.contains_key("cached_tokens") {
                return None;
            }
            parsed
        }
        None => BTreeMap::new(),
    };
    details.insert(
        "cached_tokens".into(),
        RawValue::from_string(cached.to_string()).ok()?,
    );
    usage.insert(
        "prompt_tokens_details".into(),
        RawValue::from_string(serde_json::to_string(&details).ok()?).ok()?,
    );
    chunk.insert(
        "usage".into(),
        RawValue::from_string(serde_json::to_string(&usage).ok()?).ok()?,
    );
    serde_json::to_string(&chunk).ok()
}

fn cache_count(raw: &str) -> Option<i64> {
    let value: i64 = raw.parse().ok()?;
    (0..=i32::MAX as i64).contains(&value).then_some(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn maps_cache_aliases_without_overwriting_explicit_nested_count() {
        let input = r#"{"id":"x","created":1700000000123456789,"usage":{"prompt_tokens":100,"prompt_cache_hit_tokens":40,"cache_read_input_tokens":0}}"#;
        let output = normalize_flat_cache_hit_payload(input).unwrap();
        let value: Value = serde_json::from_str(&output).unwrap();
        assert_eq!(value["usage"]["prompt_tokens_details"]["cached_tokens"], 40);
        assert!(output.contains("1700000000123456789"));

        let explicit = r#"{"usage":{"prompt_cache_hit_tokens":40,"prompt_tokens_details":{"cached_tokens":0}}}"#;
        assert_eq!(normalize_flat_cache_hit_payload(explicit), None);
    }

    #[test]
    fn does_not_rewrite_responses_native_usage_shape() {
        let input = r#"{"type":"response.completed","response":{"usage":{"input_tokens":100,"prompt_cache_hit_tokens":40}}}"#;
        assert_eq!(normalize_flat_cache_hit_payload(input), None);
    }

    // go: internal/proxy/executor/cache_hit_aliases_test.go::TestNormalizeFlatCacheHitPayloadRawNumbers
    #[test]
    fn preserves_large_unrelated_numbers_in_wire_bytes() {
        let input = r#"{"id":"x","created":1700000000123456789,"model":"deepseek-chat","choices":[],"usage":{"prompt_tokens":100,"prompt_cache_hit_tokens":40,"cost":0.12345678901234567}}"#;
        let output = normalize_flat_cache_hit_payload(input).unwrap();
        assert!(output.contains("\"created\":1700000000123456789"), "large integer re-encoded: {output}");
        assert!(output.contains("\"cost\":0.12345678901234567"), "float precision lost: {output}");
        assert!(output.contains("\"model\":\"deepseek-chat\""), "{output}");
        assert!(output.contains("\"cached_tokens\":40"), "nested count missing: {output}");
    }
    #[test]
    fn preserves_invalid_aliases_and_applies_alias_precedence() {
        assert_eq!(
            normalize_flat_cache_hit_payload(r#"{"usage":{"cache_read_input_tokens":0}}"#),
            None
        );
        assert!(
            normalize_flat_cache_hit_payload(
                r#"{"usage":{"prompt_cache_hit_tokens":0,"cache_read_input_tokens":25}}"#
            )
            .unwrap()
            .contains("\"cached_tokens\":25")
        );
        assert_eq!(
            normalize_flat_cache_hit_payload(r#"{"usage":{"prompt_cache_hit_tokens":2.5}}"#),
            None
        );
    }
}
