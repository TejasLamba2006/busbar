//! In-memory live-request tracker behind `/api/usage/stream` (Go
//! `internal/usagetracker`): in-flight counters by model and account, the
//! combo names paired with them, and a bounded newest-first ring of completed
//! requests.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use serde::Serialize;

const RING_CAP: usize = 50;
const STREAM_RECENT_LIMIT: usize = 20;
const ERROR_PROVIDER_TTL: Duration = Duration::from_secs(10);
const DIRECT_ACCOUNT: &str = "__direct__";
const DIRECT_LABEL: &str = "Public / Direct";

/// Active request count keyed by model/provider and account.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingState {
    pub by_model: HashMap<String, usize>,
    pub by_account: HashMap<String, HashMap<String, usize>>,
}

/// One row of the dashboard `activeRequests` list.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActiveRequest {
    pub model: String,
    pub provider: String,
    pub account: String,
    pub count: usize,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub requested_model: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub combo_name: String,
}

/// Recent completed request data used by the live dashboard stream.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecentRequest {
    pub timestamp: String,
    pub model: String,
    pub provider: String,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub cached_tokens: i64,
    pub status: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub requested_model: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub combo_name: String,
    #[serde(skip_serializing_if = "is_zero")]
    pub latency_ms: i64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub loop_warning: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub request_id: String,
}

fn is_zero(n: &i64) -> bool {
    *n == 0
}

/// One circuit breaker's state as the dashboard shows it (Go `BreakerSnapshot`). It mirrors the
/// resilience layer's status instead of importing it: the usage stream is a published contract.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BreakerSnapshot {
    /// The provider, or `provider|pool` for a breaker scoped to one proxy egress.
    pub name: String,
    /// CLOSED, DEGRADED, OPEN or HALF_OPEN.
    pub state: String,
    pub failure_count: u32,
    pub success_count: u32,
    /// How long until an OPEN breaker admits a probe.
    #[serde(skip_serializing_if = "is_zero_u64")]
    pub retry_after_ms: u64,
}

fn is_zero_u64(n: &u64) -> bool {
    *n == 0
}

/// Payload of one `/api/usage/stream` event.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamPayload {
    pub active_requests: Vec<ActiveRequest>,
    pub recent_requests: Vec<RecentRequest>,
    pub error_provider: String,
    pub pending: PendingState,
    /// Filled by whoever owns the resilience layer; omitted while none is wired.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub breakers: Vec<BreakerSnapshot>,
}

#[derive(Debug, Clone, Default)]
struct PendingNames {
    requested: String,
    combo: String,
}

/// In-memory live request and bounded recent-history tracker.
#[derive(Default)]
pub struct Tracker {
    by_model: HashMap<String, usize>,
    by_account: HashMap<String, HashMap<String, usize>>,
    /// Names behind the request holding a counter; lives exactly as long as it.
    requested_by_key: HashMap<String, PendingNames>,
    last_error: Option<(String, Instant)>,
    /// Newest first, at most `RING_CAP` entries.
    recent: Vec<RecentRequest>,
    ring_seeded: bool,
}

/// `"model (provider)"` -> `(model, provider)`; no provider reads `unknown`.
pub fn parse_model_key(key: &str) -> (&str, &str) {
    match key.rfind(" (") {
        Some(at) if key.ends_with(')') => (&key[..at], &key[at + 2..key.len() - 1]),
        _ => (key, "unknown"),
    }
}

impl Tracker {
    /// Create an empty tracker.
    pub fn new() -> Self {
        Self::default()
    }

    /// Update active counts for request start or completion.
    pub fn track_pending(
        &mut self,
        model: &str,
        provider: &str,
        connection_id: &str,
        started: bool,
    ) {
        self.track_pending_requested("", "", model, provider, connection_id, started, false);
    }

    /// Like `track_pending`, additionally pairing the name the client asked for
    /// and the combo that served it with the counter, and remembering a failed
    /// finish so the stream can flag the provider for ten seconds.
    #[allow(clippy::too_many_arguments)]
    pub fn track_pending_requested(
        &mut self,
        requested: &str,
        combo: &str,
        model: &str,
        provider: &str,
        connection_id: &str,
        started: bool,
        is_error: bool,
    ) {
        let key = if provider.is_empty() {
            model.to_owned()
        } else {
            format!("{model} ({provider})")
        };
        let account = if connection_id.is_empty() {
            DIRECT_ACCOUNT
        } else {
            connection_id
        };
        let remaining = adjust(&mut self.by_model, &key, started);
        if started && remaining > 0 && (!requested.is_empty() || !combo.is_empty()) {
            self.requested_by_key.insert(
                key.clone(),
                PendingNames {
                    requested: requested.to_owned(),
                    combo: combo.to_owned(),
                },
            );
        }
        if remaining == 0 {
            self.requested_by_key.remove(&key);
        }
        if started || self.by_account.contains_key(account) {
            let models = self.by_account.entry(account.to_owned()).or_default();
            adjust(models, &key, started);
            if models.is_empty() {
                self.by_account.remove(account);
            }
        }
        if !started && is_error && !provider.is_empty() {
            self.last_error = Some((provider.to_owned(), Instant::now()));
        }
    }

