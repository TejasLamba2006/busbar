//! Stealth mode for chat.deepseek.com: the difference between a browser-login provider that
//! survives and one whose account gets muted.
//!
//! The credential is a consumer account, and everything about a request says whether a browser
//! made it: the header set of the current web client, the attestation headers the site fetches
//! from its own hosts, how many requests one account makes at once, and whether a conversation is
//! replayed as one growing thread or re-sent whole on every turn (the quadratic growth the site
//! answers with account-level enforcement). Stealth is on by default and off per connection with
//! `providerSpecificData.stealth = false`, for a diagnosed comparison against the plain path.

use parking_lot::{Mutex, RwLock};
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

pub const WEB_BASE: &str = "https://chat.deepseek.com";
pub const COMPLETION_PATH: &str = "/api/v0/chat/completion";
pub const POW_ALGORITHM: &str = "DeepSeekHashV1";
/// The build the fingerprint was captured from; the UA must agree with the client version.
pub const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/152.0.0.0 Safari/537.36";
/// The version the live site sends (it answers a stale one with code 40005).
pub const CLIENT_VERSION: &str = "2.10.0";

pub const DEFAULT_CONCURRENCY: i64 = 1;
pub const DEFAULT_JITTER_MS: i64 = 400;
pub const DEFAULT_CALL_GAP_MS: i64 = 4000;
pub const QUEUE_WAIT: Duration = Duration::from_secs(30);
pub const ACCESS_TOKEN_TTL: Duration = Duration::from_secs(3600);
const MAX_CACHED_TOKENS: usize = 100;

#[derive(Debug, Clone, Default)]
pub struct Stealth {
    /// Off restores the plain path: the minimal header set, a fresh session per request and no
    /// attestation fetch.
    pub enabled: bool,
    pub persist_session: bool,
    /// Cap on in-flight requests per account; 0 disables it.
    pub max_concurrency: i64,
    /// Upper bound of the random pause before the first upstream call.
    pub jitter: Duration,
    /// Upper bound of the randomized quiet window held after a turn.
    pub call_gap: Duration,
    pub cookie: String,
    #[expect(dead_code, reason = "Go request profile retains device ID for fingerprint parity")]
    pub device_id: String,
}

pub fn conn_bool(conn: &Map<String, Value>, key: &str, fallback: bool) -> bool {
    match conn.get(key) {
        Some(Value::Bool(value)) => *value,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|value| value != 0.0),
        Some(Value::String(text)) => match text.trim().to_ascii_lowercase().as_str() {
            "1" | "t" | "true" => true,
            "0" | "f" | "false" => false,
            _ => fallback,
        },
        _ => fallback,
    }
}

pub fn conn_int(conn: &Map<String, Value>, key: &str, fallback: i64) -> i64 {
    match conn.get(key) {
        Some(Value::Number(number)) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|value| value as i64))
            .unwrap_or(fallback),
        Some(Value::String(text)) => text.trim().parse().unwrap_or(fallback),
        _ => fallback,
    }
}

pub fn conn_string(conn: &Map<String, Value>, key: &str) -> String {
    conn.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_owned()
}

fn millis(value: i64) -> Duration {
    Duration::from_millis(value.max(0) as u64)
}

/// Reads the per-connection options. Every knob defaults to the browser-parity value; only an
/// explicit `stealth: false` opts out.
pub fn stealth_for(conn: &Map<String, Value>) -> Stealth {
    if !conn_bool(conn, "stealth", true) {
        return Stealth::default();
    }
    Stealth {
        enabled: true,
        persist_session: conn_bool(conn, "persistSession", true),
        max_concurrency: conn_int(conn, "maxConcurrency", DEFAULT_CONCURRENCY).max(0),
        jitter: millis(conn_int(conn, "jitterMs", DEFAULT_JITTER_MS)),
        call_gap: millis(conn_int(conn, "callGapMs", DEFAULT_CALL_GAP_MS)),
        cookie: conn_string(conn, "deepSeekCookie"),
        device_id: conn_string(conn, "deepSeekDeviceId"),
    }
}

// ---- endpoints -------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Endpoints {
    pub users_current: String,
    pub session_create: String,
    pub session_delete: String,
    pub pow_challenge: String,
    pub completion: String,
}

