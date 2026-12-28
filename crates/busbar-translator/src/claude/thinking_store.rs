//! In-memory, bounded storage for Claude signed-thinking replay blocks.

use serde_json::Value;
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const ENTRY_TTL: Duration = Duration::from_secs(60 * 60);
const SEEN_TTL: Duration = Duration::from_secs(12 * 60 * 60);
const MAX_ENTRIES: usize = 1000;
const MAX_ENTRY_CHARS: usize = 2 * 1024 * 1024;
const MAX_TOTAL_CHARS: usize = 64 * 1024 * 1024;
const MAX_SEEN: usize = 50_000;

static GLOBAL_STORE: std::sync::LazyLock<ClaudeThinkingStore> =
    std::sync::LazyLock::new(ClaudeThinkingStore::new);

pub fn global_store() -> &'static ClaudeThinkingStore {
    &GLOBAL_STORE
}

#[derive(Debug, Clone, PartialEq)]
pub struct ClaudeThinkingSegment {
    pub tool_use_id: String,
    pub blocks: Vec<Value>,
}

#[derive(Debug, Clone)]
struct Entry {
    binding: String,
    segments: Vec<ClaudeThinkingSegment>,
    size: usize,
    expiry: Instant,
}

#[derive(Debug, Default)]
struct State {
    entries: HashMap<String, Entry>,
    seen: HashMap<String, Instant>,
    total: usize,
}

/// Explicitly owned TTL- and size-bounded store for replayable Claude thinking.
#[derive(Debug, Default)]
pub struct ClaudeThinkingStore(Mutex<State>);

