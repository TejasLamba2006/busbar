use serde_json::Value;
use sha2::{Digest, Sha256};

/// Format stored semantic-cache timestamps at nanosecond precision for lexical expiry ordering.
pub fn format_stored_at(time: chrono::DateTime<chrono::Utc>) -> String {
    time.format("%Y-%m-%dT%H:%M:%S%.9fZ").to_string()
}

/// Parse timestamps written by current or legacy cache stores.
pub fn parse_stored_at(value: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    chrono::DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|time| time.with_timezone(&chrono::Utc))
}

/// Build a deterministic hash key from a chat request and optional tenant, namespace, and steer.
pub fn build_cache_key(session_id: &str, request: &Value, steer: &[u8], namespace: &str) -> String {
    let Some(object) = request.as_object() else {
        return String::new();
    };
    let mut h = Sha256::new();
    if !session_id.is_empty() {
        h.update(b"session:");
        h.update(session_id);
        h.update(b"\n");
    }
    if !namespace.is_empty() {
        h.update(b"namespace:");
        h.update(namespace);
        h.update(b"\n");
    }
    h.update(b"model:");
    h.update(object.get("model").and_then(Value::as_str).unwrap_or(""));
    h.update(b"\n");
    if let Some(messages) = object.get("messages").and_then(Value::as_array) {
        for message in messages {
            let Some(message) = message.as_object() else {
                continue;
            };
            h.update(message.get("role").and_then(Value::as_str).unwrap_or(""));
            h.update(b":");
            for (name, label) in [
                ("reasoning_content", "reasoning:"),
                ("tool_call_id", "tool_call_id:"),
            ] {
                if let Some(s) = message
                    .get(name)
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    h.update(label);
                    h.update(s);
                    h.update(b"\n")
                }
            }
            for field in ["tool_calls", "content"] {
                if let Some(v) = message.get(field) {
                    hash_content(&mut h, v)
                }
            }
            h.update(b"\n");
        }
    }
    for field in ["tools", "tool_choice", "stop"] {
        if let Some(v) = object.get(field).filter(|v| !v.is_null()) {
            h.update(field);
            h.update(b":");
            hash_content(&mut h, v);
            h.update(b"\n")
        }
    }
    for field in ["temperature", "top_p"] {
        if let Some(n) = object.get(field).and_then(Value::as_f64) {
            h.update(field);
            h.update(format!(":{n:.4}\n"))
        }
    }
    for field in ["max_tokens", "max_completion_tokens"] {
        if let Some(n) = object.get(field).and_then(Value::as_i64) {
            h.update(field);
            h.update(format!(":{n}\n"))
        }
    }
    if let Some(v) = object.get("parallel_tool_calls").and_then(Value::as_bool) {
        h.update(format!("parallel_tool_calls:{v}\n"))
    }
    if let Some(v) = object
        .get("reasoning_effort")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        h.update(b"reasoning_effort:");
        h.update(v);
        h.update(b"\n")
    }
    if !steer.is_empty() {
        h.update(b"steer:");
        h.update(steer);
        h.update(b"\n")
    }
    hex::encode(h.finalize())
}
fn hash_content(h: &mut Sha256, value: &Value) {
    match value {
        Value::Array(values) => {
            h.update(b"array:");
            for value in values {
                hash_content(h, value);
            }
            h.update(b";array");
        }
        Value::Object(fields) => {
            h.update(b"object:");
            for (key, value) in fields {
                h.update((key.len() as u64).to_be_bytes());
                h.update(key.as_bytes());
                hash_content(h, value);
            }
            h.update(b";object");
        }
        Value::String(text) => {
            h.update(b"string:");
            h.update((text.len() as u64).to_be_bytes());
            h.update(text.as_bytes());
        }
        _ => {
            let encoded = value.to_string();
            h.update(b"scalar:");
            h.update((encoded.len() as u64).to_be_bytes());
            h.update(encoded.as_bytes());
        }
    }
}

mod cache;
mod persistent;
mod store;

pub use cache::{Cache, CacheControl, Config, LookupCtx};
pub use persistent::{CacheBackend, PersistentLruStore, StoredRow, like_prefix_pattern};
pub use store::{Entry, EntryMeta, LruStore, Stats, Store};
