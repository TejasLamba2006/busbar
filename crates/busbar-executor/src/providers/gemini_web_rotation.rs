//! Renewal of a Gemini Web session's `__Secure-1PSIDTS`. The cookie carries a session into the
//! model registry and the site rotates it every few minutes, so a credential that is not
//! renewed falls back to one model and has to be pasted again.

use parking_lot::{Mutex, RwLock};
use regex::Regex;
use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use super::payload::{CORS_ORDER, HeaderValues, NAVIGATION_ORDER, ORIGIN, USER_AGENT};
use super::session::{Session, SetCookie};

const ROTATE_TIMEOUT: Duration = Duration::from_secs(20);

/// Renewal endpoints. Statics so a test can point them at its own server: they live on another
/// host from the site.
pub static ROTATE_POST_URL: RwLock<String> = RwLock::new(String::new());
pub static ROTATE_PAGE_URL: RwLock<String> = RwLock::new(String::new());
pub static ROTATE_ORIGIN: RwLock<String> = RwLock::new(String::new());

const DEFAULT_POST_URL: &str = "https://accounts.google.com/RotateCookies";
const DEFAULT_PAGE_URL: &str = "https://accounts.google.com/RotateCookiesPage?og_pid=658&rot=3&origin=https%3A%2F%2Fgemini.google.com&exp_id=0";
const DEFAULT_ORIGIN: &str = "https://accounts.google.com";

fn endpoint(slot: &RwLock<String>, default: &str) -> String {
    let value = slot.read();
    if value.is_empty() {
        default.to_owned()
    } else {
        value.clone()
    }
}

pub fn post_url() -> String {
    endpoint(&ROTATE_POST_URL, DEFAULT_POST_URL)
}
pub fn page_url() -> String {
    endpoint(&ROTATE_PAGE_URL, DEFAULT_PAGE_URL)
}
pub fn rotate_origin() -> String {
    endpoint(&ROTATE_ORIGIN, DEFAULT_ORIGIN)
}

/// Must be sent verbatim, leading zeros included: it is not a JSON value this code builds.
const SENTINEL: &str = r#"[000,"-0000000000000000000"]"#;

pub const MIN_INTERVAL: Duration = Duration::from_secs(60);
pub const DEFAULT_INTERVAL: Duration = Duration::from_secs(9 * 60);
pub const MAX_INTERVAL: Duration = Duration::from_secs(3600);
/// Left alone after a renewal: a second call in the same minute earns an HTTP 429.
pub const GRACE: Duration = Duration::from_secs(2 * 60);
pub const INITIAL_DELAY: Duration = Duration::from_secs(30);
pub const TICK_INTERVAL: Duration = Duration::from_secs(60);
pub const ROTATION_ENV: &str = "GEMINI_WEB_ROTATION";

/// The cookies that carry the session itself; the others (`NID` above all) are refreshed on
/// every answer, a refusal included, so they say nothing about whether a renewal happened.
const SESSION_CARRYING: &[&str] = &[
    "__Secure-1PSID",
    "__Secure-1PSIDTS",
    "__Secure-3PSID",
    "__Secure-3PSIDTS",
];

static INIT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"init\('([^']{4,64})'\s*,\s*([0-9.]+)\s*,[^)]*?([0-9.]+)\s*\)").expect("pattern")
});

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RotateResult {
    /// The status the site answered with; 0 when no call was made.
    pub status: u16,
    pub rotated: bool,
    /// The credential after the rotation.
    pub cookie: String,
    pub next_interval: Duration,
}

/// `(rotation id, interval)` from the page the browser's iframe loads.
pub fn parse_rotate_page(body: &str) -> Option<(String, Duration)> {
    let found = INIT.captures(body)?;
    let interval = found[3]
        .parse::<f64>()
        .map(|seconds| Duration::from_secs(seconds as u64))
        .unwrap_or(Duration::ZERO);
    Some((found[1].to_owned(), interval))
}

