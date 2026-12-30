use super::store::{Entry, LruStore, Store};
use super::{format_stored_at, parse_stored_at};
use chrono::Utc;
use parking_lot::{Condvar, Mutex};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// One `semanticCacheEntries` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredRow {
    pub key: String,
    pub model: String,
    pub response_body: Vec<u8>,
    pub content_type: String,
    /// The `storedAt` text exactly as stored (see [`format_stored_at`]).
    pub stored_at: String,
    pub hit_count: i64,
    pub tokens_saved: i64,
}

/// The SQL side of the persistent store: `semanticCacheEntries` in whichever
/// engine the gateway runs on. Kept as a trait so this crate does not depend on
/// the database layer, which depends on it.
pub trait CacheBackend: Send + Sync {
    /// Rows with `storedAt >= cutoff` (all rows when `None`). An unreadable row is
    /// an error, never a silent end of the list.
    fn load(&self, cutoff: Option<&str>) -> Result<Vec<StoredRow>, String>;
    /// Insert or replace by key.
    fn upsert(&self, row: &StoredRow) -> Result<(), String>;
    fn delete(&self, key: &str) -> Result<(), String>;
    fn delete_all(&self) -> Result<(), String>;
    /// Exact `model = ?` delete.
    fn delete_by_model(&self, model: &str) -> Result<(), String>;
    /// Case-insensitive model and literal key-prefix delete; an empty filter
    /// matches everything on that axis. `like_pattern` is `key_prefix` escaped for
    /// `LIKE ... ESCAPE '\'` (see [`like_prefix_pattern`]).
    fn delete_by_model_and_prefix(
        &self,
        model: &str,
        like_pattern: Option<&str>,
    ) -> Result<(), String>;
    fn delete_older_than(&self, cutoff: &str) -> Result<(), String>;
    fn add_hit(&self, key: &str, tokens_saved: i64) -> Result<(), String>;
    fn count(&self) -> Result<i64, String>;
}

