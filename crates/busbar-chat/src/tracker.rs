use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use busbar_db::repo::Repo;
use busbar_policy::usagetracker::{BreakerSnapshot, RecentRequest, StreamPayload, Tracker};
use serde_json::Value;
use tokio::sync::broadcast;

const RING_SEED_LIMIT: i64 = 50;

#[derive(Clone)]
pub struct LiveTracker {
    tracker: Arc<Mutex<Tracker>>,
    updates: broadcast::Sender<LiveUpdate>,
    breaker_status: Arc<Mutex<Option<BreakerStatusFn>>>,
    running: Arc<Mutex<RunningSet>>,
}

#[derive(Default)]
struct RunningSet {
    next: u64,
    requests: BTreeMap<u64, RunningRequest>,
}

/// One request still being served, as the timeline draws it.
#[derive(Clone, Debug)]
pub struct RunningRequest {
    /// Set by [`LiveTracker::start_running`].
    pub id: u64,
    pub started_ms: i64,
    pub provider: String,
    pub model: String,
    pub connection_id: String,
    pub api_key_id: String,
}

/// Drops the request from the running set.
pub struct RunningGuard {
    running: Arc<Mutex<RunningSet>>,
    id: u64,
}

impl Drop for RunningGuard {
    fn drop(&mut self) {
        self.running
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .requests
            .remove(&self.id);
    }
}

/// Lowers the pending counter on every way out of a dial, including a dropped future.
pub struct PendingGuard {
    tracker: LiveTracker,
    model: String,
    provider: String,
    connection_id: String,
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        self.tracker
            .with(|t| t.track_pending(&self.model, &self.provider, &self.connection_id, false));
    }
}

/// Go `usagetracker.SetBreakerStatus`: a closure rather than the controller, because the tracker
/// must not depend on the admission layer that reports outcomes for the same requests.
pub type BreakerStatusFn = Arc<dyn Fn() -> Vec<BreakerSnapshot> + Send + Sync>;

#[derive(Clone, Debug)]
pub struct LiveUpdate {
    pub pending: busbar_policy::usagetracker::PendingState,
    pub recent: Vec<RecentRequest>,
}

impl Default for LiveTracker {
    fn default() -> Self {
        let (updates, _) = broadcast::channel(64);
        Self {
            tracker: Arc::new(Mutex::new(Tracker::new())),
            updates,
            breaker_status: Arc::default(),
            running: Arc::default(),
        }
    }
}

impl LiveTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Lists a request as running until the guard drops.
    pub fn start_running(&self, mut request: RunningRequest) -> RunningGuard {
        let mut set = self.running.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        set.next += 1;
        let id = set.next;
        request.id = id;
        set.requests.insert(id, request);
        RunningGuard { running: self.running.clone(), id }
    }

    /// Counts a dial as pending until the guard drops.
    pub fn start_pending(&self, model: &str, provider: &str, connection_id: &str) -> PendingGuard {
        self.with(|t| t.track_pending(model, provider, connection_id, true));
        PendingGuard {
            tracker: self.clone(),
            model: model.to_owned(),
            provider: provider.to_owned(),
            connection_id: connection_id.to_owned(),
        }
    }

    /// The requests being served now, oldest first.
    pub fn running(&self) -> Vec<RunningRequest> {
        let set = self.running.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        set.requests.values().cloned().collect()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<LiveUpdate> {
        self.updates.subscribe()
    }

    /// Installs (or with `None` removes) the hook that fills the stream's `breakers`. It only
    /// installs: the next broadcast is the hook's first appearance on the wire.
    pub fn set_breaker_status(&self, hook: Option<BreakerStatusFn>) {
        *self
            .breaker_status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = hook;
    }

    /// The breaker snapshots a stream event carries; empty when no hook is wired.
    pub fn breakers(&self) -> Vec<BreakerSnapshot> {
        let hook = self
            .breaker_status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        hook.map_or_else(Vec::new, |hook| hook())
    }

    pub fn with<R>(&self, f: impl FnOnce(&mut Tracker) -> R) -> R {
        let (result, pending, recent) = {
            let mut tracker = self
                .tracker
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let result = f(&mut tracker);
            // Nobody has the live page open: the copy would go nowhere.
            if self.updates.receiver_count() == 0 {
                return result;
            }
            let (pending, recent) = tracker.snapshot();
            (result, pending, recent.to_vec())
        };
        let _ = self.updates.send(LiveUpdate { pending, recent });
        result
    }
}