/// Every sibling endpoint is the completion endpoint's root with its last segment swapped, so a
/// connection's base URL override moves the whole turn.
pub fn endpoints_for(base_url: &str) -> Endpoints {
    let completion = base_url.trim().trim_end_matches('/').to_owned();
    let root = completion
        .strip_suffix("/chat/completion")
        .unwrap_or(&completion)
        .to_owned();
    Endpoints {
        users_current: format!("{root}/users/current"),
        session_create: format!("{root}/chat_session/create"),
        session_delete: format!("{root}/chat_session/delete"),
        pow_challenge: format!("{root}/chat/create_pow_challenge"),
        completion,
    }
}

/// `scheme://host` the browser fingerprint headers must name.
pub fn origin_of(base_url: &str) -> String {
    let base = base_url.trim();
    let Some((scheme, rest)) = base.split_once("://") else {
        return WEB_BASE.to_owned();
    };
    let host = rest.split('/').next().unwrap_or(rest);
    format!("{scheme}://{host}")
}

pub fn chat_page_url(origin: &str, session_id: &str) -> String {
    if session_id.is_empty() {
        format!("{origin}/")
    } else {
        format!("{origin}/a/chat/s/{session_id}")
    }
}

// ---- headers ---------------------------------------------------------------------------

/// The order Chrome wrote an API request in (captured from a real netlog).
pub const API_HEADER_ORDER: &[&str] = &[
    "authorization",
    "accept-language",
    "user-agent",
    "content-type",
    "accept",
    "origin",
    "sec-fetch-site",
    "sec-fetch-mode",
    "sec-fetch-dest",
    "referer",
    "accept-encoding",
    "cookie",
    "priority",
];

pub type Headers = HashMap<String, String>;

fn map_of(pairs: &[(&str, &str)]) -> Headers {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect()
}

/// Headers every `/api/v0/*` chat call carries. There is deliberately no `x-client-*` block (the
/// chat calls are issued below the interceptor that adds it) and no `sec-ch-ua*` hints (no browser
/// sends them on an API call).
pub fn api_base_headers(origin: &str) -> Headers {
    let mut headers = map_of(&[
        ("accept", "*/*"),
        ("accept-language", "en-US,en;q=0.9"),
        ("content-type", "application/json"),
        ("sec-fetch-dest", "empty"),
        ("sec-fetch-mode", "cors"),
        ("sec-fetch-site", "same-origin"),
        ("user-agent", USER_AGENT),
        ("priority", "u=1, i"),
    ]);
    headers.insert("referer".into(), format!("{origin}/"));
    headers
}

pub fn browser_headers(origin: &str, extra: &Headers) -> Headers {
    let mut headers = api_base_headers(origin);
    headers.extend(extra.clone());
    headers
}

/// The set this provider sent before stealth mode existed, kept for `stealth: false`.
pub fn plain_headers(origin: &str, extra: &Headers) -> Headers {
    let mut headers = map_of(&[
        ("accept", "*/*"),
        ("accept-language", "en-US,en;q=0.9"),
        ("user-agent", USER_AGENT),
        ("x-client-bundle-id", "com.deepseek.chat"),
        ("x-client-locale", "en_US"),
        ("x-client-platform", "web"),
        ("x-client-version", CLIENT_VERSION),
    ]);
    headers.insert("origin".into(), origin.to_owned());
    headers.insert("referer".into(), format!("{origin}/"));
    headers.extend(extra.clone());
    headers
}

/// The fingerprint, for the dashboard probe: a probe judging a credential against another header
/// set than the executor's says nothing about whether the turn will pass.
pub fn probe_headers() -> Headers {
    browser_headers(WEB_BASE, &Headers::new())
}

// ---- pacing ----------------------------------------------------------------------------

/// A random pause up to `window` before the first upstream call: a burst of turns arriving in
/// lockstep does not look like a person typing.
pub async fn pause(window: Duration) {
    if window.is_zero() {
        return;
    }
    let delay = Duration::from_nanos(rand::random_range(0..window.as_nanos() as u64));
    tokio::time::sleep(delay).await;
}

/// The quiet window after a turn, drawn from `[gap/2, gap]` so the 4s default reads as 2-4s: a
/// constant interval is a scheduler's signature.
pub fn draw_turn_gap(upper: Duration) -> Duration {
    if upper.is_zero() {
        return Duration::ZERO;
    }
    let half = upper / 2;
    half + Duration::from_nanos(rand::random_range(0..=half.as_nanos() as u64))
}

/// Production always randomizes; the test build collapses the gap so consecutive turns of one
/// test do not sit out the quiet window.
pub fn turn_gap(upper: Duration) -> Duration {
    if cfg!(test) {
        Duration::ZERO
    } else {
        draw_turn_gap(upper)
    }
}

// ---- per-account gate ------------------------------------------------------------------

