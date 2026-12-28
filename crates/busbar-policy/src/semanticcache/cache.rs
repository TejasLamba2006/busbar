use super::build_cache_key;
use super::store::{Entry, EntryMeta, LruStore, Stats, Store};
use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::Value;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

/// Cache options; zero values take the defaults.
#[derive(Debug, Clone, Default)]
pub struct Config {
    pub enabled: bool,
    /// Kept for config compatibility: only exact matches are served.
    pub similarity_threshold: f64,
    pub ttl: Duration,
    pub max_entries: usize,
}

/// Per-request cache directives (`Cache-Control`-style).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CacheControl {
    /// Skip the cache for this lookup.
    pub bypass: bool,
    /// Treat the lookup as a miss but still store the fresh answer.
    pub force_refresh: bool,
    /// Do not store the answer.
    pub no_store: bool,
    /// Lifetime limit for the stored entry and for entries this lookup may serve.
    pub ttl: Duration,
    /// Extra key component isolating one caller's entries.
    pub namespace: String,
}

/// Everything the request carries that the cache key or policy depends on: the
/// explicit replacement for Go's context values.
#[derive(Debug, Clone, Default)]
pub struct LookupCtx {
    pub cache_control: CacheControl,
    pub session_id: String,
    pub steer: Vec<u8>,
}

type EnabledFn = Box<dyn Fn() -> bool + Send + Sync>;

/// Exact-match response cache over a [`Store`].
pub struct Cache {
    cfg: Config,
    store: Arc<dyn Store>,
    enabled_fn: Option<EnabledFn>,
    hits: AtomicI64,
    misses: AtomicI64,
    tokens_saved: AtomicI64,
}

impl Cache {
    /// `store == None` builds an in-memory LRU. `enabled_fn` overrides
    /// `cfg.enabled` so a settings toggle takes effect without a restart.
    pub fn new(
        mut cfg: Config,
        store: Option<Arc<dyn Store>>,
        enabled_fn: Option<EnabledFn>,
    ) -> Self {
        if cfg.max_entries == 0 {
            cfg.max_entries = 1000;
        }
        if cfg.ttl.is_zero() {
            cfg.ttl = Duration::from_secs(24 * 3600);
        }
        if cfg.similarity_threshold <= 0.0 {
            cfg.similarity_threshold = 0.95;
        }
        let store = store.unwrap_or_else(|| Arc::new(LruStore::new(cfg.max_entries, cfg.ttl)));
        Self {
            cfg,
            store,
            enabled_fn,
            hits: AtomicI64::new(0),
            misses: AtomicI64::new(0),
            tokens_saved: AtomicI64::new(0),
        }
    }

    pub fn store_ref(&self) -> &Arc<dyn Store> {
        &self.store
    }

    /// Start the store's background maintenance, once.
    pub fn start_janitor(&self) {
        self.store.start_janitor();
    }

    pub fn enabled(&self) -> bool {
        self.enabled_fn.as_ref().map_or(self.cfg.enabled, |f| f())
    }

    fn miss<T>(&self) -> Option<T> {
        self.misses.fetch_add(1, Ordering::Relaxed);
        None
    }

    /// Look the request up. A streamed request is never served from cache. Returns
    /// the entry and its similarity score (always 1.0: exact match only).
    pub fn lookup(&self, ctx: &LookupCtx, req: &Value) -> Option<(Entry, f64)> {
        if !self.enabled() || is_stream(req) {
            return None;
        }
        let cc = &ctx.cache_control;
        if cc.bypass || cc.force_refresh {
            return self.miss();
        }
        let key = build_cache_key(&ctx.session_id, req, &ctx.steer, &cc.namespace);
        if key.is_empty() {
            return self.miss();
        }
        let Some(entry) = self.store.get(&key) else {
            return self.miss();
        };
        let want = req.get("model").and_then(Value::as_str).unwrap_or_default();
        if !entry.model.is_empty() && !want.is_empty() && entry.model != want {
            return self.miss();
        }
        // The strictest lifetime wins: the cache's, the entry's, the request's.
        let mut ttl = self.cfg.ttl;
        for t in [entry.ttl, cc.ttl] {
            if !t.is_zero() && (ttl.is_zero() || t < ttl) {
                ttl = t;
            }
        }
        if !ttl.is_zero()
            && entry
                .stored_at
                .is_some_and(|at| (Utc::now() - at).to_std().is_ok_and(|age| age > ttl))
        {
            return self.miss();
        }
        self.hits.fetch_add(1, Ordering::Relaxed);
        let saved = estimate_tokens(&entry.response_body);
        self.tokens_saved.fetch_add(saved, Ordering::Relaxed);
        self.store.record_hit(&key, saved);
        Some((entry, 1.0))
    }

