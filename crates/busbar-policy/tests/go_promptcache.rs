use std::time::Duration;

use busbar_policy::promptcache::{
    Cache, Config, DEFAULT_MAX_BYTES, DEFAULT_MAX_ENTRY_BYTES, hash_request,
};

const BODY: &[u8] = br#"{"model":"m","messages":[{"role":"user","content":"hi"}]}"#;

// go: internal/promptcache/cache_test.go::TestHashRequestDeterministic
#[test]
fn hash_request_is_deterministic() {
    let first = hash_request("m", BODY, &[]).expect("cacheable request");
    assert!(!first.is_empty());
    for _ in 0..50 {
        assert_eq!(
            hash_request("m", BODY, &[]).as_deref(),
            Some(first.as_str())
        );
    }
}

// go: internal/promptcache/cache_test.go::TestHashRequestIgnoresIrrelevantFields
#[test]
fn hash_ignores_irrelevant_fields() {
    let a = br#"{"messages":[{"role":"user","content":"hi"}],"stream":true,"user":"x"}"#;
    let b = br#"{"messages":[{"role":"user","content":"hi"}],"stream":false,"user":"y"}"#;
    assert_eq!(hash_request("m", a, &[]), hash_request("m", b, &[]));
}

// go: internal/promptcache/cache_test.go::TestHashRequestDistinguishesRelevantFields
#[test]
fn hash_distinguishes_relevant_fields() {
    let base = br#"{"messages":[{"role":"user","content":"hi"}]}"#;
    let key = hash_request("m", base, &[]).expect("base request");
    for variant in [
        br#"{"messages":[{"role":"user","content":"hi"}],"temperature":0.5}"#.as_slice(),
        br#"{"messages":[{"role":"user","content":"hi"}],"top_p":0.9}"#,
        br#"{"messages":[{"role":"user","content":"hi"}],"max_tokens":100}"#,
        br#"{"system":"be terse","messages":[{"role":"user","content":"hi"}]}"#,
        br#"{"messages":[{"role":"user","content":"hi"}],"tools":[{"type":"function"}]}"#,
    ] {
        assert_ne!(
            hash_request("m", variant, &[]).as_deref(),
            Some(key.as_str())
        );
    }
    assert_ne!(hash_request("other", base, &[]), Some(key));
}

// go: internal/promptcache/cache_test.go::TestHashRequestRejectsUncacheable
#[test]
fn hash_rejects_uncacheable_requests() {
    for body in [
        &b"{not json"[..],
        &br#"{"model":"m"}"#[..],
        &br#"{"messages":[]}"#[..],
        &br#"{"messages":null}"#[..],
    ] {
        assert!(hash_request("m", body, &[]).is_none());
    }
    assert!(hash_request("m", &[], &[]).is_none());
}

// go: internal/promptcache/cache_test.go::TestGetSetRoundTrip
#[test]
fn get_set_round_trip() {
    let mut cache = Cache::new(Config::default());
    let key = hash_request("m", BODY, &[]).expect("cacheable request");
    cache.set(
        key.clone(),
        "m".into(),
        "application/json".into(),
        200,
        b"response".to_vec(),
        false,
    );
    let entry = cache.get(&key).expect("stored response");
    assert_eq!(entry.body, b"response");
    assert_eq!(entry.status_code, 200);
    assert_eq!(entry.model, "m");
    assert!(cache.get("missing").is_none());
}

// go: internal/promptcache/cache_test.go::TestSetRejectsEmptyAndOversized
#[test]
fn set_rejects_empty_and_oversized_bodies_but_accepts_exact_limit() {
    let mut cache = Cache::new(Config {
        capacity: 10,
        ttl: Duration::from_secs(60),
        max_bytes: 1024,
        max_entry_bytes: 100,
        ..Config::default()
    });
    cache.set(
        "empty".into(),
        "m".into(),
        "json".into(),
        200,
        Vec::new(),
        false,
    );
    cache.set(
        "big".into(),
        "m".into(),
        "json".into(),
        200,
        vec![0; 101],
        false,
    );
    assert_eq!(cache.stats_detail().0, 0);
    cache.set(
        "exact".into(),
        "m".into(),
        "json".into(),
        200,
        vec![0; 100],
        false,
    );
    assert_eq!(cache.stats_detail().0, 1);
}

