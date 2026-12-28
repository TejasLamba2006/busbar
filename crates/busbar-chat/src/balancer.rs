//! In-process connection-balancing state: least-busy load, latency EWMA and the per-model
//! request cap (Go `leastbusy.go`, `latency_weight.go`, `permodelratelimit.go`).
//!
//! Single-process by design, like the sticky and affinity state beside it.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use busbar_db::repo::ProviderConnection;
use busbar_db::settings::PerModelRateLimitSettings;
use parking_lot::Mutex;
use rand::Rng;

/// Injectable monotonic clock (tests drive it).
pub type NowFn = Arc<dyn Fn() -> Instant + Send + Sync>;

fn system_now() -> NowFn {
    Arc::new(Instant::now)
}

pub const IN_FLIGHT_WEIGHT: f64 = 1.0;
pub const RECENT_ERROR_WEIGHT: f64 = 0.5;
pub const RECENT_ERROR_WINDOW: Duration = Duration::from_secs(30);
pub const IN_FLIGHT_STALE_AFTER: Duration = Duration::from_secs(10 * 60);
pub const LEAST_BUSY_MAX_ENTRIES: usize = 4096;
pub const MAX_IN_FLIGHT_PER_KEY: usize = 64;
pub const MAX_ERRORS_PER_KEY: usize = 32;

#[derive(Default)]
struct LeastBusyEntry {
    picked_at: VecDeque<Instant>,
    errors: VecDeque<Instant>,
    touched_at: Option<Instant>,
}

impl LeastBusyEntry {
    fn idle(&self) -> bool {
        self.picked_at.is_empty() && self.errors.is_empty()
    }
}

/// Process-wide load table preferring the connection with the fewest outstanding requests.
pub struct LeastBusyTracker {
    entries: Mutex<HashMap<String, LeastBusyEntry>>,
    now: NowFn,
}

impl Default for LeastBusyTracker {
    fn default() -> Self {
        Self::with_clock(system_now())
    }
}

impl LeastBusyTracker {
    pub fn with_clock(now: NowFn) -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
            now,
        }
    }

    fn entry_for<'a>(
        entries: &'a mut HashMap<String, LeastBusyEntry>,
        id: &str,
        now: Instant,
    ) -> &'a mut LeastBusyEntry {
        if !entries.contains_key(id) {
            if entries.len() >= LEAST_BUSY_MAX_ENTRIES {
                evict_oldest_idle(entries, id);
            }
            entries.insert(id.to_owned(), LeastBusyEntry::default());
        }
        let entry = entries.get_mut(id).expect("entry inserted above");
        entry.touched_at = Some(now);
        entry
    }

    /// A request is now in flight on `id`.
    pub fn note_pick(&self, id: &str) {
        if id.is_empty() {
            return;
        }
        let now = (self.now)();
        let mut entries = self.entries.lock();
        let entry = Self::entry_for(&mut entries, id, now);
        if entry.picked_at.len() >= MAX_IN_FLIGHT_PER_KEY {
            entry.picked_at.pop_front();
        }
        entry.picked_at.push_back(now);
    }

    /// An attempt on `id` finished; a failure keeps weighing for `RECENT_ERROR_WINDOW`.
    pub fn note_release(&self, id: &str, failed: bool) {
        if id.is_empty() {
            return;
        }
        let now = (self.now)();
        let mut entries = self.entries.lock();
        let entry = Self::entry_for(&mut entries, id, now);
        entry.picked_at.pop_front();
        if failed {
            if entry.errors.len() >= MAX_ERRORS_PER_KEY {
                entry.errors.pop_front();
            }
            entry.errors.push_back(now);
        }
        if entry.idle() {
            entries.remove(id);
        }
    }

    /// Current load of a key; lower is better.
    pub fn score(&self, id: &str, now: Instant) -> f64 {
        let mut entries = self.entries.lock();
        let Some(entry) = entries.get_mut(id) else {
            return 0.0;
        };
        while entry
            .picked_at
            .front()
            .is_some_and(|at| now.saturating_duration_since(*at) >= IN_FLIGHT_STALE_AFTER)
        {
            entry.picked_at.pop_front();
        }
        while entry
            .errors
            .front()
            .is_some_and(|at| now.saturating_duration_since(*at) >= RECENT_ERROR_WINDOW)
        {
            entry.errors.pop_front();
        }
        if entry.idle() {
            entries.remove(id);
            return 0.0;
        }
        entry.picked_at.len() as f64 * IN_FLIGHT_WEIGHT
            + entry.errors.len() as f64 * RECENT_ERROR_WEIGHT
    }

    pub fn len(&self) -> usize {
        self.entries.lock().len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.lock().is_empty()
    }

    pub fn in_flight(&self, id: &str) -> usize {
        self.entries
            .lock()
            .get(id)
            .map_or(0, |entry| entry.picked_at.len())
    }

    /// Least busy first; exact ties break at random so idle keys still spread.
    pub fn order(&self, conns: Vec<ProviderConnection>) -> Vec<ProviderConnection> {
        if conns.len() <= 1 {
            return conns;
        }
        let now = (self.now)();
        let count = conns.len();
        let mut rng = rand::rng();
        let mut ranked = conns
            .into_iter()
            .map(|conn| {
                let score = self.score(&conn.id, now);
                (conn, score, rng.random_range(0..count))
            })
            .collect::<Vec<_>>();
        ranked.sort_by(|a, b| {
            a.1.partial_cmp(&b.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(a.2.cmp(&b.2))
        });
        ranked.into_iter().map(|(conn, _, _)| conn).collect()
    }
}

