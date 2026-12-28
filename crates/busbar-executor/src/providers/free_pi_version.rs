//! free-pi `x-client-version` resolution against the published `/client-version`
//! feed (Go `internal/providers/freepi_version.go`).

use std::cmp::Ordering;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde::Deserialize;

pub(crate) use busbar_providers::free_pi::{CLIENT_VERSION, CODE_UPGRADE_REQUIRED, ORIGIN};
const CLIENT_VERSION_TTL: Duration = Duration::from_secs(30 * 60);
const CLIENT_VERSION_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
pub(crate) struct VersionInfo {
    #[serde(default)]
    pub min: String,
    #[serde(default)]
    pub latest: String,
    #[serde(default)]
    pub cost_experiment: CostExperiment,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
pub(crate) struct CostExperiment {
    #[serde(default)]
    pub arm: String,
}

/// The account a fetch is made for: its bearer token and its stable account key.
#[derive(Clone, Copy)]
pub(crate) struct Account<'a> {
    pub token: &'a str,
    pub key: &'a str,
}

#[derive(Default)]
struct State {
    endpoint: Option<String>,
    snapshot: VersionInfo,
    /// The account the snapshot was fetched for: its cost arm is never handed to another.
    arm_account: String,
    fetched: Option<Instant>,
    in_flight: bool,
}

static STATE: Mutex<State> = Mutex::new(State {
    endpoint: None,
    snapshot: VersionInfo {
        min: String::new(),
        latest: String::new(),
        cost_experiment: CostExperiment { arm: String::new() },
    },
    arm_account: String::new(),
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

/// The snapshot and the endpoint are process-wide, as in Go: tests that touch them take this.
#[cfg(test)]
pub(crate) static TEST_SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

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
    state.arm_account.clear();
    state.fetched = None;
    state.in_flight = false;
}

/// The `x-freepi-cost-exp` value of `account`, when the feed assigned it one.
pub(crate) fn cost_arm(account_key: &str) -> Option<String> {
    let state = STATE.lock();
    (state.arm_account == account_key && !state.snapshot.cost_experiment.arm.is_empty())
        .then(|| state.snapshot.cost_experiment.arm.clone())
}

/// One GET of the published feed, signed for `account` as free-pi-cli does.
pub(crate) async fn fetch(
    client: &impl crate::relay::Dial,
    account: Option<Account<'_>>,
) -> Result<VersionInfo, String> {
    let mut request = client
        .get(endpoint())
        .header(http::header::ACCEPT, "application/json")
        .header(http::header::USER_AGENT, busbar_providers::free_pi::USER_AGENT);
    if let Some(account) = account {
        request = request
            .header(http::header::AUTHORIZATION, format!("Bearer {}", account.token))
            .header("x-freepi-cost-exp", "1");
    }
    let response = request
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
pub(crate) async fn resolve(
    client: &impl crate::relay::Dial,
    stored: &str,
    account: Option<Account<'_>>,
) -> String {
    let snapshot = snapshot_or_refresh(client, account).await;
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
pub(crate) async fn refresh(
    client: &impl crate::relay::Dial,
    account: Option<Account<'_>>,
) -> Result<(), String> {
    let snapshot = fetch(client, account).await?;
    store(&mut STATE.lock(), snapshot, account);
    Ok(())
}

fn store(state: &mut State, snapshot: VersionInfo, account: Option<Account<'_>>) {
    state.snapshot = snapshot;
    state.arm_account = account.map(|account| account.key.to_owned()).unwrap_or_default();
    state.fetched = Some(Instant::now());
}

async fn snapshot_or_refresh(
    client: &impl crate::relay::Dial,
    account: Option<Account<'_>>,
) -> VersionInfo {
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
    let fetched = fetch(client, account).await;
    let mut state = STATE.lock();
    state.in_flight = false;
    match fetched {
        Ok(info) => {
            store(&mut state, info.clone(), account);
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
        let _serial = TEST_SERIAL.lock().await;
        feed(r#"{"min":"0.6.16","latest":"0.7.2"}"#).await;
        assert_eq!(resolve(&reqwest::Client::new(), "0.6.10", None).await, "0.7.2");
        reset_for_testing();
        set_endpoint_for_testing(None);
    }

    // go: internal/providers/freepi_version_test.go::TestResolveFreePiClientVersion_PrefersTheNewestCandidate
    #[tokio::test]
    async fn published_latest_and_min_decide_the_header() {
        let _serial = TEST_SERIAL.lock().await;
        for (name, body, stored, want) in [
            ("published latest caps a newer stored version", r#"{"min":"0.6.2","latest":"0.6.28"}"#, "0.9", "0.6.28"),
            ("published latest is newer than stored", r#"{"min":"0.6.2","latest":"0.8"}"#, "0.7", "0.8"),
            ("stored missing uses the published latest over a stale compiled-in fallback", r#"{"min":"0.6.2","latest":"0.6.28"}"#, "", "0.6.28"),
            ("min outranks a lower latest", r#"{"min":"1.0","latest":"0.9"}"#, "0.7", "1.0"),
            ("unpublished stored version is clamped to the live latest", r#"{"min":"0.6.28","latest":"0.6.28"}"#, "0.7", "0.6.28"),
        ] {
            feed(body).await;
            assert_eq!(resolve(&reqwest::Client::new(), stored, None).await, want, "{name}");
        }
        reset_for_testing();
        set_endpoint_for_testing(None);
    }

    // go: internal/providers/freepi_version_test.go::TestResolveFreePiClientVersion_SurvivesAFailedRefresh
    #[tokio::test]
    async fn failed_refresh_keeps_the_stored_or_compiled_version() {
        let _serial = TEST_SERIAL.lock().await;
        for (name, stored, want) in [
            ("compiled-in fallback beats a stale pin", "0.6.10", CLIENT_VERSION),
            ("a newer pin is kept when no feed can contradict it", "0.9", "0.9"),
        ] {
            reset_for_testing();
            // Port 1 is closed, so the fetch fails fast without leaving the machine.
            set_endpoint_for_testing(Some("http://127.0.0.1:1/client-version".into()));
            assert_eq!(resolve(&reqwest::Client::new(), stored, None).await, want, "{name}");
        }
        reset_for_testing();
        set_endpoint_for_testing(None);
    }

    // go: internal/providers/freepi_version_test.go::TestResolveFreePiClientVersion_CachesWithinTheTTL
    #[tokio::test]
    async fn snapshot_is_cached_within_the_ttl() {
        let _serial = TEST_SERIAL.lock().await;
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
            resolve(&client, "0.7", None).await;
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1, "endpoint calls within the TTL");
        reset_for_testing();
        set_endpoint_for_testing(None);
    }

    // go: internal/providers/freepi_version_test.go::TestRefreshFreePiClientVersion_BypassesTheTTL
    #[tokio::test]
    async fn refresh_ignores_the_ttl() {
        let _serial = TEST_SERIAL.lock().await;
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
        refresh(&client, None).await.expect("refresh");
        refresh(&client, None).await.expect("second refresh");
        assert_eq!(calls.load(Ordering::SeqCst), 2, "refresh ignores the TTL");
        assert_eq!(snapshot_for_testing().latest, "0.8");
        reset_for_testing();
        set_endpoint_for_testing(None);
    }
}
