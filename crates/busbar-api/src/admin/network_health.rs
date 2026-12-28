//! Proxy pool health checks: the single-pool test and the background "Test All" run
//! (Go `proxypools.go` `HandleTestProxyPool` and `proxypools_healthcheck.go`).

use std::time::{Duration, Instant};

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use chrono::{DateTime, Utc};
use busbar_db::repo::Obj;
use serde::Serialize;
use serde_json::{Value, json};

use crate::ApiState;

const DEFAULT_PRIMARY_PROBE_URL: &str = "https://www.google.com/generate_204";
const DEFAULT_SECONDARY_PROBE_URL: &str = "https://cloudflare.com/cdn-cgi/trace";

/// Bounds the background "Test All" fan-out (Go `proxyPoolHealthConcurrency`).
const CONCURRENCY: usize = 4;

#[cfg(test)]
thread_local! {
    /// Test-only probe targets, per test thread: the Go handler's `PrimaryProbeURL` / `SecondaryProbeURL`.
    pub(super) static PROBE_URLS: std::cell::RefCell<Option<(String, String)>> =
        const { std::cell::RefCell::new(None) };
}

/// The primary and secondary probe URLs a pool test goes through.
#[derive(Clone)]
struct ProbeUrls {
    primary: String,
    secondary: String,
}

fn probe_urls() -> ProbeUrls {
    #[cfg(test)]
    {
        if let Some((primary, secondary)) = PROBE_URLS.with(|urls| urls.borrow().clone()) {
            return ProbeUrls { primary, secondary };
        }
    }
    ProbeUrls {
        primary: DEFAULT_PRIMARY_PROBE_URL.into(),
        secondary: DEFAULT_SECONDARY_PROBE_URL.into(),
    }
}

/// One pool's outcome in a background run.
#[derive(Clone, Serialize)]
pub(super) struct PoolHealthResult {
    #[serde(rename = "poolId")]
    pub pool_id: String,
    pub name: String,
    pub success: bool,
    pub status: String,
    pub latency: i64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub error: String,
}

/// The at-most-one background health-check run.
#[derive(Default)]
pub(super) struct PoolHealthJob {
    running: bool,
    total: usize,
    done: usize,
    passed: usize,
    failed: usize,
    results: Vec<PoolHealthResult>,
    started_at: Option<DateTime<Utc>>,
    finished_at: Option<DateTime<Utc>>,
}

