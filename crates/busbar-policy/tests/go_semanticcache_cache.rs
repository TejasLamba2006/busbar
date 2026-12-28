use busbar_policy::semanticcache::{
    Cache, CacheBackend, CacheControl, Config, Entry, LookupCtx, PersistentLruStore, Store,
    StoredRow,
};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

fn cfg(ttl: Duration, max: usize) -> Config {
    Config {
        enabled: true,
        ttl,
        max_entries: max,
        ..Config::default()
    }
}

fn req(model: &str, content: &str) -> Value {
    json!({"model": model, "messages": [{"role": "user", "content": content}]})
}

fn session(id: &str) -> LookupCtx {
    LookupCtx {
        session_id: id.into(),
        ..LookupCtx::default()
    }
}

fn with_cc(cc: CacheControl) -> LookupCtx {
    LookupCtx {
        cache_control: cc,
        ..LookupCtx::default()
    }
}

const JSON: &str = "application/json";

// go: internal/semanticcache/cache_test.go::TestSemanticCache_ExactMatch
#[test]
fn exact_match() {
    let cache = Cache::new(cfg(Duration::from_secs(3600), 10), None, None);
    let ctx = LookupCtx::default();
    let r = req("gpt-4o", "Hello world");
    assert!(
        cache.lookup(&ctx, &r).is_none(),
        "expected cache miss on empty cache"
    );
    let body =
        br#"{"id":"chatcmpl-1","choices":[{"message":{"role":"assistant","content":"Hi there"}}]}"#;
    cache.store(&ctx, &r, body, JSON).unwrap();
    let (entry, score) = cache
        .lookup(&ctx, &r)
        .expect("expected cache hit after store");
    assert_eq!(score, 1.0);
    assert_eq!(entry.response_body, body);
    // The returned bytes are an owned copy: mutating them cannot reach the cache.
    let mut entry = entry;
    entry.response_body[0] = b'X';
    let (entry2, _) = cache.lookup(&ctx, &r).unwrap();
    assert_ne!(
        entry2.response_body[0], b'X',
        "cache returned a shared reference"
    );
}

// go: internal/semanticcache/cache_test.go::TestSemanticCache_TenantIsolation
#[test]
fn tenant_isolation() {
    let cache = Cache::new(cfg(Duration::from_secs(3600), 10), None, None);
    let r = req("gpt-4o", "Private data query");
    let (a, b) = (session("user-a"), session("user-b"));
    cache
        .store(
            &a,
            &r,
            br#"{"id":"chatcmpl-a","content":"User A secret"}"#,
            JSON,
        )
        .unwrap();
    assert!(
        cache.lookup(&a, &r).is_some(),
        "user A should hit own cache"
    );
    assert!(
        cache.lookup(&b, &r).is_none(),
        "user B must not see user A's cached response"
    );
}

// go: internal/semanticcache/cache_test.go::TestSemanticCache_StreamBypass
#[test]
fn stream_bypass() {
    let cache = Cache::new(cfg(Duration::from_secs(3600), 10), None, None);
    let ctx = LookupCtx::default();
    let mut r = req("gpt-4o", "Stream query");
    r["stream"] = json!(true);
    cache.store(&ctx, &r, b"stream response", JSON).unwrap();
    assert_eq!(cache.len(), 0, "a stream request must not be stored");
    assert!(
        cache.lookup(&ctx, &r).is_none(),
        "a stream lookup must be bypassed"
    );
}

// go: internal/semanticcache/cache_test.go::TestSemanticCache_TTLExpiration
#[test]
fn ttl_expiration() {
    let cache = Cache::new(cfg(Duration::from_millis(30), 10), None, None);
    let ctx = LookupCtx::default();
    let r = req("gpt-4o", "Expiring query");
    cache.store(&ctx, &r, b"data", JSON).unwrap();
    assert!(cache.lookup(&ctx, &r).is_some(), "expected immediate hit");
    std::thread::sleep(Duration::from_millis(50));
    assert!(
        cache.lookup(&ctx, &r).is_none(),
        "expected a miss after the TTL"
    );
}

// go: internal/semanticcache/cache_test.go::TestSemanticCache_LRUEviction
#[test]
fn lru_eviction() {
    let cache = Cache::new(cfg(Duration::from_secs(3600), 2), None, None);
    let ctx = LookupCtx::default();
    let (r1, r2, r3) = (
        req("gpt-4o", "q1"),
        req("gpt-4o", "q2"),
        req("gpt-4o", "q3"),
    );
    cache.store(&ctx, &r1, b"r1", JSON).unwrap();
    cache.store(&ctx, &r2, b"r2", JSON).unwrap();
    cache.lookup(&ctx, &r1); // r1 is now the most recently used
    cache.store(&ctx, &r3, b"r3", JSON).unwrap();
    assert!(
        cache.lookup(&ctx, &r1).is_some(),
        "req1 should still be present"
    );
    assert!(
        cache.lookup(&ctx, &r2).is_none(),
        "req2 should have been evicted by LRU"
    );
    assert!(cache.lookup(&ctx, &r3).is_some(), "req3 should be present");
}

