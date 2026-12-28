//! Antigravity request identity and quota eligibility predicates.

/// Platform enum used by Google's Cloud Code onboarding RPC.
pub fn platform_enum(os: &str, arch: &str) -> i32 {
    match (os, arch) {
        ("darwin", "arm64") => 2,
        ("darwin", "amd64") => 1,
        ("linux", "amd64") => 3,
        ("linux", "arm64") => 4,
        ("windows", "amd64") => 5,
        _ => 0,
    }
}

/// Choose the Antigravity project-probe identity. Unknown or absent settings retain the CLI
/// fallback used by token-only lanes; recognized IDE settings use the IDE's distinct fingerprint.
pub fn project_user_agent(profile: Option<&str>) -> &'static str {
    use busbar_providers::antigravity_profile::{
        AntigravityClientProfile, antigravity_user_agent_for, is_antigravity_client_profile,
        normalize_antigravity_client_profile,
    };
    let value = serde_json::Value::from(profile);
    let profile = if is_antigravity_client_profile(&value) {
        normalize_antigravity_client_profile(&value)
    } else {
        AntigravityClientProfile::Cli
    };
    antigravity_user_agent_for(profile)
}

// ---- Per-connection admission (Go `antigravity_connlimit.go`) ----

use std::collections::HashMap;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use busbar_resilience::connlimit::{ConnLimitError, Limiter, Permit};
use parking_lot::Mutex;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::retry::UpstreamFailure;

/// How many calls may wait for the one in-flight slot of a connection.
pub const QUEUE_DEPTH: usize = 8;
/// Bound on a single wait for the slot, so a stuck upstream releases its waiters.
pub const QUEUE_WAIT: Duration = Duration::from_secs(120);

struct Queue {
    slot: Arc<Semaphore>,
    waiting: usize,
}

static SERIAL: LazyLock<Mutex<HashMap<String, Arc<Mutex<Queue>>>>> =
    LazyLock::new(Default::default);
static LIMITER: LazyLock<Limiter> = LazyLock::new(|| Limiter::new(0, 0));

/// The process-wide per-connection backoff/breaker state the Antigravity lane charges.
pub fn limiter() -> &'static Limiter {
    &LIMITER
}

/// Why a call could not take the connection's serial slot.
#[derive(Debug, Eq, PartialEq)]
pub enum SlotError {
    QueueFull,
    TimedOut,
}