// go: internal/promptcache/cache_test.go::TestByteBudgetEvictsLeastRecentlyUsed
#[test]
fn byte_budget_evicts_lru() {
    let mut cache = Cache::new(Config {
        capacity: 100,
        ttl: Duration::from_secs(60),
        max_bytes: 300,
        max_entry_bytes: 100,
        ..Config::default()
    });
    for i in 0..5 {
        cache.set(
            format!("k{i}"),
            "m".into(),
            "json".into(),
            200,
            vec![0; 100],
            false,
        );
    }
    let (entries, bytes, max, _, _) = cache.stats_detail();
    assert_eq!(entries, 3);
    assert!(bytes <= max);
    assert!(cache.get("k0").is_none());
    assert!(cache.get("k1").is_none());
    for key in ["k2", "k3", "k4"] {
        assert!(cache.get(key).is_some(), "{key} should remain cached");
    }
}

// go: internal/promptcache/cache_test.go::TestByteBudgetTracksUpdates
#[test]
fn byte_budget_tracks_replacement_updates() {
    let mut cache = Cache::new(Config {
        capacity: 100,
        ttl: Duration::from_secs(60),
        max_bytes: 250,
        max_entry_bytes: 100,
        ..Config::default()
    });
    cache.set(
        "k".into(),
        "m".into(),
        "json".into(),
        200,
        vec![0; 100],
        false,
    );
    cache.set(
        "k".into(),
        "m".into(),
        "json".into(),
        200,
        vec![0; 50],
        false,
    );
    assert_eq!(cache.stats_detail().1, 50);
    for key in ["a", "b"] {
        cache.set(
            key.into(),
            "m".into(),
            "json".into(),
            200,
            vec![0; 100],
            false,
        );
    }
    assert_eq!(cache.stats_detail().0, 3);
}

// go: internal/promptcache/cache_test.go::TestEntryCountBudgetStillApplies
#[test]
fn entry_count_budget_evicts() {
    let mut cache = Cache::new(Config {
        capacity: 2,
        ttl: Duration::from_secs(60),
        max_bytes: 1 << 20,
        max_entry_bytes: 1024,
        ..Config::default()
    });
    for i in 0..5 {
        cache.set(
            format!("k{i}"),
            "m".into(),
            "json".into(),
            200,
            vec![b'x'],
            false,
        );
    }
    assert_eq!(cache.stats_detail().0, 2);
}

// go: internal/promptcache/cache_test.go::TestMaxEntryBytesClampedToTotalBudget
#[test]
fn entry_cap_is_clamped_to_total_budget() {
    let cache = Cache::new(Config {
        capacity: 10,
        ttl: Duration::from_secs(60),
        max_bytes: 100,
        max_entry_bytes: 10_000,
        ..Config::default()
    });
    assert_eq!(cache.max_entry_bytes(), 100);
}

// go: internal/promptcache/cache_test.go::TestTTLExpiresEntry
#[test]
fn ttl_expires_and_removes_entry() {
    let mut cache = Cache::new(Config {
        capacity: 10,
        ttl: Duration::from_millis(30),
        ..Config::default()
    });
    cache.set(
        "k".into(),
        "m".into(),
        "json".into(),
        200,
        b"body".to_vec(),
        false,
    );
    assert!(cache.get("k").is_some());
    std::thread::sleep(Duration::from_millis(60));
    assert!(cache.get("k").is_none());
    assert_eq!(cache.stats_detail().0, 0);
}

