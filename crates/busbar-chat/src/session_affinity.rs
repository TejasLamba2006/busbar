use std::collections::HashMap;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use sha2::{Digest, Sha256};

const DEFAULT_CAPACITY: usize = 10_000;
const DEFAULT_TTL: Duration = Duration::from_secs(2 * 60 * 60);

struct Binding {
    connection_id: String,
    last_seen: Instant,
    pinned: bool,
}

/// Bounded account stickiness for client conversations, matching Go's `SessionAffinityStore`.
pub struct SessionAffinityStore {
    entries: Mutex<HashMap<String, Binding>>,
    capacity: usize,
    ttl: Duration,
}

impl Default for SessionAffinityStore {
    fn default() -> Self {
        Self::new(DEFAULT_CAPACITY, DEFAULT_TTL)
    }
}

impl SessionAffinityStore {
    pub fn new(capacity: usize, ttl: Duration) -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
            capacity: capacity.max(1),
            ttl: if ttl.is_zero() { DEFAULT_TTL } else { ttl },
        }
    }

    pub fn get(&self, provider: &str, model: &str, session_id: &str) -> Option<String> {
        if session_id.is_empty() {
            return None;
        }
        let key = affinity_key(provider, model, session_id);
        let mut entries = self.entries.lock();
        let binding = entries.get_mut(&key)?;
        if !binding.pinned && binding.last_seen.elapsed() > self.ttl {
            entries.remove(&key);
            return None;
        }
        binding.last_seen = Instant::now();
        Some(binding.connection_id.clone())
    }

    pub fn bind(
        &self,
        provider: &str,
        model: &str,
        session_id: &str,
        connection_id: &str,
        pinned: bool,
    ) {
        if session_id.is_empty() || connection_id.is_empty() {
            return;
        }
        let key = affinity_key(provider, model, session_id);
        let mut entries = self.entries.lock();
        if let Some(binding) = entries.get_mut(&key) {
            if binding.pinned {
                binding.last_seen = Instant::now();
                return;
            }
            binding.connection_id = connection_id.to_owned();
            binding.last_seen = Instant::now();
            binding.pinned = pinned;
            return;
        }
        if entries.len() >= self.capacity
            && let Some(oldest) = entries
                .iter()
                .min_by_key(|(_, binding)| binding.last_seen)
                .map(|(key, _)| key.clone())
        {
            entries.remove(&oldest);
        }
        entries.insert(
            key,
            Binding {
                connection_id: connection_id.to_owned(),
                last_seen: Instant::now(),
                pinned,
            },
        );
    }

    pub fn evict(&self, provider: &str, model: &str, session_id: &str) {
        if session_id.is_empty() {
            return;
        }
        let key = affinity_key(provider, model, session_id);
        let mut entries = self.entries.lock();
        if !entries.get(&key).is_some_and(|binding| binding.pinned) {
            entries.remove(&key);
        }
    }

    pub fn evict_connection(&self, connection_id: &str) {
        let mut entries = self.entries.lock();
        entries.retain(|_, binding| binding.pinned || binding.connection_id != connection_id);
    }
}

pub(crate) fn affinity_key(provider: &str, model: &str, session_id: &str) -> String {
    let session = session_id.trim();
    let session = if session.len() > 64 {
        hex::encode(Sha256::digest(session.as_bytes()))
    } else {
        session.to_owned()
    };
    format!(
        "{}:{}:{}",
        provider.trim().to_ascii_lowercase(),
        normalize_model_family(model),
        session
    )
}