/// The one in-flight slot of a connection; dropping it frees the slot.
#[derive(Debug)]
pub struct Slot(#[allow(dead_code)] OwnedSemaphorePermit);

struct Waiting(Arc<Mutex<Queue>>);

impl Drop for Waiting {
    fn drop(&mut self) {
        self.0.lock().waiting -= 1;
    }
}

/// Bounds in-flight upstream calls per connection to one, the way the Antigravity IDE issues
/// them: the backend refuses the fourth concurrent call for an account. Cancelling the returned
/// future gives up the place in the queue.
pub async fn acquire_slot(connection_id: &str) -> Result<Slot, SlotError> {
    let queue = SERIAL
        .lock()
        .entry(connection_id.to_owned())
        .or_insert_with(|| {
            Arc::new(Mutex::new(Queue {
                slot: Arc::new(Semaphore::new(1)),
                waiting: 0,
            }))
        })
        .clone();
    let slot = {
        let mut guard = queue.lock();
        if guard.waiting >= QUEUE_DEPTH {
            return Err(SlotError::QueueFull);
        }
        guard.waiting += 1;
        guard.slot.clone()
    };
    let _waiting = Waiting(queue);
    match tokio::time::timeout(QUEUE_WAIT, slot.acquire_owned()).await {
        Ok(Ok(permit)) => Ok(Slot(permit)),
        _ => Err(SlotError::TimedOut),
    }
}

/// Both handles an admitted call holds; dropping releases the breaker permit and the slot.
pub struct Admission {
    _permit: Option<Permit>,
    _slot: Option<Slot>,
}

/// Why an Antigravity call was refused before reaching the upstream.
#[derive(Debug)]
pub enum AdmitError {
    /// The refusal as the combo/fallback walk reads it.
    Refused(UpstreamFailure),
    /// The wait for the slot or the backoff timed out.
    TimedOut,
}

/// Serial slot first, then breaker/backoff and the concurrency permit, so a breaker opened while
/// the call queued still refuses it and a refusal hands the slot back.
pub async fn admit(connection_id: &str) -> Result<Admission, AdmitError> {
    if connection_id.is_empty() {
        return Ok(Admission {
            _permit: None,
            _slot: None,
        });
    }
    let slot = match acquire_slot(connection_id).await {
        Ok(slot) => slot,
        Err(SlotError::QueueFull) => {
            let mut failure = UpstreamFailure::new(
                429,
                r#"{"error":{"message":"antigravity connection queue is full","type":"queue_full","code":429}}"#,
            );
            failure.local = true;
            return Err(AdmitError::Refused(failure));
        }
        Err(SlotError::TimedOut) => return Err(AdmitError::TimedOut),
    };
    let (wait, allowed) = limiter().allow(connection_id);
    if !allowed {
        return Err(AdmitError::Refused(UpstreamFailure::new(
            503,
            r#"{"error":{"message":"antigravity circuit breaker open for connection","type":"circuit_breaker_open","code":503}}"#,
        )));
    }
    if !wait.is_zero() {
        tokio::time::sleep(wait).await;
    }
    match limiter().acquire(connection_id) {
        Ok(permit) => Ok(Admission {
            _permit: Some(permit),
            _slot: Some(slot),
        }),
        Err(ConnLimitError) => Err(AdmitError::Refused(UpstreamFailure::new(
            429,
            ConnLimitError.to_string(),
        ))),
    }
}

/// Charges an attempt's result to the connection's backoff and breaker: a 2xx resets it, 403/429
/// widen it (a TOS violation bypasses both).
pub fn record_outcome(connection_id: &str, status: u16, body: &[u8]) {
    if connection_id.is_empty() {
        return;
    }
    if (200..300).contains(&status) {
        limiter().record_success(connection_id);
    } else if status == 403 || status == 429 {
        limiter().record_failure(connection_id, status, body);
    }
}

/// A refusal our own admission control produced says nothing about the account or the model, so
/// it must not cool either. Only the `local` flag proves origin: an upstream echoing the same
/// payload still takes its cooldown.
pub fn is_local_queue_refusal(failure: Option<&UpstreamFailure>) -> bool {
    failure.is_some_and(|failure| failure.local)
}

// ---- Quota cache (Go `antigravity_quota*.go`) ----

use chrono::{DateTime, Utc};
use serde_json::{Value, json};

use crate::egress_client::Dial;

const DEFAULT_QUOTA_BASE_URL: &str = "https://cloudcode-pa.googleapis.com";
const CLI_VERSION: &str = "1.5.9";
const CLI_USER_AGENT: &str = "antigravity/cli/1.5.9 (aidev_client; os_type=windows; arch=amd64; cl=1021519450; auth_method=consumer)";
static MIN_QUOTA_REFRESH_INTERVAL_MS: std::sync::atomic::AtomicI64 =
    std::sync::atomic::AtomicI64::new(30_000);

/// Go `MinAntigravityQuotaRefreshInterval`, a var so tests can shorten it.
pub fn set_min_quota_refresh_interval(interval: chrono::Duration) {
    MIN_QUOTA_REFRESH_INTERVAL_MS.store(
        interval.num_milliseconds(),
        std::sync::atomic::Ordering::Relaxed,
    );
}
const ROSTER_MISS_TTL: chrono::Duration = chrono::Duration::hours(6);
const ROSTER_MISS_MAX_ENTRIES: usize = 512;
const ROSTER_MISS_MAX_MODEL_LEN: usize = 128;
const STRIKE_WINDOW: chrono::Duration = chrono::Duration::seconds(60);
const STRIKE_THRESHOLD: usize = 3;
const STRIKE_BLOCK: chrono::Duration = chrono::Duration::minutes(15);
const WEEKLY_TTL: chrono::Duration = chrono::Duration::minutes(3);
/// Only a 429 carrying one of these counts toward the strike breaker; a bare RESOURCE_EXHAUSTED
/// does not (false-bucket and real quota 429s both carry it).
const QUOTA_ERROR_MARKERS: [&str; 3] = ["RATE_LIMIT_EXCEEDED", "QUOTA_EXHAUSTED", "Individual quota reached"];

/// Live quota of one model (or one family bucket) on an Antigravity connection.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ModelQuota {
    pub remaining_percentage: f64,
    pub reset_at: Option<DateTime<Utc>>,
}