/// Escape `%`, `_` and `\` so a key prefix matches literally under `LIKE`, then
/// append the trailing wildcard.
pub fn like_prefix_pattern(prefix: &str) -> String {
    let mut out = String::with_capacity(prefix.len() + 1);
    for c in prefix.chars() {
        if matches!(c, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('%');
    out
}

struct Janitor {
    stop: Mutex<bool>,
    wake: Condvar,
}

/// An in-memory LRU written through to the database: a restart hydrates the
/// cache back from disk. Database failures never fail a request; the memory
/// store stays authoritative for the running process.
pub struct PersistentLruStore {
    lru: Arc<LruStore>,
    backend: Option<Arc<dyn CacheBackend>>,
    ttl: Duration,
    janitor: Arc<Janitor>,
    janitor_started: AtomicBool,
}

impl PersistentLruStore {
    /// Build the store and hydrate it from the backend. A failed hydrate starts
    /// the cache cold (the error is logged) rather than failing the gateway.
    pub fn new(backend: Option<Arc<dyn CacheBackend>>, max_entries: usize, ttl: Duration) -> Self {
        let store = Self {
            lru: Arc::new(LruStore::new(max_entries, ttl)),
            backend,
            ttl,
            janitor: Arc::new(Janitor {
                stop: Mutex::new(false),
                wake: Condvar::new(),
            }),
            janitor_started: AtomicBool::new(false),
        };
        if let Err(err) = store.hydrate() {
            tracing::warn!(%err, "semantic-cache hydrate from disk failed; starting cold");
        }
        store
    }

    /// Load every unexpired row into memory. Surfaces a row it cannot read: a nil
    /// error here must never mean the cache silently dropped every entry after the
    /// corrupt one.
    pub fn hydrate(&self) -> Result<(), String> {
        let Some(backend) = &self.backend else {
            return Ok(());
        };
        let cutoff = (!self.ttl.is_zero()).then(|| {
            format_stored_at(Utc::now() - chrono::Duration::from_std(self.ttl).unwrap_or_default())
        });
        let rows = backend
            .load(cutoff.as_deref())
            .map_err(|e| format!("PersistentLRUStore.Hydrate: {e}"))?;
        for r in rows {
            let stored_at = parse_stored_at(&r.stored_at).unwrap_or_else(Utc::now);
            let key = r.key.clone();
            let _ = self.lru.put(
                &key,
                Entry {
                    key: r.key,
                    model: r.model,
                    response_body: r.response_body,
                    content_type: r.content_type,
                    stored_at: Some(stored_at),
                    hit_count: r.hit_count,
                    tokens_saved: r.tokens_saved,
                    ttl: Duration::ZERO,
                },
            );
        }
        Ok(())
    }

    /// Whether the janitor thread was started.
    pub fn janitor_started(&self) -> bool {
        self.janitor_started.load(Ordering::SeqCst)
    }

    /// Number of janitors running (0 or 1).
    pub fn janitor_count(&self) -> usize {
        usize::from(self.janitor_started())
    }

    /// Run the expiry sweep every `interval` until [`Store::close`]. Starts at
    /// most one janitor; later calls are no-ops.
    pub fn start_janitor_every(&self, interval: Duration) {
        if self.ttl.is_zero() || self.janitor_started.swap(true, Ordering::SeqCst) {
            return;
        }
        let interval = if interval.is_zero() {
            Duration::from_secs(3600)
        } else {
            interval
        };
        let (lru, backend, ttl) = (self.lru.clone(), self.backend.clone(), self.ttl);
        let janitor = self.janitor.clone();
        std::thread::spawn(move || {
            let mut stop = janitor.stop.lock();
            loop {
                if *stop {
                    return;
                }
                if janitor.wake.wait_for(&mut stop, interval).timed_out() && !*stop {
                    drop(stop);
                    sweep(&lru, backend.as_deref(), ttl);
                    stop = janitor.stop.lock();
                }
            }
        });
    }

    fn db<T>(&self, f: impl FnOnce(&dyn CacheBackend) -> Result<T, String>) {
        if let Some(b) = &self.backend {
            // A failed write is not the request's problem.
            let _ = f(b.as_ref());
        }
    }
}

impl Store for PersistentLruStore {
    fn get(&self, key: &str) -> Option<Entry> {
        self.lru.get(key)
    }

    fn put(&self, key: &str, e: Entry) -> Result<(), String> {
        let evicted = self.lru.put_evicting(key, e.clone());
        self.db(|b| {
            // Answers come from memory only: a row whose entry left it is never read again.
            for old in &evicted {
                b.delete(old)?;
            }
            b.upsert(&StoredRow {
                key: key.to_owned(),
                model: e.model,
                response_body: e.response_body,
                content_type: e.content_type,
                stored_at: format_stored_at(e.stored_at.unwrap_or_else(Utc::now)),
                hit_count: e.hit_count,
                tokens_saved: e.tokens_saved,
            })
        });
        Ok(())
    }

    fn delete(&self, key: &str) -> bool {
        let ok = self.lru.delete(key);
        self.db(|b| b.delete(key));
        ok
    }

    fn len(&self) -> usize {
        self.lru.len()
    }

    fn db_len(&self) -> usize {
        self.backend
            .as_ref()
            .and_then(|b| b.count().ok())
            .map_or(0, |n| n.max(0) as usize)
    }

    fn clear(&self) {
        self.lru.clear();
        self.db(|b| b.delete_all());
    }

    fn entries(&self) -> Vec<Entry> {
        self.lru.entries()
    }

    fn invalidate_by_model(&self, model: &str) -> usize {
        let n = self.lru.invalidate_by_model(model);
        self.db(|b| b.delete_by_model(model));
        n
    }

    fn invalidate_by_model_and_prefix(&self, model: &str, key_prefix: &str) -> usize {
        let n = self.lru.invalidate_by_model_and_prefix(model, key_prefix);
        let pattern = (!key_prefix.is_empty()).then(|| like_prefix_pattern(key_prefix));
        self.db(|b| b.delete_by_model_and_prefix(model, pattern.as_deref()));
        n
    }

    fn invalidate_older_than(&self, age: Duration) -> usize {
        sweep(&self.lru, self.backend.as_deref(), age)
    }

    fn record_hit(&self, key: &str, tokens_saved: i64) {
        self.lru.record_hit(key, tokens_saved);
        self.db(|b| b.add_hit(key, tokens_saved));
    }

    fn start_janitor(&self) {
        self.start_janitor_every(Duration::from_secs(3600));
    }

    fn close(&self) {
        *self.janitor.stop.lock() = true;
        self.janitor.wake.notify_all();
    }
}

/// Drop everything older than `age` from memory and the database.
fn sweep(lru: &LruStore, backend: Option<&dyn CacheBackend>, age: Duration) -> usize {
    let n = lru.invalidate_older_than(age);
    if let Some(b) = backend {
        let cutoff =
            format_stored_at(Utc::now() - chrono::Duration::from_std(age).unwrap_or_default());
        let _ = b.delete_older_than(&cutoff);
    }
    n
}
