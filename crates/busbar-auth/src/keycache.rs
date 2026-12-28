//! Bounded, TTL'd verification cache keyed by an API key's lookup hash (Go `keikey.Cache`).
//!
//! Argon2id at 64 MiB is too expensive to run on every request, so a verified key is
//! remembered for a short window. The TTL bounds how long a revoked key can still authenticate;
//! policy writes call [`Cache::invalidate_where`] to cut that window to zero.

use std::{
    collections::{HashMap, VecDeque},
    sync::Mutex,
    time::{Duration, Instant},
};

pub const CACHE_CAPACITY: usize = 256;
pub const CACHE_TTL: Duration = Duration::from_secs(5);

struct Inner<V> {
    entries: HashMap<String, (Instant, V)>,
    /// Insertion order, so eviction drops the oldest entry first.
    order: VecDeque<String>,
}

pub struct Cache<V> {
    inner: Mutex<Inner<V>>,
    ttl: Duration,
    max: usize,
}

impl<V: Clone> Cache<V> {
    /// A zero TTL or capacity falls back to the package defaults.
    pub fn new(ttl: Duration, capacity: usize) -> Self {
        Self {
            inner: Mutex::new(Inner {
                entries: HashMap::new(),
                order: VecDeque::new(),
            }),
            ttl: if ttl.is_zero() { CACHE_TTL } else { ttl },
            max: if capacity == 0 {
                CACHE_CAPACITY
            } else {
                capacity
            },
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner<V>> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn ttl(&self) -> Duration {
        self.ttl
    }

    pub fn capacity(&self) -> usize {
        self.max
    }

    pub fn get(&self, lookup_hash: &str) -> Option<V> {
        if lookup_hash.is_empty() {
            return None;
        }
        let mut inner = self.lock();
        match inner.entries.get(lookup_hash) {
            Some((stored, value)) if stored.elapsed() < self.ttl => Some(value.clone()),
            Some(_) => {
                inner.remove(lookup_hash);
                None
            }
            None => None,
        }
    }

    /// Drops expired entries and, when still over capacity, the oldest ones.
    pub fn set(&self, lookup_hash: &str, value: V) {
        if lookup_hash.is_empty() {
            return;
        }
        let mut inner = self.lock();
        if !inner.entries.contains_key(lookup_hash) {
            inner.order.push_back(lookup_hash.to_owned());
        }
        inner
            .entries
            .insert(lookup_hash.to_owned(), (Instant::now(), value));
        let ttl = self.ttl;
        let Inner { entries, order } = &mut *inner;
        order.retain(|key| match entries.get(key) {
            Some((stored, _)) if stored.elapsed() < ttl => true,
            Some(_) => {
                entries.remove(key);
                false
            }
            None => false,
        });
        while entries.len() > self.max {
            let Some(oldest) = order.pop_front() else {
                break;
            };
            entries.remove(&oldest);
        }
    }

    /// Entries currently held, expired ones included.
    pub fn len(&self) -> usize {
        self.lock().entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Drops every entry whose value matches, e.g. all cached rows of one API key id.
    pub fn invalidate_where(&self, matches: impl Fn(&V) -> bool) {
        let mut inner = self.lock();
        let doomed = inner
            .entries
            .iter()
            .filter(|(_, (_, value))| matches(value))
            .map(|(key, _)| key.clone())
            .collect::<Vec<_>>();
        for key in doomed {
            inner.remove(&key);
        }
    }
}

impl<V> Inner<V> {
    fn remove(&mut self, key: &str) {
        self.entries.remove(key);
        self.order.retain(|k| k != key);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use busbar_db::repo::{api_key_lookup_hash, hash_api_key, verify_api_key};

    use super::*;

    // go: internal/keikey/apikey_test.go::TestLookupHash
    #[test]
    fn lookup_hash_is_sha256_hex() {
        let got = api_key_lookup_hash("sk-abc123");
        assert_eq!(got.len(), 64);
        assert_eq!(
            got,
            "0a2f6ba7b3d4973643557c2bbae4f2f717b3f1d1baf8d730db9272ae6d4824ab"
        );
        assert_ne!(
            api_key_lookup_hash("sk-abc123"),
            api_key_lookup_hash("sk-abc124")
        );
    }

    // go: internal/keikey/apikey_test.go::TestHashVerifyRoundTrip
    #[test]
    fn hash_verify_round_trip() {
        let secret = "sk-test-0123456789abcdef";
        let encoded = hash_api_key(secret).unwrap();
        for part in ["$argon2id$", "v=19", "m=65536", "t=3", "p=4"] {
            assert!(encoded.contains(part), "verifier {encoded} missing {part}");
        }
        assert!(!encoded.contains(secret));
        assert!(verify_api_key(secret, &encoded));
        assert!(!verify_api_key("sk-test-0123456789abcdeee", &encoded));
    }

    // go: internal/keikey/apikey_test.go::TestHashIsSalted
    #[test]
    fn hash_is_salted() {
        let a = hash_api_key("sk-same").unwrap();
        let b = hash_api_key("sk-same").unwrap();
        assert_ne!(a, b, "salt is not random");
        assert!(verify_api_key("sk-same", &a) && verify_api_key("sk-same", &b));
    }

    // go: internal/keikey/apikey_test.go::TestVerifyMalformed
    #[test]
    fn verify_malformed() {
        for encoded in [
            "",
            "deadbeef",
            "$argon2i$v=19$m=65536,t=3,p=4$c2FsdA$aGFzaA",
            "$argon2id$v=19$m=65536,t=3,p=4$c2FsdA",
            "$argon2id$v=19$m=65536,t=3,p=4$!!!$aGFzaA",
            "$argon2id$v=19$m=abc$c2FsdA$aGFzaA",
            "$argon2id$$c2FsdA$aGFzaA",
        ] {
            assert!(
                !verify_api_key("sk-x", encoded),
                "malformed verifier accepted: {encoded}"
            );
        }
    }

    // go: internal/keikey/apikey_test.go::TestCacheGetSetAndTTL
    #[test]
    fn cache_get_set_and_ttl() {
        let cache = Cache::new(Duration::from_millis(30), 4);
        assert!(cache.get("missing").is_none());
        cache.set("a", "valueA");
        assert_eq!(cache.get("a"), Some("valueA"));
        std::thread::sleep(Duration::from_millis(60));
        assert!(cache.get("a").is_none(), "expired entry still returned");
        assert_eq!(cache.len(), 0, "expired entry not evicted");
    }

    // go: internal/keikey/apikey_test.go::TestCacheCapacityEvictsOldest
    #[test]
    fn cache_capacity_evicts_oldest() {
        let cache = Cache::new(Duration::from_secs(60), 2);
        cache.set("first", 1);
        cache.set("second", 2);
        cache.set("third", 3);
        assert!(
            cache.get("first").is_none(),
            "oldest entry survived past capacity"
        );
        assert!(cache.get("third").is_some());
        assert!(cache.len() <= 2);
    }

    // go: internal/keikey/apikey_test.go::TestCacheZeroArgsUseDefaults
    #[test]
    fn cache_zero_args_use_defaults() {
        let cache = Cache::<u8>::new(Duration::ZERO, 0);
        assert_eq!((cache.ttl(), cache.capacity()), (CACHE_TTL, CACHE_CAPACITY));
    }

    // go: internal/keikey/apikey_test.go::TestCacheOverwriteDoesNotGrowOrder
    #[test]
    fn cache_overwrite_does_not_grow_order() {
        let cache = Cache::new(Duration::from_secs(60), 4);
        for i in 0..10 {
            cache.set("same", i);
        }
        assert_eq!(cache.len(), 1);
        assert_eq!(cache.get("same"), Some(9));
        assert_eq!(cache.lock().order.len(), 1);
    }

    // go: internal/keikey/apikey_test.go::TestCacheConcurrentAccess
    #[test]
    fn cache_concurrent_access() {
        let cache = Arc::new(Cache::new(Duration::from_secs(60), 64));
        let workers = (0..32)
            .map(|i| {
                let cache = cache.clone();
                std::thread::spawn(move || {
                    let key = api_key_lookup_hash(&"k".repeat(i + 1));
                    for _ in 0..50 {
                        cache.set(&key, i);
                        cache.get(&key);
                    }
                })
            })
            .collect::<Vec<_>>();
        for worker in workers {
            worker.join().unwrap();
        }
        assert!(
            cache.len() <= 64,
            "cache exceeded capacity under concurrency"
        );
    }

    // go: internal/keikey/apikey_test.go::TestNilCacheIsSafe
    #[test]
    fn empty_lookup_hash_is_ignored() {
        // Rust has no nil receiver; the equivalent safe-misuse case is the empty key Go also guards.
        let cache = Cache::new(Duration::from_secs(60), 4);
        cache.set("", 1);
        assert!(cache.get("").is_none());
        assert!(cache.is_empty());
    }

    #[test]
    fn invalidate_where_drops_matching_rows_only() {
        let cache = Cache::new(Duration::from_secs(60), 8);
        cache.set("a", ("id-1", 1));
        cache.set("b", ("id-2", 2));
        cache.set("c", ("id-1", 3));
        cache.invalidate_where(|(id, _)| *id == "id-1");
        assert!(cache.get("a").is_none() && cache.get("c").is_none());
        assert_eq!(cache.get("b"), Some(("id-2", 2)));
        assert_eq!(cache.lock().order.len(), 1);
    }
}