impl ModelQuota {
    /// "Do not route here until reset".
    fn exhausted(&self, now: DateTime<Utc>) -> bool {
        self.remaining_percentage <= 0.0 && self.reset_at.is_some_and(|reset| reset > now)
    }
}

type Quotas = HashMap<String, ModelQuota>;

#[derive(Default)]
struct QuotaCache {
    quotas: HashMap<String, Quotas>,
    /// Models each account's discovery RPC lists. Advisory: only an upstream 404 parks a pair.
    roster: HashMap<String, std::collections::HashSet<String>>,
    roster_miss: HashMap<String, DateTime<Utc>>,
    last_refresh: HashMap<String, DateTime<Utc>>,
    strikes: HashMap<String, Vec<DateTime<Utc>>>,
    strike_blocks: HashMap<String, DateTime<Utc>>,
    weekly: HashMap<String, (DateTime<Utc>, Quotas)>,
}

static QUOTA: LazyLock<Mutex<QuotaCache>> = LazyLock::new(Default::default);
static QUOTA_BASE_URL: LazyLock<Mutex<String>> =
    LazyLock::new(|| Mutex::new(DEFAULT_QUOTA_BASE_URL.to_owned()));
static REFRESHING: LazyLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
    LazyLock::new(Default::default);

/// Points the discovery RPCs at another host (Go `antigravityQuotaBaseURL`, a var for tests).
pub fn set_quota_base_url(url: &str) {
    *QUOTA_BASE_URL.lock() = url.trim_end_matches('/').to_owned();
}

/// Host the discovery RPCs go to.
pub fn quota_base_url() -> String {
    QUOTA_BASE_URL.lock().clone()
}

/// Replaces the cached roster of a connection, the way a discovery refresh does (a test seam).
pub fn set_roster(connection_id: &str, models: &[&str]) {
    QUOTA.lock().roster.insert(
        connection_id.to_owned(),
        models.iter().map(|model| (*model).to_owned()).collect(),
    );
}

/// Replaces the cached quotas of a connection, the way a refresh does (a test seam).
pub fn set_quotas(connection_id: &str, quotas: &[(&str, ModelQuota)]) {
    QUOTA.lock().quotas.insert(
        connection_id.to_owned(),
        quotas.iter().map(|(name, quota)| ((*name).to_owned(), *quota)).collect(),
    );
}

/// Drops every cached quota, roster, park and strike (Go `ClearAntigravityQuotaCache` plus strikes).
pub fn clear_quota_cache() {
    *QUOTA.lock() = QuotaCache::default();
}

fn synonym(model: &str) -> Option<&'static str> {
    busbar_translator::gemini::antigravity::ANTIGRAVITY_MODEL_SYNONYMS
        .iter()
        .find_map(|(name, canonical)| (*name == model).then_some(*canonical))
}