fn rfc3339(time: DateTime<Utc>) -> String {
    time.format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

impl PoolHealthJob {
    /// The `GET /api/proxy-pools/test-all` payload and the 202 body of the start.
    pub fn snapshot(&self) -> Value {
        let mut body = json!({
            "running": self.running,
            "total": self.total,
            "completed": self.done,
            "passed": self.passed,
            "failed": self.failed,
            "results": self.results,
        });
        if let Some(started) = self.started_at {
            body["startedAt"] = json!(rfc3339(started));
        }
        if let Some(finished) = self.finished_at {
            body["finishedAt"] = json!(rfc3339(finished));
        }
        body
    }

    /// Claims the single run slot; `false` while a run is already in flight.
    pub fn start(&mut self, total: usize) -> bool {
        if self.running {
            return false;
        }
        *self = Self {
            running: true,
            total,
            started_at: Some(Utc::now()),
            ..Self::default()
        };
        true
    }

    pub fn record(&mut self, result: PoolHealthResult) {
        self.done += 1;
        if result.success {
            self.passed += 1;
        } else {
            self.failed += 1;
        }
        self.results.push(result);
    }

    pub fn finish(&mut self) {
        self.running = false;
        self.finished_at = Some(Utc::now());
    }
}

pub(super) static POOL_HEALTH: std::sync::LazyLock<parking_lot::Mutex<PoolHealthJob>> =
    std::sync::LazyLock::new(Default::default);

/// Releases the run slot even when a probe panics, so a stuck run cannot 409 every later one.
struct FinishOnDrop;

impl Drop for FinishOnDrop {
    fn drop(&mut self) {
        POOL_HEALTH.lock().finish();
    }
}

fn error(status: StatusCode, message: impl Into<String>) -> Response {
    crate::media::error_json::json_error(status, message)
}

struct Outcome {
    ok: bool,
    latency: i64,
    error: String,
}

impl Outcome {
    fn failed(error: impl Into<String>) -> Self {
        Self {
            ok: false,
            latency: 0,
            error: error.into(),
        }
    }
}

fn elapsed_ms(started: Instant) -> i64 {
    started.elapsed().as_millis().min(i64::MAX as u128) as i64
}

/// One GET through the proxy; the latency is that single attempt's round trip.
async fn probe_via_proxy(client: &reqwest::Client, url: &str) -> Result<i64, String> {
    let started = Instant::now();
    let response = client.get(url).send().await.map_err(|error| error.to_string())?;
    if response.status().as_u16() >= 400 {
        return Err(format!("probe returned HTTP {}", response.status().as_u16()));
    }
    Ok(elapsed_ms(started))
}

/// Tests a deploy-relay pool (vercel/cloudflare/deno/netlify): a plain GET to the relay URL carrying
/// `x-relay-target` / `x-relay-path`. A relay answers HTTP requests, not CONNECT tunnels.
async fn probe_relay_pool(relay_url: &str) -> Outcome {
    let started = Instant::now();
    let client = match reqwest::Client::builder()
        .no_proxy()
        .pool_max_idle_per_host(0)
        .timeout(Duration::from_secs(10))
        .build()
    {
        Ok(client) => client,
        Err(_) => return Outcome::failed("invalid relay URL format"),
    };
    let response = client
        .get(relay_url)
        .header("x-relay-target", "https://httpbin.org")
        .header("x-relay-path", "/get")
        .send()
        .await;
    match response {
        Err(error) if error.is_builder() => Outcome::failed("invalid relay URL format"),
        Err(error) if error.is_timeout() => Outcome::failed("Relay test timed out"),
        Err(error) => Outcome::failed(error.to_string()),
        Ok(response) if response.status().as_u16() >= 400 => {
            Outcome::failed(format!("relay test failed with status {}", response.status()))
        }
        Ok(_) => Outcome {
            ok: true,
            latency: elapsed_ms(started),
            error: String::new(),
        },
    }
}

/// One health check against the pool, shared by the single-pool endpoint and the background run:
/// the relay-versus-proxy decision and the dual-probe fallback live here once.
async fn probe_pool_outcome(state: &ApiState, id: &str, urls: &ProbeUrls) -> Outcome {
    let pool = match state.repo.get_proxy_pool(id) {
        Ok(Some(pool)) => pool,
        _ => return Outcome::failed("proxy pool not found"),
    };
    let target = pool.next_url().to_owned();
    if target.is_empty() {
        return Outcome::failed("no proxy URLs configured");
    }
    if pool.is_edge_relay() {
        return probe_relay_pool(&target).await;
    }
    let Ok(parsed) = url::Url::parse(target.trim()) else {
        return Outcome::failed("invalid proxy URL format");
    };
    if !busbar_executor::egress::proxy_url_dialable(&target) {
        return Outcome::failed(format!("unsupported proxy protocol in {}", parsed.scheme()));
    }
    let client = reqwest::Proxy::all(target.trim())
        .ok()
        .and_then(|proxy| {
            reqwest::Client::builder()
                .proxy(proxy)
                .pool_max_idle_per_host(0)
                .timeout(Duration::from_secs(5))
                .build()
                .ok()
        });
    let Some(client) = client else {
        return Outcome::failed("invalid proxy URL format");
    };
    // Dual probe: some networks block Google, which would report a working proxy as dead. The
    // reported latency belongs to the attempt that decided the outcome.
    let mut failure = String::new();
    for url in [&urls.primary, &urls.secondary] {
        match probe_via_proxy(&client, url).await {
            Ok(latency) => {
                return Outcome {
                    ok: true,
                    latency,
                    error: String::new(),
                };
            }
            // The fallback's error explains the failure; the primary's is superseded.
            Err(error) => failure = error,
        }
    }
    Outcome::failed(failure)
}

fn status_of(ok: bool) -> &'static str {
    if ok { "passed" } else { "failed" }
}