impl LiveTracker {
    /// Appends a completed request, seeding the ring from usage history first
    /// when a repo is given (Go `PushRecent`).
    pub fn push_recent_seeded(&self, request: RecentRequest, repo: Option<&Repo>) {
        self.seed_ring(repo);
        self.with(|tracker| tracker.push_recent(request));
    }

    /// The in-memory recent ring, newest first (Go `GetRecent`).
    pub fn recent(&self) -> Vec<RecentRequest> {
        self.with_read(|tracker| tracker.snapshot().1.to_vec())
    }

    /// Stream payload with connection display names resolved from `repo`
    /// (Go `GetActiveState`).
    pub fn active_state(&self, repo: Option<&Repo>) -> StreamPayload {
        self.seed_ring(repo);
        let names = repo
            .and_then(|repo| repo.get_provider_connections("", true).ok())
            .map(|connections| {
                connections
                    .into_iter()
                    .map(|c| {
                        let name = [c.name.as_deref(), c.email.as_deref()]
                            .into_iter()
                            .flatten()
                            .find(|n| !n.is_empty())
                            .unwrap_or(&c.id)
                            .to_owned();
                        (c.id, name)
                    })
                    .collect::<HashMap<_, _>>()
            })
            .unwrap_or_default();
        let mut payload = self.with_read(|tracker| tracker.active_state(&names));
        payload.breakers = self.breakers();
        payload
    }

    fn with_read<R>(&self, f: impl FnOnce(&Tracker) -> R) -> R {
        f(&self
            .tracker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner))
    }

    /// Seeds the ring from `usageHistory` once. A failed read leaves it empty
    /// and live pushes refill it.
    fn seed_ring(&self, repo: Option<&Repo>) {
        let Some(repo) = repo else { return };
        if !self.with_read(Tracker::needs_seed) {
            return;
        }
        let rows = repo
            .get_recent_usage_history(RING_SEED_LIMIT)
            .map(|rows| rows.iter().map(recent_from_history_row).collect::<Vec<_>>())
            .unwrap_or_default();
        self.with(|tracker| tracker.seed_recent(rows));
    }
}

/// Maps a persisted `usageHistory` row onto the stream shape so seeded rows and
/// live pushes render identically.
pub fn recent_from_history_row(row: &busbar_db::usage::UsageHistoryRow) -> RecentRequest {
    let (prompt_tokens, completion_tokens) =
        resolve_tokens_counts(&row.tokens, row.prompt_tokens, row.completion_tokens);
    let status = match row.status.as_str() {
        "" | "success" | "ok" => "ok",
        other => other,
    };
    RecentRequest {
        timestamp: row.timestamp.clone(),
        model: row.model.clone(),
        provider: row.provider.clone(),
        prompt_tokens,
        completion_tokens,
        cached_tokens: cached_tokens_from_json(&row.tokens),
        status: status.to_owned(),
        ..RecentRequest::default()
    }
}

fn positive(value: &Value, key: &str) -> Option<i64> {
    value
        .get(key)
        .and_then(Value::as_f64)
        .filter(|n| *n > 0.0)
        .map(|n| n as i64)
}

/// prompt: `prompt_tokens` || `input_tokens` || row; completion likewise.
fn resolve_tokens_counts(raw: &str, row_prompt: i64, row_completion: i64) -> (i64, i64) {
    let Ok(usage) = serde_json::from_str::<Value>(raw) else {
        return (row_prompt, row_completion);
    };
    (
        positive(&usage, "prompt_tokens")
            .or_else(|| positive(&usage, "input_tokens"))
            .unwrap_or(row_prompt),
        positive(&usage, "completion_tokens")
            .or_else(|| positive(&usage, "output_tokens"))
            .unwrap_or(row_completion),
    )
}