/// Caches an exhausted model quota until `reset_at` (Go `BlockAntigravityModelUntil`).
pub fn block_model_until(connection_id: &str, model: &str, reset_at: DateTime<Utc>) {
    if connection_id.is_empty() || model.is_empty() {
        return;
    }
    let mut names = vec![model.to_owned()];
    if let Some(canonical) = synonym(model).filter(|canonical| *canonical != model) {
        names.push(canonical.to_owned());
    }
    let lock_key = crate::connections::canonical_lock_model("antigravity", model);
    if !lock_key.is_empty() && lock_key != model {
        names.push(lock_key);
    }
    let mut cache = QUOTA.lock();
    let quotas = cache.quotas.entry(connection_id.to_owned()).or_default();
    for name in names {
        quotas.insert(
            name,
            ModelQuota {
                remaining_percentage: 0.0,
                reset_at: Some(reset_at),
            },
        );
    }
    tracing::warn!(connection = connection_id, model, %reset_at, "antigravity model locked until reset");
}

/// Parks a (connection, model) pair the upstream answered 404 for: the only proof the account
/// does not serve it (Go `NoteAntigravityModelNotFound`).
pub fn note_model_not_found(connection_id: &str, model: &str) {
    if connection_id.is_empty() || model.is_empty() || model.len() > ROSTER_MISS_MAX_MODEL_LEN {
        return;
    }
    let key = format!("{connection_id}|{model}");
    let now = Utc::now();
    let mut cache = QUOTA.lock();
    if !cache.roster_miss.contains_key(&key) && cache.roster_miss.len() >= ROSTER_MISS_MAX_ENTRIES {
        cache.roster_miss.retain(|_, until| *until > now);
        if cache.roster_miss.len() >= ROSTER_MISS_MAX_ENTRIES {
            // Fail open: a full table must never be the reason a request is refused.
            return;
        }
    }
    cache.roster_miss.insert(key, now + ROSTER_MISS_TTL);
    tracing::warn!(connection = connection_id, model, "antigravity upstream does not serve model");
}

/// An unknown or empty roster lets everything through so a fresh account is not blanked.
fn roster_serves(cache: &QuotaCache, connection_id: &str, model: &str) -> bool {
    let Some(roster) = cache.roster.get(connection_id).filter(|roster| !roster.is_empty()) else {
        return true;
    };
    roster.contains(model) || synonym(model).is_some_and(|canonical| roster.contains(canonical))
}

/// Whether the cache says `connection_id` must not serve `model` right now (Go
/// `IsAntigravityModelBlocked`).
pub fn is_model_blocked(connection_id: &str, model: &str) -> bool {
    if connection_id.is_empty() || model.is_empty() {
        return false;
    }
    let now = Utc::now();
    let mut cache = QUOTA.lock();
    if !roster_serves(&cache, connection_id, model) {
        let key = format!("{connection_id}|{model}");
        match cache.roster_miss.get(&key).copied() {
            Some(until) if until > now => return true,
            Some(_) => {
                cache.roster_miss.remove(&key);
            }
            None => {}
        }
    }
    let Some(quotas) = cache.quotas.get(connection_id).filter(|quotas| !quotas.is_empty()) else {
        return false;
    };
    let mut names = vec![model];
    names.extend(synonym(model).filter(|canonical| *canonical != model));
    names.extend(match model {
        "gemini-4-argon" => &["gemini-4-argon-high", "gemini-4-argon-medium"][..],
        "gemini-4-carbon" => &["gemini-4-carbon-high", "gemini-4-carbon-medium"],
        "gemini-4-neon" => &["gemini-4-neon-high", "gemini-4-neon-medium"],
        "claude-sonnet-5-5" => &["claude-sonnet-5-5-medium", "claude-sonnet-5-5-high"],
        "claude-opus-5-5" => &["claude-opus-5-5-medium", "claude-opus-5-5-high"],
        _ => &[],
    });
    if names
        .iter()
        .any(|name| quotas.get(*name).is_some_and(|quota| quota.exhausted(now)))
    {
        return true;
    }
    // Family weekly and 5h-session buckets: session exhaustion blocks the family even when the
    // weekly one remains.
    let exhausted = |keys: &[&str]| {
        keys.iter()
            .any(|key| quotas.get(*key).is_some_and(|quota| quota.exhausted(now)))
    };
    let gemini = ["gemini_weekly", "gemini_session"];
    if model.contains("argon") {
        let argon = ["gemini_argon_weekly", "argon_weekly", "gemini_argon_session", "argon_session"];
        if argon.iter().any(|key| quotas.contains_key(*key)) {
            exhausted(&argon)
        } else {
            // Ultra plans share the main Gemini bucket when there is no separate Argon summary.
            exhausted(&gemini)
        }
    } else if model.starts_with("gemini-") {
        exhausted(&gemini)
    } else if model.starts_with("claude-") || model.starts_with("gpt-") {
        exhausted(&["claude_gpt_weekly", "claude_gpt_session"])
    } else {
        false
    }
}