    /// Store a buffered response. Streams, empty bodies and `no-store` requests
    /// are skipped.
    pub fn store(
        &self,
        ctx: &LookupCtx,
        req: &Value,
        response_body: &[u8],
        content_type: &str,
    ) -> Result<(), String> {
        if !self.enabled() || is_stream(req) || response_body.is_empty() {
            return Ok(());
        }
        let cc = &ctx.cache_control;
        if cc.no_store {
            return Ok(());
        }
        let key = build_cache_key(&ctx.session_id, req, &ctx.steer, &cc.namespace);
        if key.is_empty() {
            return Ok(());
        }
        let entry = Entry {
            key: key.clone(),
            model: req
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            response_body: response_body.to_vec(),
            content_type: if content_type.is_empty() {
                "application/json".to_owned()
            } else {
                content_type.to_owned()
            },
            stored_at: Some(Utc::now()),
            ttl: cc.ttl,
            ..Entry::default()
        };
        self.store.put(&key, entry)
    }

    pub fn stats(&self) -> Stats {
        let (hits, misses) = (
            self.hits.load(Ordering::Relaxed),
            self.misses.load(Ordering::Relaxed),
        );
        let total = hits + misses;
        Stats {
            memory_entries: self.store.len(),
            db_entries: self.store.db_len(),
            hits,
            misses,
            hit_rate: if total > 0 {
                format!("{:.1}", hits as f64 / total as f64 * 100.0)
            } else {
                "0.0".to_owned()
            },
            tokens_saved: self.tokens_saved.load(Ordering::Relaxed),
        }
    }

    /// One page of entries, filtered and sorted for the dashboard. Returns the page
    /// and the total before paging.
    pub fn list_entries(
        &self,
        page: usize,
        limit: usize,
        search: &str,
        model: &str,
        sort_by: &str,
        sort_order: &str,
    ) -> (Vec<EntryMeta>, usize) {
        let (search, model) = (search.to_lowercase(), model.to_lowercase());
        let stamp = |t: DateTime<Utc>| t.to_rfc3339_opts(SecondsFormat::Secs, true);
        let mut rows: Vec<EntryMeta> = self
            .store
            .entries()
            .into_iter()
            .filter(|e| model.is_empty() || e.model.to_lowercase() == model)
            .filter(|e| search.is_empty() || e.key.to_lowercase().contains(&search))
            .map(|e| {
                let stored = e.stored_at.unwrap_or(DateTime::UNIX_EPOCH);
                EntryMeta {
                    id: e.key.clone(),
                    signature: e.key,
                    model: e.model,
                    hit_count: e.hit_count,
                    tokens_saved: e.tokens_saved,
                    created_at: stamp(stored),
                    expires_at: if self.cfg.ttl.is_zero() {
                        String::new()
                    } else {
                        stamp(stored + chrono::Duration::from_std(self.cfg.ttl).unwrap_or_default())
                    },
                }
            })
            .collect();
        let asc = sort_order == "asc";
        rows.sort_by(|a, b| {
            let ord = match sort_by {
                "hits" | "hit_count" => a.hit_count.cmp(&b.hit_count),
                "tokens_saved" => a.tokens_saved.cmp(&b.tokens_saved),
                "model" => a.model.cmp(&b.model),
                _ => a.created_at.cmp(&b.created_at),
            };
            if asc { ord } else { ord.reverse() }
        });
        let total = rows.len();
        let limit = if limit == 0 { 20 } else { limit };
        let page = if page == 0 { 1 } else { page };
        let start = (page - 1) * limit;
        if start >= total {
            return (Vec::new(), total);
        }
        let end = (start + limit).min(total);
        (rows[start..end].to_vec(), total)
    }

    pub fn delete_entry(&self, key: &str) -> bool {
        self.store.delete(key)
    }

    pub fn invalidate_by_model(&self, model: &str) -> usize {
        self.store.invalidate_by_model(model)
    }

    pub fn invalidate_by_model_and_prefix(&self, model: &str, key_prefix: &str) -> usize {
        self.store.invalidate_by_model_and_prefix(model, key_prefix)
    }

    pub fn invalidate_older_than(&self, age: Duration) -> usize {
        self.store.invalidate_older_than(age)
    }

    pub fn clear(&self) {
        self.store.clear();
    }

    pub fn len(&self) -> usize {
        self.store.len()
    }

    pub fn is_empty(&self) -> bool {
        self.store.is_empty()
    }

    pub fn close(&self) {
        self.store.close();
    }
}

fn is_stream(req: &Value) -> bool {
    req.get("stream").and_then(Value::as_bool).unwrap_or(false)
}

/// Tokens a hit saved: the response's own `usage.total_tokens`, else a quarter of
/// its byte length (at least one).
fn estimate_tokens(body: &[u8]) -> i64 {
    if body.is_empty() {
        return 0;
    }
    if let Some(total) = serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|v| v.pointer("/usage/total_tokens").and_then(Value::as_i64))
        .filter(|t| *t > 0)
    {
        return total;
    }
    (body.len() as i64 / 4).max(1)
}
