use chrono::{DateTime, Utc};
use parking_lot::Mutex;
use serde::Serialize;
use std::collections::HashMap;
use std::time::Duration;

/// One cached response.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Entry {
    pub key: String,
    pub model: String,
    pub response_body: Vec<u8>,
    pub content_type: String,
    /// `None` until the store stamps it.
    pub stored_at: Option<DateTime<Utc>>,
    pub hit_count: i64,
    pub tokens_saved: i64,
    /// Per-entry lifetime from the request that stored it; zero uses the cache TTL.
    pub ttl: Duration,
}

/// Listing row for the dashboard.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EntryMeta {
    pub id: String,
    pub signature: String,
    pub model: String,
    pub hit_count: i64,
    pub tokens_saved: i64,
    pub created_at: String,
    pub expires_at: String,
}

/// Cache counters; field names are the dashboard wire contract.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Stats {
    #[serde(rename = "memoryEntries")]
    pub memory_entries: usize,
    #[serde(rename = "dbEntries")]
    pub db_entries: usize,
    pub hits: i64,
    pub misses: i64,
    #[serde(rename = "hitRate")]
    pub hit_rate: String,
    #[serde(rename = "tokensSaved")]
    pub tokens_saved: i64,
}

/// Holds cached entries; the in-memory LRU and the persistent store both satisfy it.
pub trait Store: Send + Sync {
    fn get(&self, key: &str) -> Option<Entry>;
    fn put(&self, key: &str, entry: Entry) -> Result<(), String>;
    fn delete(&self, key: &str) -> bool;
    fn len(&self) -> usize;
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
    fn clear(&self);
    fn entries(&self) -> Vec<Entry>;
    fn invalidate_by_model(&self, model: &str) -> usize;
    /// Drop entries matching the model (case-insensitive) and key prefix; an empty
    /// filter matches everything on that axis.
    fn invalidate_by_model_and_prefix(&self, model: &str, key_prefix: &str) -> usize;
    fn invalidate_older_than(&self, age: Duration) -> usize;
    fn record_hit(&self, key: &str, tokens_saved: i64);
    /// Entries persisted beyond memory; zero for a memory-only store.
    fn db_len(&self) -> usize {
        0
    }
    /// Start background maintenance, once. Nothing for a memory-only store.
    fn start_janitor(&self) {}
    fn close(&self) {}
}

struct Slot {
    entry: Entry,
    /// Recency tick; the smallest is the eviction victim.
    used: u64,
}

struct Lru {
    items: HashMap<String, Slot>,
    tick: u64,
}

/// Bounded, thread-safe in-memory LRU with a lifetime.
pub struct LruStore {
    inner: Mutex<Lru>,
    max_entries: usize,
    ttl: Duration,
}

fn expired(e: &Entry, ttl: Duration, now: DateTime<Utc>) -> bool {
    !ttl.is_zero()
        && e.stored_at
            .is_some_and(|t| (now - t).to_std().is_ok_and(|age| age > ttl))
}

impl LruStore {
    /// `max_entries == 0` means the default of 1000.
    pub fn new(max_entries: usize, ttl: Duration) -> Self {
        Self {
            inner: Mutex::new(Lru {
                items: HashMap::new(),
                tick: 0,
            }),
            max_entries: if max_entries == 0 { 1000 } else { max_entries },
            ttl,
        }
    }

    /// Stores an entry and returns the keys that had to leave for it.
    pub(super) fn put_evicting(&self, key: &str, mut e: Entry) -> Vec<String> {
        let mut g = self.inner.lock();
        if e.stored_at.is_none() {
            e.stored_at = Some(Utc::now());
        }
        g.tick += 1;
        let tick = g.tick;
        if let Some(slot) = g.items.get_mut(key) {
            *slot = Slot {
                entry: e,
                used: tick,
            };
            return Vec::new();
        }
        let mut evicted = Vec::new();
        while g.items.len() >= self.max_entries {
            let Some(victim) = g
                .items
                .iter()
                .min_by_key(|(_, s)| s.used)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            g.items.remove(&victim);
            evicted.push(victim);
        }
        g.items.insert(
            key.to_owned(),
            Slot {
                entry: e,
                used: tick,
            },
        );
        evicted
    }

    fn remove_where(&self, pred: impl Fn(&Entry) -> bool) -> usize {
        let mut g = self.inner.lock();
        let before = g.items.len();
        g.items.retain(|_, s| !pred(&s.entry));
        before - g.items.len()
    }
}

impl Store for LruStore {
    fn get(&self, key: &str) -> Option<Entry> {
        let mut g = self.inner.lock();
        let now = Utc::now();
        if g.items
            .get(key)
            .is_some_and(|s| expired(&s.entry, self.ttl, now))
        {
            g.items.remove(key);
            return None;
        }
        g.tick += 1;
        let tick = g.tick;
        let slot = g.items.get_mut(key)?;
        slot.used = tick;
        Some(slot.entry.clone())
    }

    fn put(&self, key: &str, e: Entry) -> Result<(), String> {
        self.put_evicting(key, e);
        Ok(())
    }

    fn delete(&self, key: &str) -> bool {
        self.inner.lock().items.remove(key).is_some()
    }

    fn len(&self) -> usize {
        self.inner.lock().items.len()
    }

    fn clear(&self) {
        self.inner.lock().items.clear();
    }

    fn entries(&self) -> Vec<Entry> {
        let now = Utc::now();
        self.inner
            .lock()
            .items
            .values()
            .filter(|s| !expired(&s.entry, self.ttl, now))
            .map(|s| s.entry.clone())
            .collect()
    }

    fn invalidate_by_model(&self, model: &str) -> usize {
        self.remove_where(|e| e.model == model)
    }

    fn invalidate_by_model_and_prefix(&self, model: &str, key_prefix: &str) -> usize {
        let model = model.to_lowercase();
        self.remove_where(|e| {
            (model.is_empty() || e.model.to_lowercase() == model)
                && (key_prefix.is_empty() || e.key.starts_with(key_prefix))
        })
    }

    fn invalidate_older_than(&self, age: Duration) -> usize {
        let now = Utc::now();
        self.remove_where(|e| {
            e.stored_at
                .is_some_and(|t| (now - t).to_std().is_ok_and(|a| a > age))
        })
    }

    fn record_hit(&self, key: &str, tokens_saved: i64) {
        if let Some(s) = self.inner.lock().items.get_mut(key) {
            s.entry.hit_count += 1;
            s.entry.tokens_saved += tokens_saved;
        }
    }
}
