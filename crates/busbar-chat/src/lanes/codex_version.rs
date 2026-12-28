//! Live `@openai/codex` version for the `codex_cli_rs/x.y.z` identity (Go `providers/codex_cli_version.go`).
//!
//! Resolved from npm like [`super::claude_version`], never applied below the bundled constant, and
//! a failed lookup keeps the last known value.

use std::{
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

use busbar_providers::registry::CODEX_CLI_VERSION;

const NPM_URL: &str = "https://registry.npmjs.org/@openai/codex/latest";
const VERSION_TTL: Duration = Duration::from_secs(6 * 60 * 60);
const RETRY_AFTER: Duration = Duration::from_secs(10 * 60);
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(3);
const REFRESH_INTERVAL: Duration = Duration::from_secs(10 * 60);

#[derive(Default)]
struct State {
    live: String,
    next_check: Option<Instant>,
    /// Where the lookup goes instead of npm (loopback fixtures only).
    #[cfg(test)]
    url: Option<String>,
}

static STATE: LazyLock<Mutex<State>> = LazyLock::new(Mutex::default);

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The three numbers of a plain `x.y.z` version, or `None` for anything else.
fn triple(version: &str) -> Option<[u64; 3]> {
    let mut parts = version.split('.');
    let mut out = [0; 3];
    for slot in &mut out {
        let part = parts.next().filter(|part| {
            !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit())
        })?;
        *slot = part.parse().ok()?;
    }
    parts.next().is_none().then_some(out)
}

/// Go `semverNewer`: `a > b` for plain triples; invalid input is never newer.
pub fn semver_newer(a: &str, b: &str) -> bool {
    matches!((triple(a), triple(b)), (Some(a), Some(b)) if a > b)
}

/// Go `LiveCodexCLIVersion`: the newer of the npm-resolved version and the bundled one.
pub fn current() -> String {
    let state = state();
    if semver_newer(&state.live, CODEX_CLI_VERSION) {
        state.live.clone()
    } else {
        CODEX_CLI_VERSION.to_owned()
    }
}

/// Go `CodexIdentityHeaders`: the live `User-Agent` and `version` header values.
pub fn identity_headers() -> (String, String) {
    let version = current();
    (format!("codex_cli_rs/{version}"), version)
}

/// Go `RefreshCodexCLIVersion`: looks the version up when the cached answer is stale, returning at
/// once while it is fresh.
pub async fn refresh() -> Result<(), String> {
    {
        let state = state();
        if state.next_check.is_some_and(|next| Instant::now() < next) {
            return Ok(());
        }
    }
    match fetch().await {
        Ok(version) => {
            let mut state = state();
            state.live = version;
            state.next_check = Some(Instant::now() + VERSION_TTL);
            Ok(())
        }
        Err(error) => {
            state().next_check = Some(Instant::now() + RETRY_AFTER);
            Err(format!("codex npm version: {error}"))
        }
    }
}

fn endpoint() -> String {
    #[cfg(test)]
    if let Some(url) = state().url.clone() {
        return url;
    }
    NPM_URL.to_owned()
}

async fn fetch() -> Result<String, String> {
    let url = endpoint();
    let public = url == NPM_URL;
    // The switch the test fixtures set so nothing reaches the public internet.
    if public && std::env::var_os("NINEROUTER_NO_PUBLIC_MODEL_FEEDS").is_some() {
        return Err("public lookups are disabled".into());
    }
    let client = busbar_executor::shared_http_pool()
        .client(None, "", &url, !public)
        .await
        .map_err(|error| error.to_string())?;
    let response = client
        .get(&url)
        .header("Accept", "application/json")
        .timeout(LOOKUP_TIMEOUT)
        .send()
        .await
        .map_err(|error| error.to_string())?;
    if !response.status().is_success() {
        return Err(format!("npm status {}", response.status().as_u16()));
    }
    #[derive(serde::Deserialize)]
    struct Latest {
        version: String,
    }
    let latest: Latest = response.json().await.map_err(|error| error.to_string())?;
    if triple(&latest.version).is_none() {
        return Err(format!("invalid version {:?}", latest.version));
    }
    Ok(latest.version)
}

/// Go `startCLIVersionRefresh` (codex half): one lookup now, one every ten minutes (each is
/// TTL-guarded, so most ticks return at once).
pub fn spawn_refresher() {
    tokio::spawn(async {
        let mut tick = tokio::time::interval(REFRESH_INTERVAL);
        loop {
            tick.tick().await;
            if let Err(error) = refresh().await {
                tracing::info!(%error, "[clients] codex version lookup failed");
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, http::StatusCode, routing::get};

    /// The lookup state is process-wide, as in Go.
    static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    // go: internal/providers/codex_cli_version_test.go::TestRefreshCodexCLIVersion
    #[tokio::test]
    async fn refresh_adopts_only_a_newer_plain_release() {
        let _serial = SERIAL.lock().await;
        for (name, status, body, want, want_error) in [
            ("newer adopted", 200, r#"{"version":"99.1.2"}"#, "99.1.2", false),
            ("older ignored", 200, r#"{"version":"0.0.1"}"#, CODEX_CLI_VERSION, false),
            ("prerelease rejected", 200, r#"{"version":"99.1.2-beta.1"}"#, CODEX_CLI_VERSION, true),
            ("http error", 500, "", CODEX_CLI_VERSION, true),
        ] {
            let app = Router::new().route(
                "/",
                get(move || async move { (StatusCode::from_u16(status).unwrap(), body) }),
            );
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/", listener.local_addr().unwrap());
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            *state() = State { url: Some(url), ..State::default() };
            let result = refresh().await;
            assert_eq!(result.is_err(), want_error, "{name}: {result:?}");
            assert_eq!(current(), want, "{name}");
            server.abort();
        }
        *state() = State::default();
    }

    #[test]
    fn newer_only_for_plain_triples() {
        assert!(semver_newer("0.181.0", "0.180.0"));
        assert!(semver_newer("1.0.0", "0.999.999"));
        assert!(!semver_newer("0.180.0", "0.180.0"));
        assert!(!semver_newer("0.180.0-beta", "0.1.0"));
        assert!(!semver_newer("", "0.1.0"));
    }
}
