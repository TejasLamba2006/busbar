//! free-pi `x-client-version` resolution against the published `/client-version`
//! feed (Go `internal/providers/freepi_version.go`).

use std::cmp::Ordering;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde::Deserialize;

pub(crate) use nr_providers::free_pi::{CLIENT_VERSION, CODE_UPGRADE_REQUIRED, ORIGIN};
const CLIENT_VERSION_TTL: Duration = Duration::from_secs(15 * 60);
const CLIENT_VERSION_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
pub(crate) struct VersionInfo {
    #[serde(default)]
    pub min: String,
    #[serde(default)]
    pub latest: String,
}

#[derive(Default)]
struct State {
    endpoint: Option<String>,
    snapshot: VersionInfo,
    fetched: Option<Instant>,
    in_flight: bool,
}

static STATE: Mutex<State> = Mutex::new(State {
    endpoint: None,
    snapshot: VersionInfo {
        min: String::new(),
        latest: String::new(),
    },
    fetched: None,
    in_flight: false,
});

fn endpoint() -> String {
    STATE
        .lock()
        .endpoint
        .clone()
        .unwrap_or_else(|| format!("{ORIGIN}/client-version"))
}

#[cfg(test)]
pub(crate) fn set_endpoint_for_testing(url: Option<String>) {
    STATE.lock().endpoint = url;
}

#[cfg(test)]
pub(crate) fn snapshot_for_testing() -> VersionInfo {
    STATE.lock().snapshot.clone()
}

#[cfg(test)]
pub(crate) fn reset_for_testing() {
    let mut state = STATE.lock();
    state.snapshot = VersionInfo::default();
    state.fetched = None;
    state.in_flight = false;
}

/// One GET of the published feed.
pub(crate) async fn fetch(client: &impl crate::relay::Dial) -> Result<VersionInfo, String> {
    let response = client
        .get(endpoint())
        .header(http::header::ACCEPT, "application/json")
        .timeout(CLIENT_VERSION_TIMEOUT)
        .send()
        .await
        .map_err(|error| format!("free-pi client-version: {error}"))?;
    if response.status() != http::StatusCode::OK {
        return Err(format!(
            "free-pi client-version: HTTP {}",
            response.status().as_u16()
        ));
    }
    let body = response
        .bytes()
        .await
        .map_err(|error| format!("free-pi client-version: {error}"))?;
    if body.len() > 1 << 20 {
        return Err("free-pi client-version: parse: body too large".into());
    }
    serde_json::from_slice(&body).map_err(|error| format!("free-pi client-version: parse: {error}"))
}

/// Choose the header: the highest of stored pin, published `latest` and the compiled-in
/// floor, lifted to `min` and capped at `latest` when the feed is coherent.
pub(crate) async fn resolve(client: &impl crate::relay::Dial, stored: &str) -> String {
    let snapshot = snapshot_or_refresh(client).await;
    let mut chosen = CLIENT_VERSION;
    for candidate in [stored, snapshot.latest.as_str(), CLIENT_VERSION] {
        if compare(candidate, chosen) == Ordering::Greater {
            chosen = candidate;
        }
    }
    if !snapshot.min.is_empty() && compare(chosen, &snapshot.min) == Ordering::Less {
        chosen = &snapshot.min;
    }
    if !snapshot.latest.is_empty()
        && compare(chosen, &snapshot.latest) == Ordering::Greater
        && (snapshot.min.is_empty() || compare(&snapshot.latest, &snapshot.min) != Ordering::Less)
    {
        chosen = &snapshot.latest;
    }
    chosen.to_owned()
}

/// Bypass the TTL: fetch now and replace the snapshot.
pub(crate) async fn refresh(client: &impl crate::relay::Dial) -> Result<(), String> {
    let snapshot = fetch(client).await?;
    let mut state = STATE.lock();
    state.snapshot = snapshot;
    state.fetched = Some(Instant::now());
    Ok(())
}

async fn snapshot_or_refresh(client: &impl crate::relay::Dial) -> VersionInfo {
    {
        let mut state = STATE.lock();
        let fresh = state
            .fetched
            .is_some_and(|fetched| fetched.elapsed() < CLIENT_VERSION_TTL);
        if fresh || state.in_flight {
            return state.snapshot.clone();
        }
        state.in_flight = true;
    }
    let fetched = fetch(client).await;
    let mut state = STATE.lock();
    state.in_flight = false;
    match fetched {
        Ok(info) => {
            state.snapshot = info.clone();
            state.fetched = Some(Instant::now());
            info
        }
        Err(_) => state.snapshot.clone(),
    }
}

fn segments(version: &str) -> Vec<u64> {
    let version = version.trim();
    let version = version.strip_prefix('v').unwrap_or(version);
    let version = version
        .find(['-', '+'])
        .map_or(version, |cut| &version[..cut]);
    if version.is_empty() {
        return Vec::new();
    }
    version
        .split('.')
        .map(|part| part.trim().parse().unwrap_or(0))
        .collect()
}

pub(crate) fn compare(a: &str, b: &str) -> Ordering {
    let (a, b) = (segments(a), segments(b));
    for index in 0..a.len().max(b.len()) {
        let (x, y) = (
            a.get(index).copied().unwrap_or(0),
            b.get(index).copied().unwrap_or(0),
        );
        if x != y {
            return x.cmp(&y);
        }
    }
    Ordering::Equal
}

