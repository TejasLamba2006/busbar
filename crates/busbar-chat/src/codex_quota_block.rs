//! Process-local Codex quota cache (Go `codex_quota.go`): one reading per connection, consulted
//! by the connection pre-filters so an exhausted account is skipped before a request is spent
//! on it. Codex quota is account-level (one 5h and one 7d window covers every model), so the
//! cache is keyed by connection only.

use std::collections::HashMap;
use std::sync::LazyLock;

use chrono::{DateTime, Utc};
use parking_lot::Mutex;

/// One cached window: percentage remaining and when it resets. `reset_at: None` means
/// "exhausted but unknown until when".
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CodexQuotaWindow {
    pub remaining_percentage: f64,
    pub reset_at: Option<DateTime<Utc>>,
}

impl CodexQuotaWindow {
    /// Zero remaining with a reset still in the future.
    pub fn exhausted(&self, now: DateTime<Utc>) -> bool {
        self.remaining_percentage <= 0.0 && self.reset_at.is_some_and(|reset| reset > now)
    }
}

/// The cached reading for one Codex account.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CodexConnectionQuota {
    pub session: CodexQuotaWindow,
    pub weekly: CodexQuotaWindow,
    /// Whether the account actually exposes the window: an absent window is not an exhausted one.
    pub has_session: bool,
    pub has_weekly: bool,
    pub plan: String,
    /// A snapshot that explicitly reported the limit NOT reached, the only trace an out-of-band
    /// reset (a reset credit consumed in the Codex app) leaves behind.
    pub limit_lifted: bool,
}

static CACHE: LazyLock<Mutex<HashMap<String, CodexConnectionQuota>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Drops the cached reading for one connection: a success or a consumed reset credit proves the
/// account is usable again.
pub fn clear_codex_quota_block(connection_id: &str) {
    if !connection_id.is_empty() {
        CACHE.lock().remove(connection_id);
        LAST_REFRESH.lock().remove(connection_id);
    }
}

/// Whether the connection must be skipped until one of its windows resets.
pub fn is_codex_connection_exhausted(connection_id: &str) -> bool {
    if connection_id.is_empty() {
        return false;
    }
    let now = Utc::now();
    CACHE.lock().get(connection_id).is_some_and(|quota| {
        (quota.has_session && quota.session.exhausted(now))
            || (quota.has_weekly && quota.weekly.exhausted(now))
    })
}

/// Caches an exhausted reading without contacting wham/usage: the upstream 429 body already
/// carries the authoritative reset time. A reset that is not in the future is ignored.
pub fn block_codex_connection_until(connection_id: &str, reset_at: DateTime<Utc>) {
    if connection_id.is_empty() || reset_at <= Utc::now() {
        return;
    }
    let mut cache = CACHE.lock();
    let quota = cache.entry(connection_id.to_owned()).or_default();
    quota.session = CodexQuotaWindow {
        remaining_percentage: 0.0,
        reset_at: Some(reset_at),
    };
    quota.has_session = true;
}

/// Go `StoreCodexQuota`: replaces the cached reading for a connection.
pub fn store_codex_quota(connection_id: &str, quota: CodexConnectionQuota) {
    if !connection_id.is_empty() {
        CACHE.lock().insert(connection_id.to_owned(), quota);
    }
}

/// Forgets every reading and refresh stamp.
pub fn clear_codex_quota_cache() {
    CACHE.lock().clear();
    LAST_REFRESH.lock().clear();
}

/// The cached reading for a connection.
pub fn cached_codex_quota(connection_id: &str) -> Option<CodexConnectionQuota> {
    CACHE.lock().get(connection_id).cloned()
}

/// Go `MinCodexQuotaRefreshInterval`: a 429 burst must not amplify into a wham/usage burst.
static MIN_REFRESH_INTERVAL_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(30_000);

/// Go `MinCodexQuotaRefreshInterval`, a var so tests can shorten it.
pub fn set_min_codex_quota_refresh_interval(interval: std::time::Duration) {
    MIN_REFRESH_INTERVAL_MS.store(interval.as_millis() as u64, std::sync::atomic::Ordering::Relaxed);
}

static LAST_REFRESH: LazyLock<Mutex<HashMap<String, std::time::Instant>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