#[derive(Default)]
pub struct Gate {
    slots: Mutex<HashMap<String, Arc<Semaphore>>>,
}

/// A held slot. Releasing twice must not free it twice, or the cap would leak capacity on every
/// path that releases more than once.
#[derive(Clone)]
pub struct Release(Arc<ReleaseInner>);

struct ReleaseInner {
    done: AtomicBool,
    semaphore: Option<Arc<Semaphore>>,
}

impl Release {
    fn none() -> Self {
        Self(Arc::new(ReleaseInner {
            done: AtomicBool::new(true),
            semaphore: None,
        }))
    }

    pub fn release(&self) {
        if !self.0.done.swap(true, Ordering::SeqCst)
            && let Some(semaphore) = &self.0.semaphore
        {
            semaphore.add_permits(1);
        }
    }
}

impl Gate {
    fn slots_for(&self, key: &str, capacity: usize) -> Arc<Semaphore> {
        self.slots
            .lock()
            .entry(key.to_owned())
            .or_insert_with(|| Arc::new(Semaphore::new(capacity)))
            .clone()
    }

    /// Takes a slot for `key`, waiting up to `wait`. The caller must release on every path,
    /// failed ones included: a leaked slot permanently narrows the account.
    pub async fn acquire(
        &self,
        cancel: &CancellationToken,
        key: &str,
        capacity: i64,
        wait: Duration,
    ) -> Result<Release, String> {
        if capacity <= 0 || key.is_empty() {
            return Ok(Release::none());
        }
        let semaphore = self.slots_for(key, capacity as usize);
        let held = |semaphore: Arc<Semaphore>| {
            Release(Arc::new(ReleaseInner {
                done: AtomicBool::new(false),
                semaphore: Some(semaphore),
            }))
        };
        // A free slot is taken before any timer is armed, so a zero wait still serves it.
        if let Ok(permit) = semaphore.clone().try_acquire_owned() {
            permit.forget();
            return Ok(held(semaphore));
        }
        tokio::select! {
            permit = semaphore.clone().acquire_owned() => {
                permit.map_err(|error| error.to_string())?.forget();
                Ok(held(semaphore))
            }
            () = cancel.cancelled() => Err("context canceled".into()),
            () = tokio::time::sleep(wait) => Err(format!(
                "{capacity} requests already in flight for this account; waited {}s",
                wait.as_secs()
            )),
        }
    }
}

pub static GATES: LazyLock<Gate> = LazyLock::new(Gate::default);

/// Frees the account's slot after the randomized quiet window, so the next turn on the same
/// account cannot begin in the breath this one ended. A timer, not a blocking sleep: the client's
/// answer is already written.
pub fn release_after_turn(release: Release, gap: Duration) {
    let delay = turn_gap(gap);
    if delay.is_zero() {
        release.release();
        return;
    }
    tokio::spawn(async move {
        tokio::time::sleep(delay).await;
        release.release();
    });
}

// ---- access-token cache ----------------------------------------------------------------

#[derive(Default)]
pub struct TokenCache {
    items: Mutex<HashMap<String, (String, Instant)>>,
}

impl TokenCache {
    pub fn get(&self, user_token: &str) -> Option<String> {
        let items = self.items.lock();
        let (token, expires) = items.get(user_token)?;
        (Instant::now() < *expires).then(|| token.clone())
    }

    pub fn put(&self, user_token: &str, access_token: &str) {
        let mut items = self.items.lock();
        if !items.contains_key(user_token)
            && items.len() >= MAX_CACHED_TOKENS
            && let Some(oldest) = items
                .iter()
                .min_by_key(|(_, (_, expires))| *expires)
                .map(|(key, _)| key.clone())
        {
            items.remove(&oldest);
        }
        items.insert(
            user_token.to_owned(),
            (access_token.to_owned(), Instant::now() + ACCESS_TOKEN_TTL),
        );
    }

    /// Dropped on any auth failure so a rejected credential is never handed out twice.
    pub fn drop_token(&self, user_token: &str) {
        self.items.lock().remove(user_token);
    }
}

pub static TOKENS: LazyLock<TokenCache> = LazyLock::new(TokenCache::default);

// ---- attestation -----------------------------------------------------------------------

pub const HIF_LEIM_URL: &str = "https://hif-leim.deepseek.com/query";
pub const HIF_DLIQ_URL: &str = "https://hif-dliq.deepseek.com/query";
pub const HIF_DEFAULT_TTL: Duration = Duration::from_secs(600);
const HIF_TIMEOUT: Duration = Duration::from_secs(10);

