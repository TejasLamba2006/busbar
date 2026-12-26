use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant, SystemTime};

use serde::Deserialize;
use serde_json::value::RawValue;
use sha2::{Digest, Sha256};

pub const DEFAULT_MAX_BYTES: i64 = 16 << 20;
pub const DEFAULT_MAX_ENTRY_BYTES: i64 = 512 << 10;

/// Prompt cache limits.
#[derive(Debug, Clone)]
pub struct Config {
    pub enabled: bool,
    pub capacity: usize,
    pub ttl: Duration,
    pub max_bytes: i64,
    pub max_entry_bytes: i64,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            enabled: true,
            capacity: 500,
            ttl: Duration::from_secs(900),
            max_bytes: DEFAULT_MAX_BYTES,
            max_entry_bytes: DEFAULT_MAX_ENTRY_BYTES,
        }
    }
}

/// Cached response metadata and bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub key: String,
    pub model: String,
    pub content_type: String,
    pub status_code: u16,
    pub body: Vec<u8>,
    pub is_stream: bool,
    pub created_at: SystemTime,
    pub expires_at: SystemTime,
}

/// Thread-safe LRU bounded by both count and response bytes.
pub struct Cache {
    config: Config,
    entries: HashMap<String, (Entry, Instant)>,
    lru: VecDeque<String>,
    bytes: i64,
    hits: u64,
    misses: u64,
}

#[derive(Deserialize)]
struct HashableRequest<'a> {
    #[serde(borrow)]
    messages: Option<&'a RawValue>,
    #[serde(borrow)]
    system: Option<&'a RawValue>,
    #[serde(borrow)]
    tools: Option<&'a RawValue>,
    #[serde(borrow)]
    temperature: Option<&'a RawValue>,
    #[serde(borrow)]
    top_p: Option<&'a RawValue>,
    #[serde(borrow)]
    max_tokens: Option<&'a RawValue>,
}

/// Hash model and answer-affecting raw JSON fields, rejecting invalid/empty prompts.
pub fn hash_request(model: &str, body: &[u8], steer: &[u8]) -> Option<String> {
    let parsed: HashableRequest<'_> = serde_json::from_slice(body).ok()?;
    let messages = parsed.messages?;
    if matches!(messages.get(), "[]" | "null") {
        return None;
    }
    let mut h = Sha256::new();
    h.update(model.as_bytes());
    h.update([0]);
    for (name, value) in [
        ("messages", Some(messages)),
        ("system", parsed.system),
        ("tools", parsed.tools),
        ("temperature", parsed.temperature),
        ("top_p", parsed.top_p),
        ("max_tokens", parsed.max_tokens),
    ] {
        if let Some(value) = value {
            h.update(name.as_bytes());
            h.update([0]);
            h.update(value.get().as_bytes());
            h.update([0]);
        }
    }
    if !steer.is_empty() {
        h.update(b"steer\0");
        h.update(steer);
        h.update([0]);
    }
    Some(hex::encode(h.finalize()))
}