static INFLIGHT: LazyLock<Mutex<HashMap<String, std::sync::Arc<tokio::sync::Mutex<()>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Go `NoteCodexQuotaError`: records a `usage_limit_reached` 429 against the connection and
/// returns the reset the body promised. A 429 without that marker is a burst limit and blocks
/// nothing.
pub fn note_codex_quota_error(connection_id: &str, status: u16, body: &[u8]) -> Option<DateTime<Utc>> {
    if connection_id.is_empty() || status != 429 {
        return None;
    }
    let reset_at = crate::lanes::codex_quota::quota_reset_at(body, Utc::now())?;
    block_codex_connection_until(connection_id, reset_at);
    Some(reset_at)
}

fn quota_from_usage(usage: &crate::codexquota::Usage) -> CodexConnectionQuota {
    let window = |window: &crate::codexquota::Window| CodexQuotaWindow {
        remaining_percentage: window.remaining(),
        reset_at: window.reset_at,
    };
    CodexConnectionQuota {
        plan: usage.plan.clone(),
        limit_lifted: usage.limit_reached == Some(false),
        session: usage.session.as_ref().map(window).unwrap_or_default(),
        weekly: usage.weekly.as_ref().map(window).unwrap_or_default(),
        has_session: usage.session.is_some(),
        has_weekly: usage.weekly.is_some(),
    }
}

/// Go `RefreshCodexQuota`: reads live quota for a connection and caches it, throttled to one
/// wham call per 30s per connection. Fail-open: an error keeps the last reading.
pub async fn refresh_codex_quota(
    client: &impl crate::egress_client::Dial,
    endpoints: &crate::codexquota::Endpoints,
    connection_id: &str,
    access_token: &str,
) -> Result<CodexConnectionQuota, String> {
    if connection_id.is_empty() || access_token.is_empty() {
        return Err("connection id and access token are required".into());
    }
    // Coalesce: a caller that finds a fetch in flight waits for it and reuses its reading.
    let gate = INFLIGHT.lock().entry(connection_id.to_owned()).or_default().clone();
    let waited = gate.try_lock().is_err();
    let _flight = gate.lock().await;
    if waited {
        return Ok(cached_codex_quota(connection_id).unwrap_or_default());
    }
    {
        let mut last = LAST_REFRESH.lock();
        let now = std::time::Instant::now();
        if let Some(cached) = cached_codex_quota(connection_id)
            && last
                .get(connection_id)
                .is_some_and(|at| {
                    now.duration_since(*at)
                        < std::time::Duration::from_millis(
                            MIN_REFRESH_INTERVAL_MS.load(std::sync::atomic::Ordering::Relaxed),
                        )
                })
        {
            return Ok(cached);
        }
        // Stamp the attempt, not the success: a failing endpoint must not be re-hit per request.
        last.insert(connection_id.to_owned(), now);
    }
    let usage = crate::codexquota::fetch(
        client,
        endpoints,
        access_token,
    )
    .await
    .map_err(|error| format!("{error:?}"))?;
    let mut fresh = quota_from_usage(&usage);
    let now = Utc::now();
    // Burn-rate observations (Go #2680): real wham telemetry only, never the synthetic 429 block
    // re-asserted below.
    if let (true, Some(reset_at)) = (fresh.has_session, fresh.session.reset_at) {
        crate::quota::observe(
            &format!("{connection_id}/session"),
            fresh.session.remaining_percentage,
            reset_at,
            now,
        );
    }
    if let (true, Some(reset_at)) = (fresh.has_weekly, fresh.weekly.reset_at) {
        crate::quota::observe(
            &format!("{connection_id}/weekly"),
            fresh.weekly.remaining_percentage,
            reset_at,
            now,
        );
    }
    let mut cache = CACHE.lock();
    // A block synthesized from a 429 body outlives an optimistic reading until its reset passes,
    // unless the snapshot says the limit was lifted out of band.
    if let Some(previous) = cache.get(connection_id)
        && previous.has_session
        && !fresh.limit_lifted
        && previous.session.exhausted(now)
        && !fresh.session.exhausted(now)
    {
        fresh.session = previous.session;
        fresh.has_session = true;
    }
    cache.insert(connection_id.to_owned(), fresh.clone());
    Ok(fresh)
}