impl ClaudeThinkingStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Stores replayable signed thinking segments under each associated tool-use ID.
    pub fn store(&self, content: &[Value], provider: &str, model: &str, connection: &str) -> bool {
        let binding = binding_key(provider, model, connection);
        if binding.is_empty() {
            return false;
        }
        let Some((segments, size)) = collect_segments(content) else {
            return false;
        };
        let mut state = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        prune(&mut state);
        for segment in &segments {
            if let Some(old) = state.entries.remove(&segment.tool_use_id) {
                state.total = state.total.saturating_sub(old.size);
            }
            state.total = state.total.saturating_add(size);
            state.entries.insert(
                segment.tool_use_id.clone(),
                Entry {
                    binding: binding.clone(),
                    segments: segments.clone(),
                    size,
                    expiry: Instant::now() + ENTRY_TTL,
                },
            );
        }
        prune(&mut state);
        true
    }

    /// Restores a deep copy of segments for first known ID matching request binding.
    pub fn restore(
        &self,
        ids: &[String],
        provider: &str,
        model: &str,
        connection: &str,
    ) -> Option<Vec<ClaudeThinkingSegment>> {
        let binding = binding_key(provider, model, connection);
        if binding.is_empty() {
            return None;
        }
        let mut state = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        prune(&mut state);
        for id in ids {
            if let Some(entry) = state.entries.get(id) {
                return (entry.binding == binding).then(|| entry.segments.clone());
            }
        }
        None
    }

    /// Removes every linked segment when any one associated tool-use ID is forgotten.
    pub fn forget(&self, ids: &[String]) {
        let mut state = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let doomed: Vec<String> = ids
            .iter()
            .filter_map(|id| state.entries.get(id))
            .flat_map(|entry| {
                entry
                    .segments
                    .iter()
                    .map(|segment| segment.tool_use_id.clone())
            })
            .collect();
        for id in doomed {
            if let Some(entry) = state.entries.remove(&id) {
                state.total = state.total.saturating_sub(entry.size);
            }
        }
    }

    /// Remembers exact signature under normalized provider/model identity.
    pub fn remember_signatures(&self, content: &[Value], provider: &str, model: &str) {
        let binding = signature_binding(provider, model);
        if binding.is_empty() {
            return;
        }
        let mut state = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let expiry = Instant::now() + SEEN_TTL;
        for block in content {
            if block.get("type").and_then(Value::as_str) == Some("thinking")
                && let Some(signature) = block.get("signature").and_then(Value::as_str)
                && !signature.is_empty()
            {
                state
                    .seen
                    .insert(format!("{binding}\0{}", signature_hash(signature)), expiry);
            }
        }
        prune(&mut state);
    }

    /// Reports whether gateway saw a signature for provider/model.
    pub fn is_known_signature(&self, signature: &str, provider: &str, model: &str) -> bool {
        let key = format!(
            "{}\0{}",
            signature_binding(provider, model),
            signature_hash(signature)
        );
        let mut state = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        prune(&mut state);
        state
            .seen
            .get(&key)
            .is_some_and(|expiry| *expiry > Instant::now())
    }

    /// Reports whether any provider/model binding has seen a signature.
    pub fn is_known_signature_any(&self, signature: &str) -> bool {
        if signature.is_empty() {
            return false;
        }
        let hash = signature_hash(signature);
        let suffix = format!("\0{hash}");
        let mut state = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        prune(&mut state);
        state.seen.keys().any(|key| key.ends_with(&suffix))
    }

    /// Restores stored signed thinking into an enabled Claude request body.
    pub fn restore_body<'a>(
        &self,
        body: &'a [u8],
        provider: &str,
        model: &str,
        connection: &str,
    ) -> Cow<'a, [u8]> {
        let Ok(mut request) = serde_json::from_slice::<Value>(body) else {
            return Cow::Borrowed(body);
        };
        if !matches!(
            request.pointer("/thinking/type").and_then(Value::as_str),
            Some("enabled" | "adaptive")
        ) {
            return Cow::Borrowed(body);
        }
        let Some(messages) = request.get_mut("messages").and_then(Value::as_array_mut) else {
            return Cow::Borrowed(body);
        };
        let mut changed = false;
        for message in messages {
            if message.get("role").and_then(Value::as_str) != Some("assistant") {
                continue;
            }
            let Some(content) = message.get("content").and_then(Value::as_array) else {
                continue;
            };
            let mut ids = Vec::new();
            let mut has_thinking = false;
            for block in content {
                match block.get("type").and_then(Value::as_str) {
                    Some("tool_use") => {
                        if let Some(id) = block.get("id").and_then(Value::as_str)
                            && !id.is_empty()
                        {
                            ids.push(id.to_owned());
                        }
                    }
                    Some("thinking" | "redacted_thinking") => has_thinking = true,
                    _ => {}
                }
            }
            if has_thinking || ids.is_empty() {
                continue;
            }
            let Some(segments) = self.restore(&ids, provider, model, connection) else {
                continue;
            };
            let mut spliced = content.clone();
            let mut cursor = 0;
            for segment in segments {
                let Some(owner) =
                    spliced
                        .iter()
                        .enumerate()
                        .skip(cursor)
                        .find_map(|(index, block)| {
                            (block.get("type").and_then(Value::as_str) == Some("tool_use")
                                && block.get("id").and_then(Value::as_str)
                                    == Some(&segment.tool_use_id))
                            .then_some(index)
                        })
                else {
                    continue;
                };
                if segment.blocks.is_empty() {
                    continue;
                }
                let count = segment.blocks.len();
                spliced.splice(owner..owner, segment.blocks);
                cursor = owner + count + 1;
                changed = true;
            }
            if changed {
                message["content"] = Value::Array(spliced);
            }
        }
        if changed {
            serde_json::to_vec(&request).map_or(Cow::Borrowed(body), Cow::Owned)
        } else {
            Cow::Borrowed(body)
        }
    }

    /// Removes stored thinking blocks after Claude rejects their signatures.
    pub fn thinking_recovery_body(&self, error_text: &str, body: &Value) -> Option<Value> {
        let normalized = error_text
            .to_ascii_lowercase()
            .replace(['\'', '"'], "")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if !normalized.contains("invalid signature in thinking block")
            && !normalized.contains(
                "thinking or redacted_thinking blocks in the latest assistant message cannot be modified",
            )
        {
            return None;
        }
        let messages = body.get("messages")?.as_array()?;
        if messages.is_empty() {
            return None;
        }
        let mut owners = Vec::new();
        let mut output = body.clone();
        let output_messages = output.get_mut("messages")?.as_array_mut()?;
        for (index, original) in messages.iter().enumerate() {
            if original.get("role").and_then(Value::as_str) != Some("assistant") {
                continue;
            }
            let Some(content) = original.get("content").and_then(Value::as_array) else {
                continue;
            };
            let mut kept = Vec::with_capacity(content.len());
            let mut removed = false;
            for block in content {
                let Some(kind @ ("thinking" | "redacted_thinking")) =
                    block.get("type").and_then(Value::as_str)
                else {
                    kept.push(block.clone());
                    continue;
                };
                let binding = if kind == "thinking" {
                    "signature"
                } else {
                    "data"
                };
                let Some(value) = block.get(binding).and_then(Value::as_str) else {
                    kept.push(block.clone());
                    continue;
                };
                if let Some(owner) = stored_block_owner(&self.0, kind, value) {
                    owners.push(owner);
                    removed = true;
                } else {
                    kept.push(block.clone());
                }
            }
            if removed {
                output_messages[index]["content"] = Value::Array(kept);
            }
        }
        if owners.is_empty() {
            return None;
        }
        self.forget(&owners);
        Some(output)
    }

    /// Clears replay entries and known signatures.
    pub fn clear(&self) {
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = State::default();
    }
}

fn collect_segments(content: &[Value]) -> Option<(Vec<ClaudeThinkingSegment>, usize)> {
    let mut segments = Vec::new();
    let mut pending = Vec::new();
    let mut size = 0;
    for block in content {
        match block
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default()
        {
            "thinking" => {
                let signature = block
                    .get("signature")
                    .and_then(Value::as_str)
                    .filter(|signature| !signature.is_empty())?;
                pending.push(serde_json::json!({"type":"thinking","thinking":block.get("thinking").and_then(Value::as_str).unwrap_or_default(),"signature":signature}));
                size += block
                    .get("thinking")
                    .and_then(Value::as_str)
                    .map_or(0, str::len)
                    + signature.len();
            }
            "redacted_thinking" => {
                let data = block
                    .get("data")
                    .and_then(Value::as_str)
                    .filter(|data| !data.is_empty())?;
                pending.push(serde_json::json!({"type":"redacted_thinking","data":data}));
                size += data.len();
            }
            "tool_use" => {
                if let Some(id) = block
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|id| !id.is_empty())
                {
                    segments.push(ClaudeThinkingSegment {
                        tool_use_id: id.to_owned(),
                        blocks: std::mem::take(&mut pending),
                    });
                }
            }
            _ => {}
        }
    }
    if segments.is_empty() || !pending.is_empty() || size == 0 || size > MAX_ENTRY_CHARS {
        return None;
    }
    Some((segments, size))
}