fn parse_reset(raw: Option<&Value>) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw?.as_str()?)
        .ok()
        .map(|reset| reset.with_timezone(&Utc))
}

/// Go `ParseWeeklyQuotaSummary`: `retrieveUserQuotaSummary` groups folded into family buckets
/// (`gemini_weekly`, `gemini_argon_session`, `claude_gpt_weekly`, ...).
pub fn parse_weekly_summary(raw: &[u8]) -> Quotas {
    let Ok(payload) = serde_json::from_slice::<Value>(raw) else {
        return Quotas::new();
    };
    let groups = payload
        .get("groups")
        .and_then(Value::as_array)
        .filter(|groups| !groups.is_empty())
        .or_else(|| {
            payload
                .get("quotaSummary")
                .and_then(|summary| summary.get("groups"))
                .and_then(Value::as_array)
        });
    let mut result = Quotas::new();
    for group in groups.into_iter().flatten() {
        let name = group
            .get("displayName")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_lowercase();
        let argon = name.contains("argon");
        let gemini = !argon && name.contains("gemini");
        let claude_gpt = name.contains("claude") || name.contains("gpt");
        if !argon && !gemini && !claude_gpt {
            continue;
        }
        for bucket in group.get("buckets").and_then(Value::as_array).into_iter().flatten() {
            let text = |key: &str| {
                bucket
                    .get(key)
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_lowercase()
            };
            let window = text("window");
            let label = format!("{} {}", text("bucketId"), text("displayName"));
            let weekly = window == "weekly" || label.contains("weekly");
            let session = window == "5h"
                || window == "daily"
                || label.contains("five hour")
                || label.contains("5h")
                || label.contains("daily");
            let disabled = bucket.get("disabled").and_then(Value::as_bool) == Some(true);
            if (!weekly && !session) || (disabled && weekly) {
                continue;
            }
            let fraction = if disabled {
                0.0
            } else if let Some(fraction) = bucket.get("remainingFraction").and_then(Value::as_f64) {
                fraction.clamp(0.0, 1.0)
            } else {
                // Unknown stays unknown rather than reading as exhausted.
                continue;
            };
            let family = if argon {
                "gemini_argon"
            } else if claude_gpt {
                "claude_gpt"
            } else {
                "gemini"
            };
            let key = format!("{family}_{}", if weekly { "weekly" } else { "session" });
            if result.contains_key(&key) {
                continue;
            }
            let quota = ModelQuota {
                remaining_percentage: fraction * 100.0,
                reset_at: parse_reset(bucket.get("resetTime")),
            };
            if argon {
                result.insert(key.replacen("gemini_", "", 1), quota);
            }
            result.insert(key, quota);
        }
    }
    result
}