/// Keeps the site's own interval inside what the cookie's lifetime allows.
pub fn clamp_interval(interval: Duration) -> Duration {
    if interval.is_zero() {
        DEFAULT_INTERVAL
    } else {
        interval.clamp(MIN_INTERVAL, MAX_INTERVAL)
    }
}

/// Merges issued cookies into a credential. A deleted cookie is removed; one the site did not
/// mention keeps its value. `changed` means a cookie that carries the session moved, not that
/// the site sent anything.
pub fn absorb_set_cookies(cookie: &str, issued: &[SetCookie]) -> (String, bool) {
    if issued.is_empty() {
        return (cookie.to_owned(), false);
    }
    let mut order: Vec<String> = Vec::new();
    let mut values: HashMap<String, String> = HashMap::new();
    for part in cookie.split(';') {
        if let Some((name, value)) = part.trim().split_once('=') {
            let name = name.trim();
            if name.is_empty() {
                continue;
            }
            if !values.contains_key(name) {
                order.push(name.to_owned());
            }
            values.insert(name.to_owned(), value.trim().to_owned());
        }
    }
    let mut changed = false;
    for cookie in issued {
        let name = cookie.name.trim();
        if name.is_empty() {
            continue;
        }
        let carries = SESSION_CARRYING.contains(&name);
        if cookie.deleted {
            if values.remove(name).is_some() && carries {
                changed = true;
            }
            continue;
        }
        match values.get(name) {
            Some(existing) if *existing == cookie.value => {}
            Some(_) => changed |= carries,
            None => {
                changed |= carries;
                order.push(name.to_owned());
            }
        }
        values.insert(name.to_owned(), cookie.value.clone());
    }
    if !changed {
        return (cookie.to_owned(), false);
    }
    let merged = order
        .iter()
        .filter_map(|name| values.get(name).map(|value| format!("{name}={value}")))
        .collect::<Vec<_>>()
        .join("; ");
    (merged, true)
}

impl Session {
    async fn post_rotate(&self, target: &str, body: &str) -> Result<(u16, Vec<SetCookie>), String> {
        let mut values = HeaderValues::new();
        let origin = rotate_origin();
        values.insert("content-type".into(), "application/json".into());
        values.insert("referer".into(), format!("{origin}/"));
        values.insert("origin".into(), origin);
        values.insert("sec-fetch-site".into(), "same-origin".into());
        values.insert("user-agent".into(), USER_AGENT.into());
        self.share_credential_to(target);
        let response = self
            .dispatch(
                reqwest::Method::POST,
                target,
                Some(body.as_bytes().to_vec()),
                values,
                CORS_ORDER,
                Some(ROTATE_TIMEOUT),
            )
            .await
            .map_err(|error| format!("gemini-web: rotation request: {error}"))?;
        Ok((
            response.status().as_u16(),
            super::session::set_cookies(response.headers()),
        ))
    }

    async fn get_rotate_page(&self) -> Result<(u16, Vec<SetCookie>, String), String> {
        let mut values = HeaderValues::new();
        values.insert("user-agent".into(), USER_AGENT.into());
        values.insert(
            "accept".into(),
            "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,*/*;q=0.8"
                .into(),
        );
        values.insert("sec-fetch-site".into(), "same-site".into());
        values.insert("sec-fetch-mode".into(), "navigate".into());
        values.insert("sec-fetch-dest".into(), "iframe".into());
        values.insert("referer".into(), format!("{ORIGIN}/"));
        let target = page_url();
        self.share_credential_to(&target);
        let response = self
            .dispatch(
                reqwest::Method::GET,
                &target,
                None,
                values,
                NAVIGATION_ORDER,
                Some(ROTATE_TIMEOUT),
            )
            .await
            .map_err(|error| format!("gemini-web: rotation page: {error}"))?;
        let status = response.status().as_u16();
        let cookies = super::session::set_cookies(response.headers());
        let body = response
            .bytes()
            .await
            .map_err(|error| format!("gemini-web: read rotation page: {error}"))?;
        Ok((
            status,
            cookies,
            String::from_utf8_lossy(&body[..body.len().min(1 << 20)]).into_owned(),
        ))
    }