/// The attestation hosts, overridable so a test can point a whole turn at a stub.
pub static HIF_LEIM_OVERRIDE: RwLock<String> = RwLock::new(String::new());
pub static HIF_DLIQ_OVERRIDE: RwLock<String> = RwLock::new(String::new());

fn hif_url(slot: &RwLock<String>, default: &str) -> String {
    let value = slot.read();
    if value.is_empty() {
        default.to_owned()
    } else {
        value.clone()
    }
}

/// `x-hif-leim` / `x-hif-dliq` are signed values the browser fetches from two dedicated hosts and
/// caches for the TTL the answer announces. They are a token to collect, not a signature to
/// reverse. A stale value is reused when a refresh fails: a header the site issued a minute ago is
/// better evidence of a browser than none.
#[derive(Default)]
pub struct HifCache {
    values: Mutex<HashMap<String, (String, Instant)>>,
}

impl HifCache {
    pub fn store(&self, key: &str, value: &str, ttl: Duration) {
        self.values
            .lock()
            .insert(key.to_owned(), (value.to_owned(), Instant::now() + ttl));
    }

    fn fresh(&self, key: &str) -> Option<String> {
        let values = self.values.lock();
        let (value, expires) = values.get(key)?;
        (Instant::now() < *expires).then(|| value.clone())
    }

    fn stale(&self, key: &str) -> String {
        self.values
            .lock()
            .get(key)
            .map(|(value, _)| value.clone())
            .unwrap_or_default()
    }

    #[cfg_attr(not(test), expect(dead_code, reason = "Go HIF cache reset seam supports deterministic parity tests"))]
    pub fn clear(&self) {
        self.values.lock().clear();
    }

    /// One attestation value over the plain client, refreshed when its TTL has passed.
    pub async fn value(
        &self,
        client: &impl crate::relay::Dial,
        key: &str,
        url: &str,
        origin: &str,
    ) -> String {
        if let Some(value) = self.fresh(key) {
            return value;
        }
        match fetch_attestation(client, url, origin).await {
            Some((value, ttl)) => {
                self.store(key, &value, ttl);
                value
            }
            None => self.stale(key),
        }
    }

    /// The attestation headers for a completion call; empty when nothing could be fetched.
    pub async fn headers(&self, client: &impl crate::relay::Dial, origin: &str) -> Headers {
        let mut out = Headers::new();
        for (key, url, field) in [
            (
                "leim",
                hif_url(&HIF_LEIM_OVERRIDE, HIF_LEIM_URL),
                "x-hif-leim",
            ),
            (
                "dliq",
                hif_url(&HIF_DLIQ_OVERRIDE, HIF_DLIQ_URL),
                "x-hif-dliq",
            ),
        ] {
            let value = self.value(client, key, &url, origin).await;
            if !value.is_empty() {
                out.insert(field.to_owned(), value);
            }
        }
        out
    }
}

pub static HIF: LazyLock<HifCache> = LazyLock::new(HifCache::default);

async fn fetch_attestation(
    client: &impl crate::relay::Dial,
    url: &str,
    origin: &str,
) -> Option<(String, Duration)> {
    // The hosts are CORS endpoints of the chat site, so the real client sends its Origin.
    let response = client
        .get(url)
        .timeout(HIF_TIMEOUT)
        .header("accept", "*/*")
        .header("accept-language", "en-US,en;q=0.9")
        .header("origin", origin)
        .header("user-agent", USER_AGENT)
        .header("x-client-version", CLIENT_VERSION)
        .header("x-client-platform", "web")
        .header("x-client-bundle-id", "com.deepseek.chat")
        .send()
        .await
        .ok()?;
    if response.status().as_u16() != 200 {
        return None;
    }
    let ttl = hif_ttl(
        response
            .headers()
            .get("x-hif-ttl")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default(),
    );
    let body = response.bytes().await.ok()?;
    let value = attestation_value(&body[..body.len().min(64 * 1024)]);
    (!value.is_empty()).then_some((value, ttl))
}

pub fn attestation_value(body: &[u8]) -> String {
    serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|answer| {
            answer
                .pointer("/data/biz_data/value")
                .and_then(Value::as_str)
                .map(|value| value.trim().to_owned())
        })
        .unwrap_or_default()
}

/// The announced cache lifetime, falling back to the documented default rather than a zero TTL.
pub fn hif_ttl(header: &str) -> Duration {
    match header.trim().parse::<i64>() {
        Ok(seconds) if seconds > 0 => Duration::from_secs(seconds as u64),
        _ => HIF_DEFAULT_TTL,
    }
}
