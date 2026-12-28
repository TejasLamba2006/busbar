//! Claude Code CLI version selection and injectable npm lookup.

use serde::Deserialize;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

/// Bundled CLI version used until upstream version lookup provides a newer release.
pub const DEFAULT_CLI_VERSION: &str = "2.1.337";
const NPM_LATEST_URL: &str = "https://registry.npmjs.org/@anthropic-ai/claude-code/latest";
static FETCHER: LazyLock<parking_lot::RwLock<Arc<dyn VersionFetcher>>> =
    LazyLock::new(|| parking_lot::RwLock::new(Arc::new(HttpVersionFetcher)));

/// Injectable fetch contract for CLI-version resolution and deterministic tests.
#[async_trait::async_trait]
pub trait VersionFetcher: Send + Sync {
    async fn fetch(&self, url: &str) -> Result<Vec<u8>, String>;
}

/// Install a version fetcher; tests use it to count and script the npm lookup.
pub fn set_fetcher(fetcher: Arc<dyn VersionFetcher>) {
    *FETCHER.write() = fetcher;
}

/// A successful lookup is trusted this long (Go `claudeCLIVersionTTL`).
const VERSION_TTL: Duration = Duration::from_secs(6 * 60 * 60);
/// A failed lookup is retried far sooner, so a blip does not pin a stale version for hours.
const VERSION_RETRY: Duration = Duration::from_secs(10 * 60);

#[derive(Default)]
struct VersionState {
    live: Option<String>,
    next_check: Option<Instant>,
    inflight: bool,
}

static STATE: LazyLock<parking_lot::Mutex<VersionState>> =
    LazyLock::new(Default::default);

fn env_pin() -> Option<String> {
    pin_from(|name| std::env::var(name).ok())
}

/// `CLAUDE_CODE_VERSION` (Go), else Busbar's `CLAUDE_CLI_VERSION`, which takes only `x.y.z`.
fn pin_from(env: impl Fn(&str) -> Option<String>) -> Option<String> {
    env("CLAUDE_CODE_VERSION")
        .filter(|value| !value.is_empty())
        .or_else(|| env("CLAUDE_CLI_VERSION").filter(|value| is_version(value)))
}


/// The CLI version a request presents (Go `ClaudeCLIVersion`): the `CLAUDE_CODE_VERSION` pin, else
/// the newer of the last npm answer and the bundled version. Never waits for npm; a stale cache
/// starts one background lookup.
pub fn current() -> String {
    let pin = env_pin();
    if pin.is_none() {
        ensure_fresh();
    }
    select_version(pin.as_deref(), None, STATE.lock().live.as_deref())
}