fn evict_oldest_idle(entries: &mut HashMap<String, LeastBusyEntry>, new_id: &str) {
    let oldest = |idle_only: bool| {
        entries
            .iter()
            .filter(|(id, entry)| id.as_str() != new_id && (!idle_only || entry.idle()))
            .min_by_key(|(_, entry)| entry.touched_at)
            .map(|(id, _)| id.clone())
    };
    if let Some(id) = oldest(true).or_else(|| oldest(false)) {
        entries.remove(&id);
    }
}

pub const LATENCY_EWMA_ALPHA: f64 = 0.25;
pub const LATENCY_SAMPLE_MAX_ENTRIES: usize = 4096;
pub const LATENCY_SAMPLE_IDLE_AFTER: Duration = Duration::from_secs(6 * 3600);

struct LatencySample {
    ewma_ms: f64,
    samples: u32,
    updated_at: Instant,
}

/// Per-connection EWMA of served request latency used by the rotation picker.
pub struct LatencyBook {
    samples: Mutex<HashMap<String, LatencySample>>,
    now: NowFn,
}

impl Default for LatencyBook {
    fn default() -> Self {
        Self {
            samples: Mutex::new(HashMap::new()),
            now: system_now(),
        }
    }
}

impl LatencyBook {
    /// Fold one served request's latency; empty ids and non-positive latencies carry no signal.
    pub fn record(&self, conn_id: &str, latency_ms: i64) {
        if conn_id.is_empty() || latency_ms <= 0 {
            return;
        }
        let now = (self.now)();
        let mut samples = self.samples.lock();
        if let Some(sample) = samples.get_mut(conn_id) {
            sample.ewma_ms += LATENCY_EWMA_ALPHA * (latency_ms as f64 - sample.ewma_ms);
            sample.samples += 1;
            sample.updated_at = now;
            return;
        }
        if samples.len() >= LATENCY_SAMPLE_MAX_ENTRIES {
            samples.retain(|_, sample| {
                now.saturating_duration_since(sample.updated_at) <= LATENCY_SAMPLE_IDLE_AFTER
            });
        }
        samples.insert(
            conn_id.to_owned(),
            LatencySample {
                ewma_ms: latency_ms as f64,
                samples: 1,
                updated_at: now,
            },
        );
    }