// go: internal/promptcache/cache_test.go::TestClear
#[test]
fn clear_resets_entries_and_bytes() {
    let mut cache = Cache::new(Config::default());
    for key in ["a", "b"] {
        cache.set(
            key.into(),
            "m".into(),
            "json".into(),
            200,
            vec![b'x'],
            false,
        );
    }
    cache.clear();
    let (entries, bytes, _, _, _) = cache.stats_detail();
    assert_eq!((entries, bytes), (0, 0));
}

// go: internal/promptcache/cache_test.go::TestStatsCountsHitsAndMisses
#[test]
fn stats_count_hits_and_misses() {
    let mut cache = Cache::new(Config::default());
    cache.set(
        "k".into(),
        "m".into(),
        "json".into(),
        200,
        vec![b'x'],
        false,
    );
    cache.get("k");
    cache.get("k");
    cache.get("absent");
    let (_, hits, misses) = cache.stats();
    assert_eq!((hits, misses), (2, 1));
}

// go: internal/promptcache/cache_test.go::TestDefaultConfig
#[test]
fn defaults_match_upstream() {
    let config = Config::default();
    assert!(config.enabled);
    assert_eq!(config.max_bytes, DEFAULT_MAX_BYTES);
    assert_eq!(config.max_entry_bytes, DEFAULT_MAX_ENTRY_BYTES);
}

// go: internal/promptcache/cache_test.go::TestConcurrentAccess
#[test]
fn concurrent_access_preserves_accounting() {
    use std::sync::{Arc, Mutex};
    let cache = Arc::new(Mutex::new(Cache::new(Config {
        capacity: 50,
        ttl: Duration::from_secs(60),
        max_bytes: 4096,
        max_entry_bytes: 512,
        ..Config::default()
    })));
    let threads = (0..20)
        .map(|index| {
            let cache = Arc::clone(&cache);
            std::thread::spawn(move || {
                let key = format!("k{}", index % 5);
                for _ in 0..50 {
                    let mut cache = cache.lock().unwrap();
                    cache.set(
                        key.clone(),
                        "m".into(),
                        "application/json".into(),
                        200,
                        vec![b'x'; index % 50 + 1],
                        false,
                    );
                    cache.get(&key);
                    cache.stats_detail();
                }
            })
        })
        .collect::<Vec<_>>();
    for thread in threads {
        thread.join().unwrap();
    }
    let cache = cache.lock().unwrap();
    let (entries, bytes, max, _, _) = cache.stats_detail();
    assert!(bytes >= 0 && bytes <= max);
    assert!(entries <= 50);
}

// go: internal/promptcache/cache_test.go::TestHashRequestSeparatesSteer
#[test]
fn hash_separates_steer() {
    let plain = hash_request("m", BODY, &[]).expect("base key");
    let deepseek = hash_request("m", BODY, br#"{"ignore":["deepseek"]}"#).expect("steered key");
    let groq = hash_request("m", BODY, br#"{"ignore":["groq"]}"#).expect("steered key");
    assert_ne!(plain, deepseek);
    assert_ne!(plain, groq);
    assert_ne!(deepseek, groq);
}

#[test]
fn every_field_that_changes_the_answer_changes_the_key() {
    let base = br#"{"messages":[{"role":"user","content":"hi"}]}"#;
    let key = hash_request("m", base, &[]).expect("base request");
    for field in [
        r#""response_format":{"type":"json_object"}"#,
        r#""stop":["x"]"#,
        r#""seed":7"#,
        r#""tool_choice":"none""#,
        r#""frequency_penalty":1.5"#,
        r#""reasoning_effort":"high""#,
    ] {
        let body = format!(r#"{{"messages":[{{"role":"user","content":"hi"}}],{field}}}"#);
        assert_ne!(
            hash_request("m", body.as_bytes(), &[]).as_deref(),
            Some(key.as_str()),
            "{field}"
        );
    }
    // Key order, whitespace and caller bookkeeping do not split the cache.
    let same = br#"{ "metadata": {"user_id": "u1"}, "stream": true,
        "messages": [{"content": "hi", "role": "user"}] }"#;
    assert_eq!(hash_request("m", same, &[]), Some(key));
}