fn stored_block_owner(store: &Mutex<State>, block_type: &str, value: &str) -> Option<String> {
    let state = store
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    state.entries.iter().find_map(|(id, entry)| {
        entry
            .segments
            .iter()
            .flat_map(|segment| &segment.blocks)
            .any(|block| {
                block.get("type").and_then(Value::as_str) == Some(block_type)
                    && block
                        .get(if block_type == "thinking" {
                            "signature"
                        } else {
                            "data"
                        })
                        .and_then(Value::as_str)
                        == Some(value)
            })
            .then(|| id.clone())
    })
}

fn normalize_model(model: &str) -> String {
    let leaf = model
        .trim()
        .to_ascii_lowercase()
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .to_owned();
    let no_suffix = leaf
        .rsplit_once('(')
        .map_or(leaf.as_str(), |(head, _)| head)
        .trim_end();
    if no_suffix.len() >= 9
        && no_suffix.as_bytes()[no_suffix.len() - 9] == b'-'
        && no_suffix[no_suffix.len() - 8..]
            .bytes()
            .all(|byte| byte.is_ascii_digit())
    {
        no_suffix[..no_suffix.len() - 9].to_owned()
    } else {
        no_suffix.to_owned()
    }
}
fn binding_key(provider: &str, model: &str, connection: &str) -> String {
    let model = normalize_model(model);
    if provider.is_empty() || model.is_empty() || connection.is_empty() {
        String::new()
    } else {
        format!("{provider}\0{model}\0{connection}")
    }
}
fn signature_binding(provider: &str, model: &str) -> String {
    let model = normalize_model(model);
    if provider.is_empty() || model.is_empty() {
        String::new()
    } else {
        format!("{provider}\0{model}")
    }
}
fn signature_hash(signature: &str) -> String {
    Sha256::digest(signature.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}
fn prune(state: &mut State) {
    let now = Instant::now();
    let expired: Vec<String> = state
        .entries
        .iter()
        .filter(|(_, entry)| entry.expiry <= now)
        .map(|(id, _)| id.clone())
        .collect();
    for id in expired {
        if let Some(entry) = state.entries.remove(&id) {
            state.total = state.total.saturating_sub(entry.size);
        }
    }
    while state.entries.len() > MAX_ENTRIES || state.total > MAX_TOTAL_CHARS {
        let Some(id) = state
            .entries
            .iter()
            .min_by_key(|(_, entry)| entry.expiry)
            .map(|(id, _)| id.clone())
        else {
            break;
        };
        if let Some(entry) = state.entries.remove(&id) {
            state.total = state.total.saturating_sub(entry.size);
        }
    }
    state.seen.retain(|_, expiry| *expiry > now);
    while state.seen.len() > MAX_SEEN {
        let Some(key) = state
            .seen
            .iter()
            .min_by_key(|(_, expiry)| **expiry)
            .map(|(key, _)| key.clone())
        else {
            break;
        };
        state.seen.remove(&key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn stores_by_binding_restores_copy_and_forgets_linked_ids() {
        let store = ClaudeThinkingStore::new();
        let content = vec![
            json!({"type":"thinking","thinking":"reason","signature":"Evalid"}),
            json!({"type":"tool_use","id":"call1"}),
            json!({"type":"tool_use","id":"call2"}),
        ];
        assert!(store.store(
            &content,
            "anthropic",
            "vendor/claude-3-7-sonnet(1m)",
            "conn"
        ));
        assert_eq!(
            store
                .restore(&["call2".into()], "anthropic", "claude-3-7-sonnet", "conn")
                .map(|segments| segments.len()),
            Some(2)
        );
        assert_eq!(
            store.restore(&["call1".into()], "anthropic", "claude-3-7-sonnet", "other"),
            None
        );
        store.forget(&["call1".into()]);
        assert_eq!(
            store.restore(&["call2".into()], "anthropic", "claude-3-7-sonnet", "conn"),
            None
        );
    }
    #[test]
    fn remembers_signatures_with_explicit_model_scope() {
        let store = ClaudeThinkingStore::new();
        store.remember_signatures(
            &[json!({"type":"thinking","signature":"Eabc"})],
            "anthropic",
            "claude-4-5",
        );
        assert!(store.is_known_signature("Eabc", "anthropic", "claude-4-5-20250101"));
        assert!(!store.is_known_signature("Eabc", "other", "claude-4-5"));
    }
}