fn quota_request(
    client: &impl Dial,
    url: String,
    access_token: &str,
    project_id: &str,
) -> reqwest::RequestBuilder {
    let body = if project_id.is_empty() {
        json!({})
    } else {
        json!({"project": project_id})
    };
    client
        .post(url)
        .bearer_auth(access_token)
        .header("User-Agent", CLI_USER_AGENT)
        .header("X-Client-Name", "antigravity")
        .header("X-Client-Version", CLI_VERSION)
        .json(&body)
        .timeout(Duration::from_secs(10))
}

/// Go `FetchAntigravityWeeklyQuota`: best-effort, cached for 3 minutes per token and project.
async fn fetch_weekly_quota(
    client: &impl Dial,
    base: &str,
    access_token: &str,
    project_id: &str,
) -> Option<Quotas> {
    let cache_key = format!("{access_token}::{project_id}");
    let now = Utc::now();
    if let Some((at, quotas)) = QUOTA.lock().weekly.get(&cache_key)
        && now - *at < WEEKLY_TTL
    {
        return Some(quotas.clone());
    }
    let response = quota_request(
        client,
        format!("{base}/v1internal:retrieveUserQuotaSummary"),
        access_token,
        project_id,
    )
    .send()
    .await
    .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let parsed = parse_weekly_summary(&response.bytes().await.ok()?);
    if !parsed.is_empty() {
        let mut cache = QUOTA.lock();
        cache.weekly.insert(cache_key, (now, parsed.clone()));
        cache.weekly.retain(|_, (at, _)| now - *at < WEEKLY_TTL * 2);
    }
    Some(parsed)
}

/// Fetches live quota from `fetchAvailableModels` and replaces the connection's cache entry (Go
/// `RefreshAntigravityQuota`). Refreshes of one connection coalesce and a fresh one inside 30s
/// answers from the cache. `None` is "no usable quota" (auth refused, or a failed call).
pub async fn refresh_quota(
    client: &impl Dial,
    connection_id: &str,
    access_token: &str,
    project_id: &str,
) -> Option<Quotas> {
    if connection_id.is_empty() || access_token.is_empty() {
        return None;
    }
    let flight = REFRESHING
        .lock()
        .entry(connection_id.to_owned())
        .or_default()
        .clone();
    let _flight = flight.lock().await;
    let now = Utc::now();
    {
        let mut cache = QUOTA.lock();
        let cached = cache.quotas.get(connection_id).cloned();
        let recent = cache
            .last_refresh
            .get(connection_id)
            .is_some_and(|at| {
                now - *at
                    < chrono::Duration::milliseconds(
                        MIN_QUOTA_REFRESH_INTERVAL_MS.load(std::sync::atomic::Ordering::Relaxed),
                    )
            });
        if recent && cached.is_some() {
            return cached;
        }
        cache.last_refresh.insert(connection_id.to_owned(), now);
    }
    let base = QUOTA_BASE_URL.lock().clone();
    let response = quota_request(
        client,
        format!("{base}/v1internal:fetchAvailableModels"),
        access_token,
        project_id,
    )
    .send()
    .await
    .map_err(|error| tracing::warn!(connection = connection_id, %error, "antigravity quota refresh failed"))
    .ok()?;
    let status = response.status();
    if matches!(status.as_u16(), 401 | 403) {
        tracing::warn!(connection = connection_id, status = status.as_u16(), "antigravity quota API auth error");
        return None;
    }
    if !status.is_success() {
        tracing::warn!(connection = connection_id, status = status.as_u16(), "antigravity quota API non-200");
        return None;
    }
    let data: Value = response.json().await.ok()?;
    let models = data.get("models").and_then(Value::as_object);
    let mut quotas = Quotas::new();
    for (name, model) in models.into_iter().flatten() {
        let Some(info) = model.get("quotaInfo").filter(|info| !info.is_null()) else {
            continue;
        };
        if model.get("isInternal").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        quotas.insert(
            name.clone(),
            ModelQuota {
                remaining_percentage: info
                    .get("remainingFraction")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0)
                    * 100.0,
                reset_at: parse_reset(info.get("resetTime")),
            },
        );
    }
    // Free-tier accounts report weekly quotas only.
    if quotas.is_empty()
        && let Some(weekly) = fetch_weekly_quota(client, &base, access_token, project_id).await
    {
        quotas.extend(weekly);
    }
    for (name, quota) in &quotas {
        if let Some(reset_at) = quota.reset_at {
            crate::quota::observe(
                &format!("{connection_id}/{name}"),
                quota.remaining_percentage,
                reset_at,
                now,
            );
        }
    }
    let mut guard = QUOTA.lock();
    let cache = &mut *guard;
    // Re-assert active strike blocks so an optimistic reading cannot resurrect a tripped pair.
    let prefix = format!("{connection_id}|");
    cache.strike_blocks.retain(|key, until| {
        let Some(model) = key.strip_prefix(&prefix) else {
            return true;
        };
        if *until > now {
            quotas.insert(
                model.to_owned(),
                ModelQuota {
                    remaining_percentage: 0.0,
                    reset_at: Some(*until),
                },
            );
            true
        } else {
            cache.strikes.remove(key);
            false
        }
    });
    if let Some(models) = models.filter(|models| !models.is_empty()) {
        cache
            .roster
            .insert(connection_id.to_owned(), models.keys().cloned().collect());
    }
    cache.quotas.insert(connection_id.to_owned(), quotas.clone());
    Some(quotas)
}