// go: internal/semanticcache/cache_test.go::TestSemanticCache_ConcurrentParallelAccess
#[test]
fn concurrent_parallel_access() {
    let cache = Arc::new(Cache::new(cfg(Duration::from_secs(3600), 100), None, None));
    let mut handles = Vec::new();
    for id in 0..50 {
        let c = cache.clone();
        handles.push(std::thread::spawn(move || {
            for j in 0..50 {
                let r = req("gpt-4o", &format!("concurrent query {}", j % 10));
                c.store(
                    &LookupCtx::default(),
                    &r,
                    format!("resp {id}-{j}").as_bytes(),
                    JSON,
                )
                .unwrap();
            }
        }));
        let c = cache.clone();
        handles.push(std::thread::spawn(move || {
            for j in 0..50 {
                let r = req("gpt-4o", &format!("concurrent query {}", j % 10));
                c.lookup(&LookupCtx::default(), &r);
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    assert!(
        cache.len() <= 100,
        "cache size {} exceeded max entries 100",
        cache.len()
    );
}

// go: internal/semanticcache/cache_test.go::TestSemanticCache_StatsAndListing
#[test]
fn stats_and_listing() {
    let cache = Cache::new(cfg(Duration::from_secs(3600), 10), None, None);
    let ctx = LookupCtx::default();
    let (r1, r2) = (req("gpt-4o", "hello"), req("claude-3-5", "world"));
    assert!(cache.lookup(&ctx, &r1).is_none());
    let s = cache.stats();
    assert_eq!((s.misses, s.hits), (1, 0), "{s:?}");

    let body = br#"{"id":"chatcmpl-1","usage":{"completion_tokens":20,"total_tokens":50}}"#;
    cache.store(&ctx, &r1, body, JSON).unwrap();
    cache.store(&ctx, &r2, body, JSON).unwrap();
    assert!(cache.lookup(&ctx, &r1).is_some(), "expected hit");
    let s = cache.stats();
    assert_eq!((s.hits, s.tokens_saved), (1, 50), "{s:?}");
    assert_eq!(s.hit_rate, "50.0");

    let (entries, total) = cache.list_entries(1, 10, "", "", "created_at", "desc");
    assert_eq!((total, entries.len()), (2, 2));
    let (by_model, total_model) = cache.list_entries(1, 10, "", "gpt-4o", "created_at", "desc");
    assert!(
        total_model == 1 && by_model.len() == 1 && by_model[0].model == "gpt-4o",
        "{by_model:?}"
    );

    assert_eq!(cache.invalidate_by_model("claude-3-5"), 1);
    assert_eq!(cache.len(), 1);
    assert!(
        cache.delete_entry(&by_model[0].id),
        "expected delete to succeed"
    );
    assert_eq!(cache.len(), 0);
}

// go: internal/semanticcache/cache_test.go::TestSemanticCache_InvalidateByModelAndPrefix
#[test]
fn invalidate_by_model_and_prefix() {
    let cache = Cache::new(cfg(Duration::from_secs(3600), 100), None, None);
    let put = |key: &str, model: &str| {
        cache
            .store_ref()
            .put(
                key,
                Entry {
                    key: key.into(),
                    model: model.into(),
                    response_body: br#"{"ok":true}"#.to_vec(),
                    stored_at: Some(chrono::Utc::now()),
                    ..Entry::default()
                },
            )
            .unwrap();
    };
    put("abcdef", "gpt-4o");
    put("abcghi", "GPT-4o");
    put("defabc", "claude-3-5");
    assert_eq!(
        cache.invalidate_by_model_and_prefix("", "abc"),
        2,
        "prefix-only"
    );
    assert_eq!(cache.len(), 1);
    assert_eq!(
        cache.invalidate_by_model_and_prefix("CLAUDE-3-5", ""),
        1,
        "model-only"
    );
    assert_eq!(cache.len(), 0);
    assert_eq!(
        cache.invalidate_by_model_and_prefix("gpt-4o", "abc"),
        0,
        "both filters"
    );
}

// go: internal/semanticcache/cache_control_test.go::TestCacheControl_BypassAndForceRefreshForceLookupMiss
#[test]
fn bypass_and_force_refresh_force_lookup_miss() {
    let cache = Cache::new(cfg(Duration::from_secs(3600), 10), None, None);
    let r = req("m", "hello");
    cache
        .store(&LookupCtx::default(), &r, br#"{"ok":1}"#, JSON)
        .unwrap();
    for cc in [
        CacheControl {
            bypass: true,
            ..CacheControl::default()
        },
        CacheControl {
            force_refresh: true,
            ..CacheControl::default()
        },
    ] {
        assert!(
            cache.lookup(&with_cc(cc.clone()), &r).is_none(),
            "{cc:?} served a hot entry"
        );
    }
}

// go: internal/semanticcache/cache_control_test.go::TestCacheControl_ForceRefreshStillStores
#[test]
fn force_refresh_still_stores() {
    let cache = Cache::new(cfg(Duration::from_secs(3600), 10), None, None);
    let r = req("m", "hello");
    let ctx = with_cc(CacheControl {
        force_refresh: true,
        ..CacheControl::default()
    });
    assert!(cache.lookup(&ctx, &r).is_none());
    cache.store(&ctx, &r, br#"{"ok":2}"#, JSON).unwrap();
    let (entry, _) = cache
        .lookup(&LookupCtx::default(), &r)
        .expect("fresh response not stored");
    assert_eq!(entry.response_body, br#"{"ok":2}"#);
}

// go: internal/semanticcache/cache_control_test.go::TestCacheControl_NoStoreSkipsStore
#[test]
fn no_store_skips_store() {
    let cache = Cache::new(cfg(Duration::from_secs(3600), 10), None, None);
    let r = req("m", "hello");
    let no_store = with_cc(CacheControl {
        no_store: true,
        ..CacheControl::default()
    });
    cache.store(&no_store, &r, br#"{"ok":1}"#, JSON).unwrap();
    assert!(
        cache.lookup(&LookupCtx::default(), &r).is_none(),
        "stored despite no-store"
    );
    cache
        .store(&LookupCtx::default(), &r, br#"{"ok":1}"#, JSON)
        .unwrap();
    assert!(
        cache.lookup(&no_store, &r).is_some(),
        "no-store must not block a lookup"
    );
}

// go: internal/semanticcache/cache_control_test.go::TestCacheControl_RequestTTLOverridesEntryLifetime
#[test]
fn request_ttl_overrides_entry_lifetime() {
    let cache = Cache::new(cfg(Duration::from_secs(3600), 10), None, None);
    let r = req("m", "hello");
    let ctx = with_cc(CacheControl {
        ttl: Duration::from_millis(50),
        ..CacheControl::default()
    });
    cache.store(&ctx, &r, br#"{"ok":1}"#, JSON).unwrap();
    std::thread::sleep(Duration::from_millis(80));
    assert!(
        cache.lookup(&LookupCtx::default(), &r).is_none(),
        "served past its per-request TTL"
    );
}

// go: internal/semanticcache/cache_control_test.go::TestCacheControl_RequestTTLLimitsEntryAge
#[test]
fn request_ttl_limits_entry_age() {
    let cache = Cache::new(cfg(Duration::from_secs(3600), 10), None, None);
    let r = req("m", "hello");
    cache
        .store(&LookupCtx::default(), &r, br#"{"ok":1}"#, JSON)
        .unwrap();
    std::thread::sleep(Duration::from_millis(60));
    let ctx = with_cc(CacheControl {
        ttl: Duration::from_millis(30),
        ..CacheControl::default()
    });
    assert!(
        cache.lookup(&ctx, &r).is_none(),
        "an entry older than the request TTL was served"
    );
}

struct NullBackend;

impl CacheBackend for NullBackend {
    fn load(&self, _: Option<&str>) -> Result<Vec<StoredRow>, String> {
        Ok(Vec::new())
    }
    fn upsert(&self, _: &StoredRow) -> Result<(), String> {
        Ok(())
    }
    fn delete(&self, _: &str) -> Result<(), String> {
        Ok(())
    }
    fn delete_all(&self) -> Result<(), String> {
        Ok(())
    }
    fn delete_by_model(&self, _: &str) -> Result<(), String> {
        Ok(())
    }
    fn delete_by_model_and_prefix(&self, _: &str, _: Option<&str>) -> Result<(), String> {
        Ok(())
    }
    fn delete_older_than(&self, _: &str) -> Result<(), String> {
        Ok(())
    }
    fn add_hit(&self, _: &str, _: i64) -> Result<(), String> {
        Ok(())
    }
    fn count(&self) -> Result<i64, String> {
        Ok(0)
    }
}

// go: internal/semanticcache/persistent_store_janitor_test.go::TestNewPersistentStoreDoesNotStartJanitorUntilAsked
#[test]
fn new_persistent_store_does_not_start_janitor_until_asked() {
    let store = PersistentLruStore::new(Some(Arc::new(NullBackend)), 10, Duration::from_secs(3600));
    assert!(
        !store.janitor_started(),
        "construction started the janitor: transient handlers would leak a thread each"
    );
    store.start_janitor();
    assert!(
        store.janitor_started(),
        "start_janitor did not start the janitor"
    );
    store.start_janitor(); // idempotent: a second boot path must not add one
    assert_eq!(store.janitor_count(), 1);
    store.close();
}