/// Starts one background lookup when the cached answer is stale and none is running.
pub fn ensure_fresh() {
    if env_pin().is_some() {
        return;
    }
    {
        let mut state = STATE.lock();
        if state.inflight || state.next_check.is_some_and(|at| Instant::now() < at) {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        state.inflight = true;
        drop(state);
        runtime.spawn(refresh());
    }
}

/// Resolves the npm version now (Go `RefreshClaudeCLIVersion` body): a failure keeps the last known
/// value and schedules the short retry.
pub async fn refresh() {
    let outcome = fetch_live_version().await;
    let mut state = STATE.lock();
    state.inflight = false;
    match outcome {
        Ok(version) => {
            state.live = Some(version);
            state.next_check = Some(Instant::now() + VERSION_TTL);
        }
        Err(_) => state.next_check = Some(Instant::now() + VERSION_RETRY),
    }
}

/// Keeps the cached version current: one lookup now, one every ten minutes (each is TTL-guarded).
pub fn spawn_refresher() {
    tokio::spawn(async {
        let mut tick = tokio::time::interval(Duration::from_secs(10 * 60));
        loop {
            tick.tick().await;
            ensure_fresh();
        }
    });
}

/// Forgets the cached lookup, for tests that script the fetcher.
#[doc(hidden)]
pub fn reset_for_tests() {
    *STATE.lock() = VersionState::default();
}

#[derive(Deserialize)]
struct NpmVersion {
    version: String,
}

/// Fetch latest npm version, accepting only strict dotted triples.
pub async fn fetch_live_version() -> Result<String, String> {
    let fetcher = FETCHER.read().clone();
    let body = tokio::time::timeout(Duration::from_secs(3), fetcher.fetch(NPM_LATEST_URL))
        .await
        .map_err(|_| "Claude CLI version lookup timed out".to_owned())??;
    let result: NpmVersion = serde_json::from_slice(&body).map_err(|error| error.to_string())?;
    if !is_version(&result.version) {
        return Err("npm returned invalid Claude CLI version".into());
    }
    Ok(result.version)
}

struct HttpVersionFetcher;

#[async_trait::async_trait]
impl VersionFetcher for HttpVersionFetcher {
    async fn fetch(&self, url: &str) -> Result<Vec<u8>, String> {
        // The switch the test fixtures set so nothing reaches the public internet.
        if std::env::var_os("NINEROUTER_NO_PUBLIC_MODEL_FEEDS").is_some() {
            return Err("public lookups are disabled".into());
        }
        let client = busbar_executor::shared_http_pool()
            .client(None, "", url, false)
            .await
            .map_err(|error| error.to_string())?;
        let response = client
            .get(url)
            .send()
            .await
            .map_err(|error| error.to_string())?;
        if !response.status().is_success() {
            return Err(format!("npm returned status {}", response.status()));
        }
        response
            .bytes()
            .await
            .map(|bytes| bytes.to_vec())
            .map_err(|error| error.to_string())
    }
}

/// Compare strict dotted numeric triples; malformed values sort before valid values.
pub fn compare_versions(left: &str, right: &str) -> std::cmp::Ordering {
    match (triple(left), triple(right)) {
        (None, None) => std::cmp::Ordering::Equal,
        (None, Some(_)) => std::cmp::Ordering::Less,
        (Some(_), None) => std::cmp::Ordering::Greater,
        (Some(left), Some(right)) => left.cmp(&right),
    }
}

fn triple(input: &str) -> Option<[u64; 3]> {
    let mut parts = input.split('.');
    let parsed = [
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
    ];
    parts.next().is_none().then_some(parsed)
}

/// Select the env pin, adopted required version, newer live version, or bundled fallback.
pub fn select_version(env_pin: Option<&str>, adopted: Option<&str>, live: Option<&str>) -> String {
    if let Some(pin) = env_pin.filter(|value| !value.is_empty()) {
        return pin.to_owned();
    }
    if let Some(adopted) = adopted.filter(|value| !value.is_empty()) {
        return adopted.to_owned();
    }
    live.filter(|version| compare_versions(version, DEFAULT_CLI_VERSION).is_gt())
        .unwrap_or(DEFAULT_CLI_VERSION)
        .to_owned()
}

/// Replace valid CLI UA version when active fingerprint is at least 1.0.0.
pub fn apply_user_agent_version(value: &str, version: &str) -> String {
    if compare_versions(version, "1.0.0").is_lt() || !is_version(version) {
        return value.to_owned();
    }
    let Some(start) = value.find("claude-cli/") else {
        return value.to_owned();
    };
    let version_start = start + "claude-cli/".len();
    let Some(relative_end) = value[version_start..]
        .find(|character: char| !(character.is_ascii_digit() || character == '.'))
    else {
        return value.to_owned();
    };
    let version_end = version_start + relative_end;
    if !is_version(&value[version_start..version_end]) {
        return value.to_owned();
    }
    let mut result = String::with_capacity(value.len() + version.len());
    result.push_str(&value[..version_start]);
    result.push_str(version);
    result.push_str(&value[version_end..]);
    result
}

fn is_version(value: &str) -> bool {
    triple(value).is_some()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b'.')
}

#[cfg(test)]
mod pin_tests {
    #[test]
    fn the_busbar_pin_name_is_read_and_the_go_name_wins() {
        let env = |pairs: &'static [(&str, &str)]| {
            move |name: &str| pairs.iter().find(|(k, _)| *k == name).map(|(_, v)| (*v).to_owned())
        };
        assert_eq!(super::pin_from(env(&[("CLAUDE_CLI_VERSION", "2.1.400")])).as_deref(), Some("2.1.400"));
        assert_eq!(super::pin_from(env(&[("CLAUDE_CLI_VERSION", "latest")])), None);
        let both = env(&[("CLAUDE_CLI_VERSION", "2.1.400"), ("CLAUDE_CODE_VERSION", "2.1.401")]);
        assert_eq!(super::pin_from(both).as_deref(), Some("2.1.401"));
    }
}
