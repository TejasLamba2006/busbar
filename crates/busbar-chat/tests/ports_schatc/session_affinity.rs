use std::time::Duration;

use busbar_chat::session_affinity::{normalize_model_family, SessionAffinityStore};

// go: internal/handlers/chat/session_affinity_test.go::TestSessionAffinityStore_BindGetEvict
#[test]
fn bind_get_and_evict_separate_models() {
    let store = busbar_chat::session_affinity::SessionAffinityStore::new(100, Duration::from_secs(3600));
    assert_eq!(store.get("codex", "gpt-5.6", "sess-1"), None);
    store.bind("codex", "gpt-5.6", "sess-1", "conn-a", false);
    assert_eq!(store.get("codex", "gpt-5.6", "sess-1").as_deref(), Some("conn-a"));
    store.bind("codex", "gpt-5-mini", "sess-1", "conn-b", false);
    assert_eq!(store.get("codex", "gpt-5-mini", "sess-1").as_deref(), Some("conn-b"));
    assert_eq!(store.get("codex", "gpt-5.6", "sess-1").as_deref(), Some("conn-a"));
    store.evict("codex", "gpt-5.6", "sess-1");
    assert_eq!(store.get("codex", "gpt-5.6", "sess-1"), None);
}

// go: internal/handlers/chat/session_affinity_test.go::TestSessionAffinityStore_EvictConnection
#[test]
fn evict_connection_removes_only_matching_accounts() {
    let store = SessionAffinityStore::default();
    store.bind("codex", "gpt-5.6", "sess-1", "conn-dead", false);
    store.bind("codex", "gpt-5.6", "sess-2", "conn-dead", false);
    store.bind("codex", "gpt-5.6", "sess-3", "conn-alive", false);
    store.evict_connection("conn-dead");
    assert_eq!(store.get("codex", "gpt-5.6", "sess-1"), None);
    assert_eq!(store.get("codex", "gpt-5.6", "sess-2"), None);
    assert_eq!(store.get("codex", "gpt-5.6", "sess-3").as_deref(), Some("conn-alive"));
}

// go: internal/handlers/chat/session_affinity_test.go::TestSessionAffinityStore_PinnedBindingSurvivesPark
#[test]
fn pinned_owner_survives_park_and_ttl_but_regular_bindings_do_not() {
    let store = SessionAffinityStore::new(100, Duration::from_millis(1));
    store.bind("free-pi", "deepseek/deepseek-v4-flash", "sess-long", "fp-a", true);
    store.evict_connection("fp-a");
    std::thread::sleep(Duration::from_millis(5));
    assert_eq!(store.get("free-pi", "deepseek/deepseek-v4-flash", "sess-long").as_deref(), Some("fp-a"));
    store.bind("deepseek", "deepseek-chat", "sess-other", "fp-a", false);
    store.evict_connection("fp-a");
    assert_eq!(store.get("deepseek", "deepseek-chat", "sess-other"), None);
}

// go: internal/handlers/chat/session_affinity_test.go::TestSessionAffinityStore_TTLExpirationAndCapacity
#[test]
fn expires_bindings_and_evicts_oldest_at_capacity() {
    let store = SessionAffinityStore::new(2, Duration::from_millis(100));
    store.bind("codex", "m1", "s1", "c1", false);
    std::thread::sleep(Duration::from_millis(5));
    store.bind("codex", "m1", "s2", "c2", false);
    std::thread::sleep(Duration::from_millis(5));
    store.bind("codex", "m1", "s3", "c3", false);
    assert_eq!(store.get("codex", "m1", "s1"), None);
    assert_eq!(store.get("codex", "m1", "s2").as_deref(), Some("c2"));
    let expiring = SessionAffinityStore::new(2, Duration::from_millis(1));
    expiring.bind("codex", "m1", "s3", "c3", false);
    std::thread::sleep(Duration::from_millis(5));
    assert_eq!(expiring.get("codex", "m1", "s3"), None);
}

// go: internal/handlers/chat/session_affinity_test.go::TestNormalizeModelFamily
#[test]
fn normalizes_model_family_tokens() {
    let cases = [
        ("gemini-2.5-pro", "pro"), ("gemini-2.5-flash", "flash"),
        ("gemini-3-pro-preview", "pro"), ("google/gemini-1.5-flash-latest", "flash"),
        ("claude-3-5-sonnet-20241022", "sonnet"), ("anthropic/claude-3-5-haiku", "haiku"),
        ("claude-3-opus", "opus"), ("gpt-4o-mini", "mini"), ("o3-mini", "mini"),
        ("gpt-4o", "gpt-4o"), ("deepseek-reasoner", "deepseek-reasoner"), ("", "default"),
    ];
    for (model, expected) in cases {
        assert_eq!(normalize_model_family(model), expected);
    }
}

// go: internal/handlers/chat/session_affinity_test.go::TestHashSessionID_BoundedKey
#[test]
fn long_session_ids_remain_selectable_after_hashing() {
    let short = "sess-normal-123";
    let store = SessionAffinityStore::default();
    store.bind("codex", "gpt-4o", short, "conn-short", false);
    assert_eq!(store.get("codex", "gpt-4o", short).as_deref(), Some("conn-short"));
    let long = format!("sess-{}", "abcdefghijklmnopqrstuvwxyz0123456789".repeat(30));
    store.bind("codex", "gpt-4o", &long, "conn-long", false);
    assert_eq!(store.get("codex", "gpt-4o", &long).as_deref(), Some("conn-long"));
}

