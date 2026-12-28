//! Provider-shape usage readers (Go `translator/response_usage.go`).

use busbar_core::Usage;
use serde_json::Value;

/// `Ok(None)` for absent/null, `Err` when the key holds anything but a number
/// (Go's typed `*float64` decode fails the whole body then).
fn number(map: &serde_json::Map<String, Value>, key: &str) -> Result<Option<f64>, ()> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => Ok(n.as_f64()),
        Some(_) => Err(()),
    }
}

fn nested_cached(map: &serde_json::Map<String, Value>, key: &str) -> Result<Option<f64>, ()> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Object(inner)) => number(inner, "cached_tokens"),
        Some(_) => Err(()),
    }
}

fn first_cached(map: &serde_json::Map<String, Value>) -> Result<usize, ()> {
    let candidates = [
        number(map, "cached_tokens")?,
        number(map, "cache_read_input_tokens")?,
        nested_cached(map, "prompt_tokens_details")?,
        nested_cached(map, "input_tokens_details")?,
        // Ollama's native shape: a cache-read subset of the cache-inclusive prompt_eval_count.
        number(map, "prompt_eval_cached_count")?,
    ];
    Ok(candidates
        .into_iter()
        .flatten()
        .find(|n| *n >= 0.0)
        .map_or(0, |n| n as usize))
}

/// Cached prompt tokens from every persisted and provider-facing shape: the
/// first explicit non-negative number in precedence order; JSON null is not a value.
pub fn cached_tokens_from_json(raw: &[u8]) -> usize {
    match serde_json::from_slice::<Value>(raw) {
        Ok(Value::Object(map)) => first_cached(&map).unwrap_or(0),
        _ => 0,
    }
}

/// Usage from an Ollama native completion, whose counters sit at the top level.
/// `None` unless the body is a finished completion (`done`) that published
/// counters, so intermediate NDJSON lines and OpenAI-shaped bodies never
/// fabricate a usage record.
pub fn parse_ollama_usage(body: &[u8]) -> Option<Usage> {
    let Value::Object(map) = serde_json::from_slice::<Value>(body).ok()? else {
        return None;
    };
    let int = |key: &str| -> Result<Option<u64>, ()> {
        match map.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(value) => value.as_i64().map(|n| Some(n.max(0) as u64)).ok_or(()),
        }
    };
    let done = match map.get("done") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(done)) => *done,
        Some(_) => return None,
    };
    let (prompt, completion, cached) = (
        int("prompt_eval_count").ok()?,
        int("eval_count").ok()?,
        int("prompt_eval_cached_count").ok()?,
    );
    if !done || (prompt.is_none() && completion.is_none()) {
        return None;
    }
    Some(Usage {
        prompt_tokens: prompt.unwrap_or(0),
        completion_tokens: completion.unwrap_or(0),
        cached_tokens: cached.unwrap_or(0),
        ..Usage::default()
    })
}