    /// Prepend a completed request, retaining the newest `RING_CAP`.
    pub fn push_recent(&mut self, request: RecentRequest) {
        if self.recent.len() == RING_CAP {
            self.recent.pop();
        }
        self.recent.insert(0, request);
    }

    /// True until `seed_recent` has run; the ring is seeded from history once.
    pub fn needs_seed(&self) -> bool {
        !self.ring_seeded
    }

    /// Seeds the ring once with history rows (newest first), behind any live
    /// pushes that happened first. A failed read passes an empty list.
    pub fn seed_recent(&mut self, rows: impl IntoIterator<Item = RecentRequest>) {
        if self.ring_seeded {
            return;
        }
        self.ring_seeded = true;
        self.recent.extend(rows);
        self.recent.truncate(RING_CAP);
    }

    /// Snapshot active counts and recent requests (newest first).
    pub fn snapshot(&self) -> (PendingState, &[RecentRequest]) {
        (
            PendingState {
                by_model: self.by_model.clone(),
                by_account: self.by_account.clone(),
            },
            &self.recent,
        )
    }

    /// The stream payload. `connection_names` maps connection id to its display
    /// name (name, else email, else id).
    pub fn active_state(&self, connection_names: &HashMap<String, String>) -> StreamPayload {
        let names_of = |key: &str| {
            self.requested_by_key
                .get(key)
                .map(|n| (n.requested.clone(), n.combo.clone()))
                .unwrap_or_default()
        };
        let row = |key: &str, account: &str, count: usize| {
            let (model, provider) = parse_model_key(key);
            let (requested_model, combo_name) = names_of(key);
            ActiveRequest {
                model: model.to_owned(),
                provider: provider.to_owned(),
                account: account.to_owned(),
                count,
                requested_model,
                combo_name,
            }
        };

        let mut active = Vec::new();
        let mut counted: HashMap<&str, usize> = HashMap::new();
        for (conn_id, models) in &self.by_account {
            let account = if conn_id == DIRECT_ACCOUNT || conn_id.is_empty() {
                DIRECT_LABEL.to_owned()
            } else if let Some(name) = connection_names.get(conn_id).filter(|n| !n.is_empty()) {
                name.clone()
            } else if conn_id.len() > 8 {
                format!("Account {}...", conn_id.chars().take(8).collect::<String>())
            } else {
                format!("Account {conn_id}")
            };
            for (key, &count) in models.iter().filter(|(_, c)| **c > 0) {
                *counted.entry(key).or_default() += count;
                active.push(row(key, &account, count));
            }
        }
        // Counted in byModel but never attributed to an account.
        for (key, &total) in &self.by_model {
            let remaining = total.saturating_sub(counted.get(key.as_str()).copied().unwrap_or(0));
            if remaining > 0 {
                active.push(row(key, DIRECT_LABEL, remaining));
            }
        }

        let mut seen = std::collections::HashSet::new();
        let recent_requests = self
            .recent
            .iter()
            .filter(|r| r.prompt_tokens != 0 || r.completion_tokens != 0)
            .filter(|r| {
                let minute = r.timestamp.get(..16).unwrap_or_default();
                seen.insert(format!(
                    "{}|{}|{}|{}|{}",
                    r.model, r.provider, r.prompt_tokens, r.completion_tokens, minute
                ))
            })
            .take(STREAM_RECENT_LIMIT)
            .cloned()
            .collect();

        let error_provider = self
            .last_error
            .as_ref()
            .filter(|(_, at)| at.elapsed() < ERROR_PROVIDER_TTL)
            .map(|(provider, _)| provider.clone())
            .unwrap_or_default();
        let (pending, _) = self.snapshot();
        StreamPayload {
            active_requests: active,
            recent_requests,
            error_provider,
            pending,
            breakers: Vec::new(),
        }
    }
}

/// Applies +1/-1 and drops the key at zero; returns the remaining count.
fn adjust(map: &mut HashMap<String, usize>, key: &str, started: bool) -> usize {
    let current = map.get(key).copied().unwrap_or(0);
    let next = if started {
        current + 1
    } else {
        current.saturating_sub(1)
    };
    if next == 0 {
        map.remove(key);
    } else {
        map.insert(key.to_owned(), next);
    }
    next
}