/// What a 409 or 429 from the upstream knows, for [`handle_quota_error`].
pub struct QuotaError<'a> {
    pub connection_id: &'a str,
    pub status: u16,
    pub model: &'a str,
    pub access_token: &'a str,
    pub project_id: &'a str,
    pub error_message: &'a str,
}

/// Go `HandleAntigravityQuotaError`: refreshes live quota after a 409/429 and returns when the
/// model's quota resets if it is exhausted. A 429 naming a quota marker while the quota still
/// reads positive strikes; the third strike within 60s blocks the pair for 15 minutes.
pub async fn handle_quota_error(
    client: &impl Dial,
    error: QuotaError<'_>,
) -> Option<DateTime<Utc>> {
    if error.status != 409 && error.status != 429 {
        return None;
    }
    let quotas = refresh_quota(client, error.connection_id, error.access_token, error.project_id)
        .await
        .filter(|quotas| !quotas.is_empty())?;
    let mut names = vec![error.model];
    names.extend(synonym(error.model).filter(|canonical| *canonical != error.model));
    let now = Utc::now();
    let marker = QUOTA_ERROR_MARKERS
        .iter()
        .any(|marker| error.error_message.contains(marker));
    for name in names {
        let Some(quota) = quotas.get(name) else {
            continue;
        };
        if quota.exhausted(now) {
            return quota.reset_at;
        }
        if quota.remaining_percentage <= 0.0 {
            continue;
        }
        // Generic or content-triggered 429s never strike.
        if !marker {
            if error.status == 429 {
                return None;
            }
            continue;
        }
        let key = format!("{}|{name}", error.connection_id);
        let mut guard = QUOTA.lock();
        let cache = &mut *guard;
        let strikes = cache.strikes.entry(key.clone()).or_default();
        strikes.retain(|at| *at > now - STRIKE_WINDOW);
        strikes.push(now);
        if strikes.len() >= STRIKE_THRESHOLD {
            let until = now + STRIKE_BLOCK;
            cache.strike_blocks.insert(key, until);
            cache
                .quotas
                .entry(error.connection_id.to_owned())
                .or_default()
                .insert(
                    name.to_owned(),
                    ModelQuota {
                        remaining_percentage: 0.0,
                        reset_at: Some(until),
                    },
                );
            tracing::warn!(connection = error.connection_id, model = name, %until,
                "antigravity optimistic quota strike-break: 3x429 within 60s, blocked 15m");
            return Some(until);
        }
    }
    None
}

#[cfg(test)]
#[path = "antigravity_roster_tests.rs"]
mod roster_tests;