pub fn normalize_model_family(model: &str) -> String {
    let model = model.trim().to_ascii_lowercase();
    let model = model.split_once('/').map_or(model.as_str(), |(_, rest)| rest);
    if model.is_empty() {
        return "default".into();
    }
    for token in ["haiku", "opus", "sonnet", "flash", "pro", "mini"] {
        if model
            .split(['-', '_', '.', '/', ':'])
            .any(|part| part == token)
        {
            return token.into();
        }
    }
    model.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    // go: internal/handlers/chat/session_affinity_test.go::TestSessionAffinityStore_BindGetEvict
    #[test]
    fn session_affinity_bind_get_evict_and_separates_models() {
        let store = SessionAffinityStore::new(100, Duration::from_secs(3600));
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
    fn pinned_owner_survives_account_park_and_idle_expiry() {
        let store = SessionAffinityStore::new(100, Duration::from_millis(1));
        store.bind("free-pi", "deepseek/deepseek-v4-flash", "sess-long", "fp-a", true);
        assert_eq!(store.get("free-pi", "deepseek/deepseek-v4-flash", "sess-long").as_deref(), Some("fp-a"));
        store.evict_connection("fp-a");
        std::thread::sleep(Duration::from_millis(5));
        assert_eq!(store.get("free-pi", "deepseek/deepseek-v4-flash", "sess-long").as_deref(), Some("fp-a"));
        store.bind("deepseek", "deepseek-chat", "sess-other", "fp-a", false);
        store.evict_connection("fp-a");
        assert_eq!(store.get("deepseek", "deepseek-chat", "sess-other"), None);
    }

    // go: internal/handlers/chat/session_affinity_test.go::TestSessionAffinityStore_TTLExpirationAndCapacity
    #[test]
    fn affinity_store_expires_and_evicts_oldest_at_capacity() {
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
            ("gemini-2.5-pro", "pro"),
            ("gemini-2.5-flash", "flash"),
            ("gemini-3-pro-preview", "pro"),
            ("google/gemini-1.5-flash-latest", "flash"),
            ("claude-3-5-sonnet-20241022", "sonnet"),
            ("anthropic/claude-3-5-haiku", "haiku"),
            ("claude-3-opus", "opus"),
            ("gpt-4o-mini", "mini"),
            ("o3-mini", "mini"),
            ("gpt-4o", "gpt-4o"),
            ("deepseek-reasoner", "deepseek-reasoner"),
            ("", "default"),
        ];
        for (model, expected) in cases {
            assert_eq!(normalize_model_family(model), expected, "{model}");
        }
    }

    // go: internal/handlers/chat/session_affinity_test.go::TestHashSessionID_BoundedKey
    #[test]
    fn long_session_ids_are_hashed_to_bounded_affinity_keys() {
        let short = "sess-normal-123";
        assert_eq!(affinity_key("codex", "gpt-4o", short), format!("codex:gpt-4o:{short}"));
        let long = format!("sess-{}", "abcdefghijklmnopqrstuvwxyz0123456789".repeat(30));
        let key = affinity_key("codex", "gpt-4o", &long);
        assert!(key.len() <= 120, "key length {}", key.len());
        assert_eq!(key.rsplit(':').next().unwrap().len(), 64);
    }

    // go: internal/handlers/chat/session_affinity_test.go::TestIsAffinityEligibleStrategy
    #[test]
    fn affinity_participates_only_in_supported_rotation_strategies() {
        for (strategy, eligible) in [
            ("round-robin", true),
            ("roundrobin", true),
            ("sticky", true),
            ("random", false),
            ("none", false),
            ("", false),
        ] {
            assert_eq!(
                crate::connections::affinity_kind(
                    &busbar_db::settings::ProviderStrategy {
                        rotate_strategy: strategy.into(),
                        ..Default::default()
                    },
                    "unregistered-provider",
                )
                .is_some(),
                eligible,
                "{strategy:?}",
            );
        }
    }

    #[test]
    fn conversation_models_share_only_their_family_binding() {
        let store = SessionAffinityStore::default();
        store.bind(
            "anthropic",
            "claude-3-5-sonnet-20241022",
            "sess-a",
            "conn-a",
            false,
        );
        assert_eq!(
            store
                .get("ANTHROPIC", "claude-sonnet-4-20250514", "sess-a")
                .as_deref(),
            Some("conn-a")
        );
        assert_eq!(
            store.get("anthropic", "claude-3-haiku-20240307", "sess-a"),
            None
        );
    }

    #[test]
    fn eviction_preserves_pinned_owner_and_removes_regular_bindings() {
        let store = SessionAffinityStore::default();
        store.bind("deepseek", "chat", "ordinary", "conn-a", false);
        store.bind("free-pi", "flash", "pinned", "conn-a", true);
        store.evict_connection("conn-a");
        assert_eq!(store.get("deepseek", "chat", "ordinary"), None);
        assert_eq!(
            store.get("free-pi", "flash", "pinned").as_deref(),
            Some("conn-a")
        );
    }
}