/// Writes the terminal state of one health check: status, latency and timestamps for both outcomes,
/// and deactivation for a failure. It never writes `isActive=true`: a pool the operator disabled stays
/// disabled (9router-pro v0.5.109-pro.16).
pub(super) fn persist_pool_health(state: &ApiState, id: &str, ok: bool, latency_ms: i64, error: &str) {
    let mut updates = Obj::new();
    updates.insert("testStatus".into(), json!(status_of(ok)));
    updates.insert(
        "lastTestedAt".into(),
        json!(Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()),
    );
    let (latency, error) = if ok {
        (latency_ms, error)
    } else {
        // A dead pool drops out of rotation.
        updates.insert("isActive".into(), json!(false));
        (
            0,
            if error.is_empty() {
                "connection timed out or failed"
            } else {
                error
            },
        )
    };
    updates.insert("lastError".into(), json!(error));
    updates.insert("latency".into(), json!(latency));
    let _ = state.repo.update_proxy_pool_fields(id, &updates);
}

/// `POST /api/proxy-pools/{id}/test`.
pub(super) async fn test_pool(State(state): State<ApiState>, Path(id): Path<String>) -> Response {
    if id.is_empty() {
        return error(StatusCode::BAD_REQUEST, "missing proxy pool id");
    }
    if !matches!(state.repo.get_proxy_pool(&id), Ok(Some(_))) {
        return error(StatusCode::NOT_FOUND, "proxy pool not found");
    }
    let outcome = probe_pool_outcome(&state, &id, &probe_urls()).await;
    persist_pool_health(&state, &id, outcome.ok, outcome.latency, &outcome.error);
    let mut body = json!({"success": outcome.ok, "status": status_of(outcome.ok), "latency": outcome.latency});
    if !outcome.ok {
        body["error"] = json!(outcome.error);
    }
    (StatusCode::OK, Json(body)).into_response()
}

/// `GET /api/proxy-pools/test-all`: the progress of the background run, or an idle snapshot.
pub(super) async fn test_all_status() -> Response {
    (StatusCode::OK, Json(POOL_HEALTH.lock().snapshot())).into_response()
}

/// `POST /api/proxy-pools/test-all`: tests every pool in the background with bounded concurrency.
pub(super) async fn test_all(State(state): State<ApiState>) -> Response {
    let pools = match state.repo.list_proxy_pool_rows() {
        Ok(pools) => pools,
        Err(err) => return error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    };
    let targets: Vec<(String, String)> = pools
        .iter()
        .filter_map(|pool| {
            let id = pool.get("id").and_then(Value::as_str).filter(|id| !id.is_empty())?;
            let name = pool.get("name").and_then(Value::as_str).unwrap_or_default();
            Some((id.to_owned(), name.to_owned()))
        })
        .collect();
    let snapshot = {
        let mut job = POOL_HEALTH.lock();
        if !job.start(targets.len()) {
            // The second click sees the progress, not a dead "already running".
            return (StatusCode::CONFLICT, Json(job.snapshot())).into_response();
        }
        job.snapshot()
    };
    let urls = probe_urls();
    tokio::spawn(async move {
        use futures::{StreamExt, stream};
        let _release = FinishOnDrop;
        stream::iter(targets)
            .for_each_concurrent(CONCURRENCY, |(id, name)| {
                let (state, urls) = (&state, &urls);
                async move {
                    let outcome = probe_pool_outcome(state, &id, urls).await;
                    persist_pool_health(state, &id, outcome.ok, outcome.latency, &outcome.error);
                    POOL_HEALTH.lock().record(PoolHealthResult {
                        pool_id: id,
                        name,
                        success: outcome.ok,
                        status: status_of(outcome.ok).into(),
                        latency: outcome.latency,
                        error: outcome.error,
                    });
                }
            })
            .await;
    });
    (StatusCode::ACCEPTED, Json(snapshot)).into_response()
}