    /// EWMA latency of a connection, when any sample exists.
    pub fn latency_ms(&self, conn_id: &str) -> Option<f64> {
        if conn_id.is_empty() {
            return None;
        }
        self.samples
            .lock()
            .get(conn_id)
            .filter(|sample| sample.samples > 0)
            .map(|sample| sample.ewma_ms)
    }

    /// Rotation winner by measured latency (ties on least-recently-used); `None` fails open
    /// when no candidate carries a sample.
    pub fn pick_weighted(&self, conns: &[Option<&ProviderConnection>]) -> Option<usize> {
        let mut winner: Option<(usize, f64)> = None;
        for (index, conn) in conns.iter().enumerate() {
            let Some(conn) = conn else { continue };
            let Some(latency) = self.latency_ms(&conn.id) else {
                continue;
            };
            match winner {
                None => {}
                Some((_, best)) if latency < best => {}
                Some((best_index, best)) if latency == best => {
                    let incumbent = conns[best_index].expect("winner index is a connection");
                    if !lru_older(conn, incumbent) {
                        continue;
                    }
                }
                Some(_) => continue,
            }
            winner = Some((index, latency));
        }
        winner.map(|(index, _)| index)
    }
}

/// Whether `a` sorts before `b` in least-recently-used order (never-used first).
pub fn lru_older(a: &ProviderConnection, b: &ProviderConnection) -> bool {
    match (&a.last_used_at, &b.last_used_at) {
        (None, other) => other.is_some(),
        (Some(_), None) => false,
        (Some(a), Some(b)) => a < b,
    }
}

pub const PER_MODEL_DEFAULT_LIMIT: i64 = 120;
pub const PER_MODEL_DEFAULT_WINDOW_MS: i64 = 60_000;
pub const PER_MODEL_MAX_BUCKETS: usize = 5000;
pub const PER_MODEL_MAX_LIMIT: i64 = 10_000;
pub const PER_MODEL_MIN_WINDOW_MS: i64 = 1000;
pub const PER_MODEL_MAX_WINDOW_MS: i64 = 3_600_000;
pub const PER_MODEL_MAX_TIMESTAMPS: usize = 10_000;

/// Resolved configuration for one provider+model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PerModelLimit {
    pub enabled: bool,
    pub limit: i64,
    pub window_ms: i64,
}

/// Resolve the per-model cap: per-model override, then per-provider override, then the global
/// block, then defaults. An absent block or one without `enabled: true` is OFF; values clamp.
pub fn resolve_per_model_rate_limit(
    config: Option<&PerModelRateLimitSettings>,
    provider: &str,
    model: &str,
) -> PerModelLimit {
    let off = PerModelLimit {
        enabled: false,
        limit: 0,
        window_ms: PER_MODEL_DEFAULT_WINDOW_MS,
    };
    let Some(config) = config else { return off };
    let scoped = config
        .overrides
        .get(&format!("{provider}/{model}"))
        .or_else(|| config.overrides.get(provider));
    let mut enabled = config.enabled;
    let mut limit = config.limit;
    let mut window_ms = config.window_ms;
    if let Some(scoped) = scoped {
        if scoped.enabled.is_some() {
            enabled = scoped.enabled;
        }
        if scoped.limit > 0 {
            limit = scoped.limit;
        }
        if scoped.window_ms > 0 {
            window_ms = scoped.window_ms;
        }
    }
    if enabled != Some(true) {
        return off;
    }
    if limit <= 0 {
        limit = PER_MODEL_DEFAULT_LIMIT;
    }
    limit = limit.min(PER_MODEL_MAX_LIMIT);
    if window_ms < PER_MODEL_MIN_WINDOW_MS {
        window_ms = PER_MODEL_DEFAULT_WINDOW_MS;
    }
    window_ms = window_ms.min(PER_MODEL_MAX_WINDOW_MS);
    PerModelLimit {
        enabled: true,
        limit,
        window_ms,
    }
}

