//! Go proxy pool health-check tests (`proxypools_fallback_test.go`, `proxypools_relay_test.go`,
//! `proxypools_healthcheck_test.go`, `proxypools_testall_test.go`).

use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
};

use axum::{
    Router,
    extract::State,
    http::{HeaderMap, StatusCode, Uri},
    response::IntoResponse,
};
use busbar_db::repo::ProxyPoolData;
use serde_json::{Value, json};
use tokio::sync::Mutex;

use super::{
    network_health::{POOL_HEALTH, PROBE_URLS, PoolHealthJob, PoolHealthResult, persist_pool_health},
    test_support::{call, test_state},
};
use crate::ApiState;

/// The background run's state is process-wide, so the tests that touch it take turns.
static JOB_LOCK: Mutex<()> = Mutex::const_new(());

fn reset_job() {
    *POOL_HEALTH.lock() = PoolHealthJob::default();
}

/// Points the pool probe at a local server for the current test thread and clears it on drop.
struct ProbeUrlGuard;

impl ProbeUrlGuard {
    fn set(primary: String, secondary: String) -> Self {
        PROBE_URLS.with(|urls| *urls.borrow_mut() = Some((primary, secondary)));
        Self
    }
}

impl Drop for ProbeUrlGuard {
    fn drop(&mut self) {
        PROBE_URLS.with(|urls| *urls.borrow_mut() = None);
    }
}

async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    base
}

/// An http URL on a port nothing listens on: a probe through it is refused at dial time.
fn closed_proxy_url() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    format!("http://{}", listener.local_addr().unwrap())
}

async fn create_pool(state: &ApiState, name: &str, url: &str, kind: Option<&str>) -> String {
    let mut body = json!({"name": name, "proxyUrl": url});
    if let Some(kind) = kind {
        body["type"] = json!(kind);
    }
    let (status, pool) = call(state, "POST", "/api/proxy-pools", Some(&body.to_string())).await;
    assert_eq!(status, StatusCode::OK, "create pool {name}: {pool}");
    let id = pool["id"].as_str().unwrap_or_default().to_owned();
    assert!(!id.is_empty(), "created pool {name} has no id: {pool}");
    id
}

fn pool_row(state: &ApiState, id: &str) -> Value {
    state
        .repo
        .list_proxy_pool_rows()
        .unwrap()
        .into_iter()
        .find(|row| row["id"] == id)
        .map(Value::Object)
        .unwrap_or_else(|| panic!("pool {id} missing from the list"))
}

#[derive(Default)]
struct Probe {
    primary_hits: AtomicU32,
    secondary_hits: AtomicU32,
    primary_fails: AtomicBool,
    secondary_fails: AtomicBool,
    primary_delay_ms: AtomicU64,
}