    /// Renews a credential's session cookies: the sentinel POST first, then the iframe page the
    /// browser itself falls back to (a second call in the same minute earns a 429, so the two
    /// are never made together).
    pub async fn rotate(&self, credential: &str) -> RotateResult {
        let mut result = RotateResult {
            status: 0,
            rotated: false,
            cookie: credential.to_owned(),
            next_interval: DEFAULT_INTERVAL,
        };
        let post = post_url();
        let Ok((status, issued)) = self.post_rotate(&post, SENTINEL).await else {
            return result;
        };
        result.status = status;
        let (merged, changed) = absorb_set_cookies(credential, &issued);
        if changed {
            result.cookie = merged;
            result.rotated = true;
        }
        if status == 200 && result.rotated {
            return result;
        }
        let Ok((page_status, page_cookies, page_body)) = self.get_rotate_page().await else {
            return result;
        };
        if result.status == 0 {
            result.status = page_status;
        }
        let (merged, changed) = absorb_set_cookies(&result.cookie, &page_cookies);
        if changed {
            result.cookie = merged;
            result.rotated = true;
        }
        if page_status != 200 {
            return result;
        }
        let Some((rotation_id, interval)) = parse_rotate_page(&page_body) else {
            return result;
        };
        if !interval.is_zero() {
            result.next_interval = clamp_interval(interval);
        }
        let body = format!("[658,{}]", serde_json::json!(rotation_id));
        let Ok((status, issued)) = self.post_rotate(&post, &body).await else {
            return result;
        };
        result.status = status;
        let (merged, changed) = absorb_set_cookies(&result.cookie, &issued);
        if changed {
            result.cookie = merged;
            result.rotated = true;
        }
        result
    }
}

// ---- schedule --------------------------------------------------------------------------

static DUE: LazyLock<Mutex<HashMap<String, Instant>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Whether the renewal runs. Only an explicit "off" turns it off: a credential that is never
/// renewed falls back to one model within minutes.
pub fn enabled() -> bool {
    enabled_for(&std::env::var(ROTATION_ENV).unwrap_or_default())
}

pub fn enabled_for(value: &str) -> bool {
    !matches!(
        value.trim().to_lowercase().as_str(),
        "off" | "0" | "false" | "no" | "disabled"
    )
}

pub fn is_due(connection_id: &str) -> bool {
    DUE.lock()
        .get(connection_id)
        .is_none_or(|next| Instant::now() > *next)
}

pub fn note(connection_id: &str, interval: Duration) {
    let interval = if interval.is_zero() {
        DEFAULT_INTERVAL
    } else {
        interval
    };
    DUE.lock()
        .insert(connection_id.to_owned(), Instant::now() + interval + GRACE);
}

pub fn forget(connection_id: &str) {
    DUE.lock().remove(connection_id);
}

/// The accounts the loop keeps a schedule for that are no longer live connections.
pub fn stale_keys(live: &dyn Fn(&str) -> bool) -> Vec<String> {
    DUE.lock().keys().filter(|id| !live(id)).cloned().collect()
}

// ---- the loop --------------------------------------------------------------------------

static STARTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Go `StartGeminiWebRotation`: launches the loop that renews the session cookies of every active
/// Gemini Web connection. A second call does nothing; `stop` ends the loop on shutdown.
pub fn start(repo: std::sync::Arc<busbar_db::repo::Repo>, stop: tokio_util::sync::CancellationToken) {
    if !enabled() {
        tracing::info!(setting = ROTATION_ENV, "[gemini-web] the session renewal is off");
        return;
    }
    if STARTED.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    tokio::spawn(async move {
        tokio::select! {
            _ = stop.cancelled() => return,
            _ = tokio::time::sleep(INITIAL_DELAY) => {}
        }
        let mut ticker = tokio::time::interval(TICK_INTERVAL);
        loop {
            tokio::select! {
                _ = stop.cancelled() => return,
                _ = ticker.tick() => tick(&repo, &stop).await,
            }
        }
    });
}