// go: internal/providers/freepi_version_test.go::TestCompareFreePiVersions
#[cfg(test)]
mod version_order_port {
    use super::{compare, Ordering};

    #[test]
    fn numeric_release_components_define_order() {
        for (left, right, expected) in [
            ("0.6.28", "0.6.27", Ordering::Greater),
            ("0.7", "0.6.28", Ordering::Greater),
            ("0.6.10", "0.6.9", Ordering::Greater),
            ("0.6.28", "0.6.28.0", Ordering::Equal),
            ("v0.6.28", "0.6.28", Ordering::Equal),
            ("0.6.28-beta.1", "0.6.28", Ordering::Equal),
        ] {
            assert_eq!(compare(left, right), expected, "{left} vs {right}");
        }
    }
}

#[cfg(test)]
mod resolver_port {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::providers::test_support::{MockResp, spawn_mock};

    /// The snapshot and the endpoint are process-wide, as in Go.
    static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    /// Points the feed at a loopback server answering `body` and clears the cache.
    async fn feed(body: &'static str) -> String {
        reset_for_testing();
        let url = spawn_mock(move |_| MockResp::json(200, body)).await;
        set_endpoint_for_testing(Some(url.clone()));
        url
    }

    // go: internal/providers/freepi_version_test.go::TestResolveFreePiClientVersion_LiftsAStalePinOverTheFloor
    #[tokio::test]
    async fn stale_pin_is_lifted_over_the_floor() {
        let _serial = SERIAL.lock().await;
        feed(r#"{"min":"0.6.16","latest":"0.7.2"}"#).await;
        assert_eq!(resolve(&reqwest::Client::new(), "0.6.10").await, "0.7.2");
        reset_for_testing();
        set_endpoint_for_testing(None);
    }

    // go: internal/providers/freepi_version_test.go::TestResolveFreePiClientVersion_PrefersTheNewestCandidate
    #[tokio::test]
    async fn published_latest_and_min_decide_the_header() {
        let _serial = SERIAL.lock().await;
        for (name, body, stored, want) in [
            ("published latest caps a newer stored version", r#"{"min":"0.6.2","latest":"0.6.28"}"#, "0.9", "0.6.28"),
            ("published latest is newer than stored", r#"{"min":"0.6.2","latest":"0.8"}"#, "0.7", "0.8"),
            ("stored missing uses the published latest over a stale compiled-in fallback", r#"{"min":"0.6.2","latest":"0.6.28"}"#, "", "0.6.28"),
            ("min outranks a lower latest", r#"{"min":"1.0","latest":"0.9"}"#, "0.7", "1.0"),
            ("unpublished stored version is clamped to the live latest", r#"{"min":"0.6.28","latest":"0.6.28"}"#, "0.7", "0.6.28"),
        ] {
            feed(body).await;
            assert_eq!(resolve(&reqwest::Client::new(), stored).await, want, "{name}");
        }
        reset_for_testing();
        set_endpoint_for_testing(None);
    }

    // go: internal/providers/freepi_version_test.go::TestResolveFreePiClientVersion_SurvivesAFailedRefresh
    #[tokio::test]
    async fn failed_refresh_keeps_the_stored_or_compiled_version() {
        let _serial = SERIAL.lock().await;
        for (name, stored, want) in [
            ("compiled-in fallback beats a stale pin", "0.6.10", CLIENT_VERSION),
            ("a newer pin is kept when no feed can contradict it", "0.9", "0.9"),
        ] {
            reset_for_testing();
            // Port 1 is closed, so the fetch fails fast without leaving the machine.
            set_endpoint_for_testing(Some("http://127.0.0.1:1/client-version".into()));
            assert_eq!(resolve(&reqwest::Client::new(), stored).await, want, "{name}");
        }
        reset_for_testing();
        set_endpoint_for_testing(None);
    }

    // go: internal/providers/freepi_version_test.go::TestResolveFreePiClientVersion_CachesWithinTheTTL
    #[tokio::test]
    async fn snapshot_is_cached_within_the_ttl() {
        let _serial = SERIAL.lock().await;
        reset_for_testing();
        let calls = std::sync::Arc::new(AtomicUsize::new(0));
        let counted = calls.clone();
        let url = spawn_mock(move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
            MockResp::json(200, r#"{"min":"0.6.2","latest":"0.7"}"#)
        })
        .await;
        set_endpoint_for_testing(Some(url));
        let client = reqwest::Client::new();
        for _ in 0..3 {
            resolve(&client, "0.7").await;
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1, "endpoint calls within the TTL");
        reset_for_testing();
        set_endpoint_for_testing(None);
    }

    // go: internal/providers/freepi_version_test.go::TestRefreshFreePiClientVersion_BypassesTheTTL
    #[tokio::test]
    async fn refresh_ignores_the_ttl() {
        let _serial = SERIAL.lock().await;
        reset_for_testing();
        let calls = std::sync::Arc::new(AtomicUsize::new(0));
        let counted = calls.clone();
        let url = spawn_mock(move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
            MockResp::json(200, r#"{"min":"0.6.16","latest":"0.8"}"#)
        })
        .await;
        set_endpoint_for_testing(Some(url));
        let client = reqwest::Client::new();
        refresh(&client).await.expect("refresh");
        refresh(&client).await.expect("second refresh");
        assert_eq!(calls.load(Ordering::SeqCst), 2, "refresh ignores the TTL");
        assert_eq!(snapshot_for_testing().latest, "0.8");
        reset_for_testing();
        set_endpoint_for_testing(None);
    }
}