async fn probe_handler(State(probe): State<Arc<Probe>>, uri: Uri) -> axum::response::Response {
    match uri.path() {
        "/primary" => {
            let delay = probe.primary_delay_ms.load(Ordering::SeqCst);
            if delay > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
            }
            probe.primary_hits.fetch_add(1, Ordering::SeqCst);
            if probe.primary_fails.load(Ordering::SeqCst) {
                return (StatusCode::INTERNAL_SERVER_ERROR, "simulated google failure").into_response();
            }
            StatusCode::NO_CONTENT.into_response()
        }
        "/secondary" => {
            probe.secondary_hits.fetch_add(1, Ordering::SeqCst);
            if probe.secondary_fails.load(Ordering::SeqCst) {
                return (StatusCode::BAD_GATEWAY, "simulated cloudflare failure").into_response();
            }
            (StatusCode::OK, "fl=1\nh=cloudflare.com\n").into_response()
        }
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

// go: internal/handlers/dashboard/proxypools_fallback_test.go::TestHandleTestProxyPool_FallbackProbe
#[tokio::test]
async fn pool_test_falls_back_to_the_secondary_probe() {
    let _turn = JOB_LOCK.lock().await;
    let (_file, state) = test_state();
    let probe = Arc::new(Probe::default());
    let base = serve(Router::new().fallback(probe_handler).with_state(probe.clone())).await;
    let _urls = ProbeUrlGuard::set(format!("{base}/primary"), format!("{base}/secondary"));
    let reset = |primary_fails, secondary_fails, delay| {
        probe.primary_hits.store(0, Ordering::SeqCst);
        probe.secondary_hits.store(0, Ordering::SeqCst);
        probe.primary_fails.store(primary_fails, Ordering::SeqCst);
        probe.secondary_fails.store(secondary_fails, Ordering::SeqCst);
        probe.primary_delay_ms.store(delay, Ordering::SeqCst);
    };
    let hits = |counter: &AtomicU32| counter.load(Ordering::SeqCst);

    // 1. Primary succeeds: the secondary is not called.
    reset(false, false, 0);
    let id = create_pool(&state, "Primary OK Pool", &base, None).await;
    let (status, res) = call(&state, "POST", &format!("/api/proxy-pools/{id}/test"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(res["success"] == true && res["status"] == "passed", "expected passed, got {res}");
    assert_eq!(hits(&probe.primary_hits), 1, "primary hits");
    assert_eq!(hits(&probe.secondary_hits), 0, "secondary hits");

    // 2. Primary fails, the fallback probe succeeds.
    reset(true, false, 100);
    let id = create_pool(&state, "Fallback Pool", &base, None).await;
    let (status, res) = call(&state, "POST", &format!("/api/proxy-pools/{id}/test"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(res["success"] == true && res["status"] == "passed", "expected passed on the secondary probe, got {res}");
    assert_eq!(hits(&probe.primary_hits), 1, "primary hits");
    assert_eq!(hits(&probe.secondary_hits), 1, "secondary hits");
    let latency = res["latency"].as_f64().unwrap_or_else(|| panic!("expected numeric latency in {res}"));
    // The primary burned its delay before failing. The badge has to describe the probe that decided the
    // outcome, so it must not inherit that wait.
    assert!(latency < 100.0, "latency {latency}ms must measure the fallback probe alone, primary was delayed 100ms");
    let row = pool_row(&state, &id);
    assert_eq!(row["testStatus"], "passed");
    assert_eq!(row["latency"].as_f64(), Some(latency), "stored latency must match the response latency");

    // 3. Both probes fail.
    reset(true, true, 0);
    let id = create_pool(&state, "Dead Pool", &base, None).await;
    let (status, res) = call(&state, "POST", &format!("/api/proxy-pools/{id}/test"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(res["success"] == false && res["status"] == "failed", "expected failed when both probes fail, got {res}");
    assert!(hits(&probe.primary_hits) == 1 && hits(&probe.secondary_hits) == 1, "both probes must be attempted");
    assert_eq!(res["latency"].as_f64(), Some(0.0), "latency when both probes fail: {res}");
    let row = pool_row(&state, &id);
    assert_eq!(row["testStatus"], "failed");
    assert_eq!(row["latency"].as_f64(), Some(0.0), "stored latency for a failed pool: {row}");
    assert_eq!(row["isActive"], true, "one failed test must not switch the pool off");

    // 4. Invalid proxy URL, seeded directly because POST rejects malformed URLs: /test must still handle
    // legacy or hand-edited rows safely.
    let seeded = state
        .repo
        .insert_proxy_pool_data(&ProxyPoolData {
            name: "Invalid URL Pool".into(),
            proxy_url: "://invalid-url".into(),
            no_proxy: String::new(),
            r#type: "http".into(),
            strict_proxy: false,
            last_tested_at: None,
            last_error: None,
            is_active: None,
        })
        .unwrap();
    let id = seeded["id"].as_str().unwrap();
    let (_, res) = call(&state, "POST", &format!("/api/proxy-pools/{id}/test"), None).await;
    assert!(res["success"] == false && res["status"] == "failed", "expected failed for invalid URL, got {res}");
}

// go: internal/handlers/dashboard/proxypools_relay_test.go::TestTestRelayPool
#[tokio::test]
async fn relay_pool_is_tested_with_relay_headers_not_dialed_as_a_proxy() {
    let (_file, state) = test_state();
    let seen: Arc<parking_lot::Mutex<(String, String)>> = Arc::default();
    let recorder = seen.clone();
    let relay = serve(Router::new().fallback(move |headers: HeaderMap| {
        let recorder = recorder.clone();
        async move {
            let header = |name: &str| headers.get(name).and_then(|value| value.to_str().ok()).unwrap_or_default().to_owned();
            *recorder.lock() = (header("x-relay-target"), header("x-relay-path"));
            axum::Json(json!({"ok": true}))
        }
    }))
    .await;
    let id = create_pool(&state, "Vercel Relay", &relay, Some("vercel")).await;
    let (status, result) = call(&state, "POST", &format!("/api/proxy-pools/{id}/test"), None).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["success"], true, "{result}");
    assert_eq!(*seen.lock(), ("https://httpbin.org".to_owned(), "/get".to_owned()));

    // A failing relay must report success=false with an error message.
    let bad = serve(Router::new().fallback(|| async { StatusCode::BAD_GATEWAY })).await;
    let id = create_pool(&state, "Broken Relay", &bad, Some("cloudflare")).await;
    let (_, result) = call(&state, "POST", &format!("/api/proxy-pools/{id}/test"), None).await;
    assert_eq!(result["success"], false, "{result}");
    assert!(result["error"].is_string(), "expected error message, got {result}");
}

// go: internal/handlers/dashboard/proxypools_healthcheck_test.go::TestProxyPoolHealthJobSingleRunAndSnapshot
#[tokio::test]
async fn health_job_admits_one_run_and_reports_its_snapshot() {
    let _turn = JOB_LOCK.lock().await;
    reset_job();
    assert!(POOL_HEALTH.lock().start(3), "first start must claim the slot");
    assert!(!POOL_HEALTH.lock().start(3), "second start must be refused while the first runs");

    let result = |id: &str, success: bool, latency: i64, error: &str| PoolHealthResult {
        pool_id: id.into(),
        name: String::new(),
        success,
        status: if success { "passed" } else { "failed" }.into(),
        latency,
        error: error.into(),
    };
    POOL_HEALTH.lock().record(result("a", true, 12, ""));
    POOL_HEALTH.lock().record(result("b", false, 0, "dial refused"));

    let snap = POOL_HEALTH.lock().snapshot();
    assert!(
        snap["running"] == true && snap["completed"] == 2 && snap["passed"] == 1 && snap["failed"] == 1,
        "mid-run snapshot = {snap}, want running completed=2 passed=1 failed=1"
    );
    assert!(snap.get("finishedAt").is_none(), "a running job must not report finishedAt");

    POOL_HEALTH.lock().finish();
    let snap = POOL_HEALTH.lock().snapshot();
    assert_eq!(snap["running"], false, "finished snapshot running");
    assert!(snap.get("finishedAt").is_some(), "a finished job must report finishedAt");

    reset_job();
    let snap = POOL_HEALTH.lock().snapshot();
    assert!(snap["running"] == false && snap["completed"] == 0 && snap["total"] == 0, "reset snapshot = {snap}, want an idle job");
    assert_eq!(snap["results"], json!([]), "reset results");
}

// go: internal/handlers/dashboard/proxypools_healthcheck_test.go::TestPersistProxyPoolHealthNeverReactivates
#[tokio::test]
async fn persisting_health_never_switches_a_pool_on_or_off() {
    let (_file, state) = test_state();
    let insert = |name: &str, active: Option<bool>| {
        let data = ProxyPoolData {
            name: name.into(),
            proxy_url: "http://127.0.0.1:7890".into(),
            no_proxy: String::new(),
            r#type: "http".into(),
            strict_proxy: false,
            last_tested_at: None,
            last_error: None,
            is_active: active,
        };
        state.repo.insert_proxy_pool_data(&data).unwrap()["id"].as_str().unwrap().to_owned()
    };
    let disabled = insert("Disabled", Some(false));
    let active = insert("Active", None);

    // A passing check on the disabled pool records the pass and leaves the operator's decision alone.
    persist_pool_health(&state, &disabled, true, 42, "");
    assert!(!state.repo.get_proxy_pool(&disabled).unwrap().unwrap().is_active, "a passing health check reactivated an operator-disabled pool");

    // A failing check on the active pool marks it failed and leaves it on.
    persist_pool_health(&state, &active, false, 0, "dial refused");
    assert!(state.repo.get_proxy_pool(&active).unwrap().unwrap().is_active, "a failing health check switched the pool off");

    // The recorded state is queryable through the list endpoint.
    let (status, listed) = call(&state, "GET", "/api/proxy-pools", None).await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    let rows = listed["proxyPools"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "list returned {} pools, want 2", rows.len());
    let row = rows.iter().find(|row| row["name"] == "Active").unwrap_or_else(|| panic!("the Active pool is missing from the list: {listed}"));
    assert_eq!(row["testStatus"], "failed");
}

async fn drain_test_all(state: &ApiState) -> Value {
    for _ in 0..1000 {
        let (status, snap) = call(state, "GET", "/api/proxy-pools/test-all", None).await;
        assert_eq!(status, StatusCode::OK);
        if snap["running"] == false {
            return snap;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("background health check never finished");
}

// go: internal/handlers/dashboard/proxypools_testall_test.go::TestProxyPoolTestAllBackgroundRun
#[tokio::test]
async fn test_all_runs_in_the_background_and_deactivates_only_failures() {
    let _turn = JOB_LOCK.lock().await;
    reset_job();
    let (_file, state) = test_state();

    // The probe target doubles as the "proxy": the pool transport forwards a plain GET to this same server,
    // so a 204 means the pool passes. A pool on a closed port is the failure case. The probe blocks on
    // `release` so the run stays in flight while the second-click 409 is asserted.
    let release = Arc::new(tokio::sync::Semaphore::new(0));
    let gate = release.clone();
    let probe = serve(Router::new().fallback(move || {
        let gate = gate.clone();
        async move {
            let _ = tokio::time::timeout(std::time::Duration::from_secs(30), gate.acquire()).await;
            StatusCode::NO_CONTENT
        }
    }))
    .await;
    let relay = serve(Router::new().fallback(|| async { axum::Json(json!({"ok": true})) })).await;
    let _urls = ProbeUrlGuard::set(format!("{probe}/primary"), format!("{probe}/secondary"));

    let good_http = create_pool(&state, "Good HTTP", &probe, Some("http")).await;
    let dead_http = create_pool(&state, "Dead HTTP", &closed_proxy_url(), Some("http")).await;
    let good_relay = create_pool(&state, "Good Relay", &relay, Some("vercel")).await;
    let disabled_relay = create_pool(&state, "Disabled Relay", &relay, Some("vercel")).await;
    let (status, updated) = call(&state, "PUT", &format!("/api/proxy-pools/{disabled_relay}"), Some(r#"{"isActive":false}"#)).await;
    assert_eq!(status, StatusCode::OK, "{updated}");

    let (status, started) = call(&state, "POST", "/api/proxy-pools/test-all", None).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{started}");
    assert!(started["running"] == true && started["total"] == 4, "202 body = {started}, want running=true total=4");

    // A second click while the run is in flight reports progress instead of starting a second fan-out.
    let (again, _) = call(&state, "POST", "/api/proxy-pools/test-all", None).await;
    assert_eq!(again, StatusCode::CONFLICT, "second click");

    release.add_permits(1000);
    let snap = drain_test_all(&state).await;
    assert!(snap["running"] == false && snap["completed"] == 4 && snap["total"] == 4, "finished run = {snap}");
    assert!(snap["passed"] == 3 && snap["failed"] == 1, "finished run counts = {snap}, want 3/1");
    let results = snap["results"].as_array().unwrap();
    assert_eq!(results.len(), 4, "run recorded {} results, want 4", results.len());
    let by_pool = |id: &str| results.iter().find(|result| result["poolId"] == id).cloned().unwrap_or(Value::Null);
    let good = by_pool(&good_http);
    assert!(good["success"] == true && good["status"] == "passed", "good HTTP pool result = {good}");
    let dead = by_pool(&dead_http);
    assert!(dead["success"] == false && dead["status"] == "failed", "dead HTTP pool result = {dead}");
    assert_eq!(by_pool(&good_relay)["success"], true, "good relay pool result");
    assert_eq!(by_pool(&disabled_relay)["success"], true, "disabled relay pool result");

    // Neither outcome changes what the operator switched on or off.
    let active = |id: &str| pool_row(&state, id)["isActive"].clone();
    assert_eq!(active(&dead_http), true, "failed pool must stay on");
    assert_eq!(active(&disabled_relay), false, "a health check must not re-enable an operator-disabled pool");
    assert_eq!(active(&good_relay), true, "passing active pool untouched");
    assert_eq!(active(&good_http), true, "passing active pool untouched");

    // The slot is released: a later click starts a fresh run rather than reading 409 forever.
    let (again, _) = call(&state, "POST", "/api/proxy-pools/test-all", None).await;
    assert_eq!(again, StatusCode::ACCEPTED, "click after the run finished");
    drain_test_all(&state).await;
    reset_job();
}