type BucketKey = (String, String, String);

#[derive(Default)]
struct Bucket {
    times: VecDeque<Instant>,
    touched: u64,
}

#[derive(Default)]
struct PerModelState {
    buckets: HashMap<BucketKey, Bucket>,
    tick: u64,
}

/// Per-(provider, model, scope) sliding-window request cap for custom providers.
pub struct PerModelRateLimiter {
    state: Mutex<PerModelState>,
    now: NowFn,
}

impl Default for PerModelRateLimiter {
    fn default() -> Self {
        Self::with_clock(system_now())
    }
}

impl PerModelRateLimiter {
    pub fn with_clock(now: NowFn) -> Self {
        Self {
            state: Mutex::new(PerModelState::default()),
            now,
        }
    }

    pub fn bucket_count(&self) -> usize {
        self.state.lock().buckets.len()
    }

    /// Whether one more request may enter the bucket, recording it when it may. On refusal the
    /// duration is when the oldest request in the window falls out.
    pub fn allow(
        &self,
        provider: &str,
        model: &str,
        scope: &str,
        limit: PerModelLimit,
    ) -> (bool, Duration) {
        if !limit.enabled || limit.limit <= 0 {
            return (true, Duration::ZERO);
        }
        let key = (provider.to_owned(), model.to_owned(), scope.to_owned());
        let window = Duration::from_millis(limit.window_ms as u64);
        let now = (self.now)();
        let mut state = self.state.lock();
        state.tick += 1;
        let tick = state.tick;
        if !state.buckets.contains_key(&key) && state.buckets.len() >= PER_MODEL_MAX_BUCKETS {
            let victim = state
                .buckets
                .iter()
                .min_by_key(|(_, bucket)| bucket.touched)
                .map(|(key, _)| key.clone());
            if let Some(victim) = victim {
                state.buckets.remove(&victim);
            }
        }
        let bucket = state.buckets.entry(key).or_default();
        bucket.touched = tick;
        while bucket
            .times
            .front()
            .is_some_and(|at| now.saturating_duration_since(*at) >= window)
        {
            bucket.times.pop_front();
        }
        if bucket.times.len() as i64 >= limit.limit {
            let oldest = *bucket
                .times
                .front()
                .expect("a full bucket has an oldest entry");
            return (false, (oldest + window).saturating_duration_since(now));
        }
        if bucket.times.len() >= PER_MODEL_MAX_TIMESTAMPS {
            bucket.times.pop_front();
        }
        bucket.times.push_back(now);
        (true, Duration::ZERO)
    }
}

/// Bucket scope: the client session id, else a hashed router API key, else the shared bucket.
pub fn per_model_scope(session_id: &str, api_key: &str) -> String {
    // The client chooses its session id: another key's must not spend from the same bucket.
    if !session_id.is_empty() {
        return match api_key {
            "" => format!("session:{session_id}"),
            key => format!("key:{}:session:{session_id}", short_key_hash(key)),
        };
    }
    if !api_key.is_empty() {
        return format!("key:{}", short_key_hash(api_key));
    }
    "shared".into()
}

/// Bucketing-only djb2 hash so the key never appears in a bucket key (a collision only shares a budget).
fn short_key_hash(api_key: &str) -> String {
    let hash = api_key.bytes().fold(5381_u32, |hash, byte| {
        hash.wrapping_mul(33).wrapping_add(u32::from(byte))
    });
    format!("{hash:08x}")
}

/// The per-model cap applies only to the custom node provider shapes.
pub fn is_custom_compatible_provider(provider: &str) -> bool {
    provider.starts_with("openai-compatible-") || provider.starts_with("anthropic-compatible-")
}

/// All balancing state a chat handler owns.
#[derive(Default)]
pub struct Balancer {
    pub least_busy: LeastBusyTracker,
    pub latency: LatencyBook,
    pub per_model: PerModelRateLimiter,
}