/// Go `geminiWebRotationTick`: renews every active connection that is due. A failure is logged
/// and skipped, never fatal.
pub async fn tick(repo: &std::sync::Arc<busbar_db::repo::Repo>, stop: &tokio_util::sync::CancellationToken) {
    let reader = repo.clone();
    let connections = match tokio::task::spawn_blocking(move || {
        reader.get_provider_connections("gemini-web", true)
    })
    .await
    {
        Ok(Ok(connections)) => connections,
        Ok(Err(error)) => {
            tracing::warn!(%error, "[gemini-web] rotation could not load the connections");
            return;
        }
        Err(_) => return,
    };
    let live = connections
        .iter()
        .map(|connection| connection.id.as_str())
        .collect::<std::collections::HashSet<_>>();
    for stale in stale_keys(&|id| live.contains(id)) {
        forget(&stale);
    }
    for connection in &connections {
        if stop.is_cancelled() {
            return;
        }
        rotate_connection(repo, connection).await;
    }
}

/// Go `geminiWebRotateConnection`. A connection with no credential, or one whose credential
/// carries no session timestamp, is left alone: there is nothing to renew.
async fn rotate_connection(
    repo: &std::sync::Arc<busbar_db::repo::Repo>,
    connection: &busbar_db::repo::ProviderConnection,
) {
    use super::payload::{cookie_header, has_session_timestamp};
    let data = if connection.data.trim().is_empty() {
        serde_json::Map::new()
    } else {
        match serde_json::from_str::<serde_json::Value>(&connection.data) {
            Ok(serde_json::Value::Object(data)) => data,
            _ => {
                tracing::warn!(conn = %connection.id, "[gemini-web] rotation could not read the connection's data");
                return;
            }
        }
    };
    let cookie = cookie_header(data.get("apiKey").and_then(|v| v.as_str()).unwrap_or_default());
    if cookie.is_empty() || !has_session_timestamp(&cookie) || !is_due(&connection.id) {
        return;
    }
    let client = match crate::pool::shared_http_pool()
        .client(None, "rustls", super::payload::ORIGIN, false)
        .await
    {
        Ok(client) => client,
        Err(error) => {
            tracing::warn!(conn = %connection.id, %error, "[gemini-web] rotation could not build a client");
            return;
        }
    };
    let session = super::session::session_for_credential(&cookie, "", client);
    let result = session.rotate(&cookie).await;
    note(&connection.id, result.next_interval);
    if !result.rotated {
        tracing::warn!(conn = %connection.id, status = result.status, "[gemini-web] the rotation renewed nothing");
        return;
    }
    if result.cookie == cookie {
        return;
    }
    let (writer, id) = (repo.clone(), connection.id.clone());
    let spent = data.get("apiKey").cloned();
    let renewed = serde_json::Value::String(result.cookie);
    // The rotation waited on the network: a credential stored since then wins.
    let stored = tokio::task::spawn_blocking(move || {
        writer.edit_connection_data(&id, |data| {
            let unchanged = data.get("apiKey") == spent.as_ref();
            if unchanged {
                data.insert("apiKey".into(), renewed);
            }
            unchanged
        })
    })
    .await;
    if !matches!(stored, Ok(Ok(()))) {
        tracing::warn!(conn = %connection.id, "[gemini-web] rotation could not store the new credential");
        return;
    }
    // The session is keyed by the credential it was built from, so the old one is dropped here.
    super::session::evict_session(&cookie);
    tracing::info!(conn = %connection.id, status = result.status, "[gemini-web] renewed the session cookie");
}