/// First explicit non-negative cached-token count across every persisted shape.
fn cached_tokens_from_json(raw: &str) -> i64 {
    let Ok(usage) = serde_json::from_str::<Value>(raw) else {
        return 0;
    };
    let nested = |outer: &str| usage.get(outer).and_then(|v| v.get("cached_tokens"));
    [
        usage.get("cached_tokens"),
        usage.get("cache_read_input_tokens"),
        nested("prompt_tokens_details"),
        nested("input_tokens_details"),
        usage.get("prompt_eval_cached_count"),
    ]
    .into_iter()
    .flatten()
    .filter_map(Value::as_f64)
    .find(|n| *n >= 0.0)
    .map_or(0, |n| n as i64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use busbar_db::{Db, usage::UsageHistoryWrite};
    use tokio::time::{Duration, timeout};

    fn tracker() -> LiveTracker {
        LiveTracker::new()
    }

    fn recent(model: &str, prompt: i64) -> RecentRequest {
        RecentRequest {
            model: model.into(),
            provider: "p".into(),
            prompt_tokens: prompt,
            status: "success".into(),
            ..RecentRequest::default()
        }
    }

    // go: internal/usagetracker/tracker_test.go::TestTracker_Lifecycle
    #[test]
    fn tracker_lifecycle() {
        let t = tracker();
        assert!(t.active_state(None).active_requests.is_empty());

        t.with(|t| t.track_pending("claude-sonnet-4-6", "anthropic", "conn_123", true));
        let state = t.active_state(None);
        assert_eq!(state.active_requests.len(), 1);
        assert_eq!(state.active_requests[0].provider, "anthropic");

        t.with(|t| t.track_pending("claude-sonnet-4-6", "anthropic", "conn_123", false));
        t.push_recent_seeded(
            RecentRequest {
                timestamp: chrono::Utc::now().to_rfc3339(),
                model: "claude-sonnet-4-6".into(),
                provider: "anthropic".into(),
                prompt_tokens: 100,
                completion_tokens: 50,
                status: "success".into(),
                ..RecentRequest::default()
            },
            None,
        );
        let state = t.active_state(None);
        assert!(state.active_requests.is_empty());
        assert_eq!(state.recent_requests.len(), 1);
    }

    // go: internal/usagetracker/tracker_test.go::TestTracker_Subscription
    #[tokio::test]
    async fn tracker_subscription() {
        let t = tracker();
        let mut updates = t.subscribe();
        t.with(|t| t.track_pending("gpt-4o", "openai", "conn_abc", true));
        let update = timeout(Duration::from_millis(500), updates.recv())
            .await
            .expect("timed out waiting for subscription broadcast")
            .expect("channel open");
        assert_eq!(update.pending.by_model["gpt-4o (openai)"], 1);
    }

    fn history_repo() -> (tempfile::NamedTempFile, Repo) {
        let file = tempfile::NamedTempFile::new().expect("temp db");
        let db = Db::open(file.path()).expect("open db");
        busbar_db::schema::ensure_core_schema(&db).expect("schema");
        (file, Repo::new(db))
    }

    // go: internal/usagetracker/tracker_test.go::TestTracker_RingSeededFromHistoryOnce
    #[test]
    fn tracker_ring_seeded_from_history_once() {
        let (_file, repo) = history_repo();
        for i in 0..3 {
            repo.insert_usage_history(&UsageHistoryWrite {
                provider: "openai".into(),
                model: "gpt-4o".into(),
                connection_id: "conn_1".into(),
                api_key: "key_1".into(),
                endpoint: "/v1/chat/completions".into(),
                prompt_tokens: 100 + i,
                completion_tokens: 50 + i,
                cost: 0.01,
                status: "success".into(),
                tokens: r#"{"cached_tokens":7}"#.into(),
                meta: "{}".into(),
                ..UsageHistoryWrite::default()
            })
            .expect("insert history");
        }
        let t = tracker();
        let state = t.active_state(Some(&repo));
        assert_eq!(state.recent_requests.len(), 3);
        assert_eq!(state.recent_requests[0].model, "gpt-4o");
        assert_eq!(state.recent_requests[0].cached_tokens, 7);

        t.push_recent_seeded(
            RecentRequest {
                timestamp: chrono::Utc::now().to_rfc3339(),
                model: "claude-sonnet-4-6".into(),
                provider: "anthropic".into(),
                prompt_tokens: 11,
                completion_tokens: 22,
                status: "ok".into(),
                ..RecentRequest::default()
            },
            Some(&repo),
        );
        let state = t.active_state(Some(&repo));
        assert_eq!(state.recent_requests.len(), 4);
        assert_eq!(state.recent_requests[0].model, "claude-sonnet-4-6");
    }

    // go: internal/usagetracker/tracker_test.go::TestRecentFromHistoryRow_LegacyCachedTokens
    #[test]
    fn recent_from_history_row_legacy_cached_tokens() {
        for (raw, want) in [
            (r#"{"cache_read_input_tokens":21}"#, 21),
            (r#"{"prompt_tokens_details":{"cached_tokens":22}}"#, 22),
            (r#"{"input_tokens_details":{"cached_tokens":23}}"#, 23),
        ] {
            let row = busbar_db::usage::UsageHistoryRow {
                tokens: raw.into(),
                ..Default::default()
            };
            assert_eq!(recent_from_history_row(&row).cached_tokens, want, "{raw}");
        }
    }

    // go: internal/usagetracker/tracker_test.go::TestTracker_ModelWithSpacesAndConcurrentDirectRequests
    #[test]
    fn tracker_model_with_spaces_and_concurrent_direct_requests() {
        let t = tracker();
        let calls = [
            ("Grok CLI (Grok Build)", "grok-cli", "conn_1"),
            ("space-bunny-free", "opencode", ""),
            ("Claude 3.5 Sonnet", "anthropic", "conn_2"),
        ];
        for (model, provider, conn) in calls {
            t.with(|t| t.track_pending(model, provider, conn, true));
        }
        let state = t.active_state(None);
        assert_eq!(
            state.active_requests.len(),
            3,
            "{:?}",
            state.active_requests
        );
        let by_provider: HashMap<_, _> = state
            .active_requests
            .iter()
            .map(|r| (r.provider.as_str(), r))
            .collect();
        assert_eq!(by_provider["grok-cli"].model, "Grok CLI (Grok Build)");
        assert_eq!(by_provider["opencode"].model, "space-bunny-free");
        assert_eq!(by_provider["opencode"].account, "Public / Direct");
        assert_eq!(by_provider["anthropic"].model, "Claude 3.5 Sonnet");

        for (model, provider, conn) in calls {
            t.with(|t| t.track_pending(model, provider, conn, false));
        }
        assert!(t.active_state(None).active_requests.is_empty());
    }

    // go: internal/usagetracker/tracker_test.go::TestGetTracker_SingletonAndParseModelKey
    #[test]
    fn parse_model_key_splits_provider_suffix() {
        use busbar_policy::usagetracker::parse_model_key;
        assert_eq!(parse_model_key("gpt-4o (openai)"), ("gpt-4o", "openai"));
        assert_eq!(
            parse_model_key("deepseek-chat"),
            ("deepseek-chat", "unknown")
        );
    }

    // go: internal/usagetracker/tracker_test.go::TestTracker_RequestedModelPairing
    #[test]
    fn tracker_requested_model_pairing() {
        let t = tracker();
        let start = |requested: &str, combo: &str, model: &str, provider: &str, conn: &str, on| {
            t.with(|t| {
                t.track_pending_requested(requested, combo, model, provider, conn, on, false)
            })
        };
        start(
            "PRO",
            "PRO",
            "deepseek-v4.1-flash",
            "tokenharbor",
            "conn_a",
            true,
        );
        let state = t.active_state(None);
        assert_eq!(state.active_requests.len(), 1);
        let got = &state.active_requests[0];
        assert_eq!(
            (got.model.as_str(), got.provider.as_str()),
            ("deepseek-v4.1-flash", "tokenharbor")
        );
        assert_eq!(
            (got.requested_model.as_str(), got.combo_name.as_str()),
            ("PRO", "PRO")
        );
        let raw = serde_json::to_string(&state).unwrap();
        for want in [r#""requestedModel":"PRO""#, r#""comboName":"PRO""#] {
            assert!(raw.contains(want), "{want} missing from {raw}");
        }

        start(
            "PRO",
            "PRO",
            "deepseek-v4.1-flash",
            "tokenharbor",
            "conn_a",
            true,
        );
        let state = t.active_state(None);
        assert!(state.active_requests.len() == 1 && state.active_requests[0].count == 2);

        start(
            "PRO",
            "PRO",
            "deepseek-v4.1-flash",
            "tokenharbor",
            "conn_a",
            false,
        );
        start(
            "PRO",
            "PRO",
            "deepseek-v4.1-flash",
            "tokenharbor",
            "conn_a",
            false,
        );
        assert!(t.active_state(None).active_requests.is_empty());

        start("gpt-6-sol", "", "gpt-6-sol", "cx", "conn_b", true);
        let state = t.active_state(None);
        assert_eq!(state.active_requests.len(), 1);
        assert_eq!(state.active_requests[0].combo_name, "");
        assert_eq!(state.active_requests[0].requested_model, "gpt-6-sol");

        t.with(|t| t.track_pending("whisper-1", "openai", "conn_c", true));
        assert!(
            t.active_state(None)
                .active_requests
                .iter()
                .all(|r| r.combo_name.is_empty())
        );
    }

    // go: internal/usagetracker/tracker_test.go::TestTracker_RecentRequestCarriesLatency
    #[test]
    fn tracker_recent_request_carries_latency() {
        let t = tracker();
        t.push_recent_seeded(
            RecentRequest {
                timestamp: chrono::Utc::now().to_rfc3339(),
                model: "deepseek-v4.1-flash".into(),
                provider: "tokenharbor".into(),
                prompt_tokens: 12,
                completion_tokens: 4,
                status: "ok".into(),
                requested_model: "PRO".into(),
                combo_name: "PRO".into(),
                latency_ms: 1234,
                ..RecentRequest::default()
            },
            None,
        );
        let state = t.active_state(None);
        let row = state
            .recent_requests
            .iter()
            .find(|r| r.model == "deepseek-v4.1-flash")
            .expect("recent request missing from payload");
        assert_eq!((row.latency_ms, row.combo_name.as_str()), (1234, "PRO"));
        assert!(
            serde_json::to_string(&state)
                .unwrap()
                .contains(r#""latencyMs":1234"#)
        );
    }

    // go: internal/usagetracker/push_recent_ring_test.go::TestPushRecentPrependsInPlaceWithoutAllocating
    #[test]
    fn push_recent_prepends_in_place_without_allocating() {
        let mut tracker = Tracker::new();
        for n in 1..=100 {
            tracker.push_recent(recent("m", n));
        }
        let (_, ring) = tracker.snapshot();
        assert_eq!(ring.len(), 50);
        assert_eq!(ring[0].prompt_tokens, 100);
        assert_eq!(ring[49].prompt_tokens, 51);
        // At capacity the ring shifts inside its backing array: same buffer.
        let buffer = ring.as_ptr();
        for n in 101..=600 {
            tracker.push_recent(recent("m", n));
        }
        assert_eq!(tracker.snapshot().1.as_ptr(), buffer);
    }

    // go: internal/usagetracker/push_recent_ring_test.go::TestPushRecentKeepsOrderBelowCapacity
    #[test]
    fn push_recent_keeps_order_below_capacity() {
        let t = tracker();
        for i in 0..5 {
            t.push_recent_seeded(recent("m", i), None);
        }
        let got: Vec<_> = t.recent().iter().map(|r| r.prompt_tokens).collect();
        assert_eq!(got, [4, 3, 2, 1, 0]);
    }

    // go: internal/usagetracker/push_recent_ring_test.go::TestPushRecentEmptyRingDoesNotPanic
    #[test]
    fn push_recent_empty_ring_does_not_panic() {
        let t = tracker();
        t.push_recent_seeded(recent("m", 7), None);
        let got = t.recent();
        assert!(got.len() == 1 && got[0].prompt_tokens == 7);
    }
}