impl Cache {
    /// Create cache, filling nonpositive limits with upstream defaults.
    pub fn new(config: Config) -> Self {
        let defaults = Config::default();
        let max_bytes = if config.max_bytes > 0 {
            config.max_bytes
        } else {
            defaults.max_bytes
        };
        let max_entry = if config.max_entry_bytes > 0 {
            config.max_entry_bytes.min(max_bytes)
        } else {
            defaults.max_entry_bytes.min(max_bytes)
        };
        Self {
            config: Config {
                capacity: if config.capacity > 0 {
                    config.capacity
                } else {
                    defaults.capacity
                },
                ttl: if config.ttl.is_zero() {
                    defaults.ttl
                } else {
                    config.ttl
                },
                max_bytes,
                max_entry_bytes: max_entry,
                ..config
            },
            entries: HashMap::new(),
            lru: VecDeque::new(),
            bytes: 0,
            hits: 0,
            misses: 0,
        }
    }
    /// Create with entry count and TTL using default byte budgets.
    pub fn with_capacity(capacity: usize, ttl: Duration) -> Self {
        Self::new(Config {
            capacity,
            ttl,
            ..Config::default()
        })
    }
    /// Largest response body this cache accepts.
    pub fn max_entry_bytes(&self) -> i64 {
        self.config.max_entry_bytes
    }
    /// Read an entry, removing it on expiry and promoting hits to MRU.
    pub fn get(&mut self, key: &str) -> Option<&Entry> {
        let expired = self
            .entries
            .get(key)
            .is_some_and(|(_, expiry)| Instant::now() >= *expiry);
        if expired {
            self.remove(key);
        }
        if self.entries.contains_key(key) {
            self.hits += 1;
            self.promote(key);
            self.entries.get(key).map(|(entry, _)| entry)
        } else {
            self.misses += 1;
            None
        }
    }
    /// Store nonempty response unless it exceeds per-entry cap; evict LRU to fit.
    pub fn set(
        &mut self,
        key: String,
        model: String,
        content_type: String,
        status_code: u16,
        body: Vec<u8>,
        is_stream: bool,
    ) {
        if key.is_empty() || body.is_empty() || body.len() as i64 > self.config.max_entry_bytes {
            return;
        }
        let size = body.len() as i64;
        self.remove(&key);
        let now = Instant::now();
        let created = SystemTime::now();
        let entry = Entry {
            key: key.clone(),
            model,
            content_type,
            status_code,
            body,
            is_stream,
            created_at: created,
            expires_at: created + self.config.ttl,
        };
        self.entries
            .insert(key.clone(), (entry, now + self.config.ttl));
        self.lru.push_front(key);
        self.bytes += size;
        while self.entries.len() > self.config.capacity || self.bytes > self.config.max_bytes {
            if let Some(oldest) = self.lru.pop_back() {
                self.remove(&oldest);
            } else {
                self.bytes = 0;
                break;
            }
        }
    }
    /// Clear entries and retained-byte count.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.lru.clear();
        self.bytes = 0;
    }
    /// Cache entry count, hit count, miss count.
    pub fn stats(&self) -> (usize, u64, u64) {
        (self.entries.len(), self.hits, self.misses)
    }
    /// Entry count, bytes, byte cap, hits, misses.
    pub fn stats_detail(&self) -> (usize, i64, i64, u64, u64) {
        (
            self.entries.len(),
            self.bytes,
            self.config.max_bytes,
            self.hits,
            self.misses,
        )
    }
    fn promote(&mut self, key: &str) {
        if let Some(i) = self.lru.iter().position(|item| item == key) {
            self.lru.remove(i);
        }
        self.lru.push_front(key.to_owned());
    }
    fn remove(&mut self, key: &str) {
        if let Some((entry, _)) = self.entries.remove(key) {
            self.bytes -= entry.body.len() as i64;
        }
        if let Some(i) = self.lru.iter().position(|item| item == key) {
            self.lru.remove(i);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hashes_only_relevant_fields_and_separates_steer() {
        let a = br#"{"messages":[{"content":"x"}],"stream":true}"#;
        let b = br#"{"messages":[{"content":"x"}],"stream":false}"#;
        assert_eq!(hash_request("m", a, &[]), hash_request("m", b, &[]));
        assert_ne!(
            hash_request("m", a, b"route-a"),
            hash_request("m", a, b"route-b")
        );
        assert!(hash_request("m", br#"{"messages":[]}"#, &[]).is_none());
    }
    #[test]
    fn evicts_lru_by_byte_limit_and_counts_hits() {
        let mut c = Cache::new(Config {
            capacity: 10,
            max_bytes: 4,
            max_entry_bytes: 4,
            ..Config::default()
        });
        c.set(
            "a".into(),
            "m".into(),
            "json".into(),
            200,
            b"aa".to_vec(),
            false,
        );
        assert!(c.get("a").is_some());
        c.set(
            "b".into(),
            "m".into(),
            "json".into(),
            200,
            b"bbb".to_vec(),
            false,
        );
        assert!(c.get("a").is_none());
        assert!(c.get("b").is_some());
        assert_eq!(c.stats_detail().1, 3);
    }
}
