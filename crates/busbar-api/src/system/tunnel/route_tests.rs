//! Route tests for `/api/tunnel/*` against a fake host (no real cloudflared, tailscale or
//! network), plus the port of `internal/handlers/dashboard/tunnel_test.go`.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use async_trait::async_trait;
use axum::{Router, http::StatusCode};
use parking_lot::Mutex;
use serde_json::{Value, json};

use super::health::UrlRewrite;
use super::manager::{Service, ServiceConfig};
use super::net::Dns;
use super::pid::{kill_process, load_pid, process_alive};
use super::state::{MODE_NAMED, MODE_QUICK, load_state};
use super::test_support::{FakeHost, fake_host, health_router, serve};
use super::watchdog::Watchdog;
use crate::{
    ApiState,
    admin::test_support::{call, test_state, with_data_dir},
    system::process::{CommandOutput, ProcessRunner},
};

type Exec = dyn Fn(&str, &[String]) -> Result<Vec<u8>, String> + Send + Sync;

/// A machine whose tailscale is whatever the test says, and that has nothing else installed.
struct FakeRunner {
    tailscale: Option<PathBuf>,
    exec: Box<Exec>,
    calls: Mutex<Vec<Vec<String>>>,
}

impl FakeRunner {
    fn none() -> Arc<Self> {
        Arc::new(Self {
            tailscale: None,
            exec: Box::new(|_, _| panic!("must not exec tailscale when none is installed")),
            calls: Mutex::default(),
        })
    }

    fn tailscale(exec: impl Fn(&str, &[String]) -> Result<Vec<u8>, String> + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self {
            tailscale: Some("/usr/bin/tailscale".into()),
            exec: Box::new(exec),
            calls: Mutex::default(),
        })
    }
}

#[async_trait]
impl ProcessRunner for FakeRunner {
    fn find(&self, program: &str) -> Option<PathBuf> {
        self.tailscale.clone().filter(|_| program == "tailscale")
    }

    async fn run(&self, _program: &str, args: &[String], _limit: Duration) -> Result<CommandOutput, String> {
        self.calls.lock().push(args.to_vec());
        (self.exec)(_program, args).map(|stdout| CommandOutput {
            stdout,
            stderr: Vec::new(),
        })
    }

    async fn spawn(&self, _program: &str, _args: &[String]) -> Result<u32, String> {
        Err("no spawning in tests".into())
    }

    async fn stop(&self, _pid: u32) -> Result<(), String> {
        Ok(())
    }
}

struct Gateway {
    _db: tempfile::NamedTempFile,
    dir: tempfile::TempDir,
    state: ApiState,
    host: Arc<FakeHost>,
    service: Arc<Service>,
    worker: String,
}

fn set_settings(state: &ApiState, settings: Value) {
    let Value::Object(map) = settings else { panic!("settings must be an object") };
    state.repo.update_settings_raw(&map).unwrap();
}

fn service_on(dir: &Path, host: Arc<FakeHost>, rewrite: Option<UrlRewrite>) -> Arc<Service> {
    let mut config = ServiceConfig::new(dir, 20130);
    config.host = host;
    config.dns = Dns {
        servers: Vec::new(),
        os_fallback: false,
    };
    config.health_timeout = Duration::from_secs(2);
    config.probe_rewrite = rewrite;
    Service::new(config)
}

/// A dashboard on a temp data dir with the safety gate satisfied and a tunnel service that
/// answers for `tunnel_url`. The worker mapping service refuses registration, so a quick enable
/// takes the documented fallback of probing the tunnel URL directly.
async fn gateway(tunnel_url: &str, rewrite: Option<UrlRewrite>) -> Gateway {
    let (db, mut state) = test_state();
    let dir = tempfile::tempdir().unwrap();
    with_data_dir(&mut state, dir.path());
    state.process_runner = FakeRunner::none();
    let worker = format!(
        "http://{}",
        serve(Router::new().fallback(|| async { StatusCode::BAD_GATEWAY })).await
    );
    set_settings(
        &state,
        json!({"requireLogin": true, "requireApiKey": true, "tunnelWorkerUrl": worker}),
    );
    let host = fake_host(dir.path(), tunnel_url);
    let service = service_on(dir.path(), host.clone(), rewrite);
    super::install(service.clone());
    Gateway {
        _db: db,
        dir,
        state,
        host,
        service,
        worker,
    }
}

async fn wait_until_dead(pid: u32) {
    for _ in 0..100 {
        if !process_alive(pid) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("process {pid} is still alive");
}

// The enable route: quick tunnel through to a running connector, state file and settings.
#[tokio::test]
async fn enable_quick_tunnel_route() {
    let origin = serve(health_router()).await;
    let url = format!("http://{origin}");
    let gw = gateway(&url, None).await;

    let (status, body) = call(&gw.state, "POST", "/api/tunnel/enable", Some("{}")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["success"], true);
    assert_eq!(body["tunnelUrl"], url.as_str());
    assert_eq!(body["mode"], "quick");
    assert_eq!(body["alreadyRunning"], false);
    let short_id = body["shortId"].as_str().unwrap();
    assert_eq!(short_id.len(), 6);
    assert_eq!(body["publicUrl"], format!("https://r{short_id}.abc-tunnel.us"));

    // The connector is a real process recorded in the PID file, and the identity is on disk.
    let pid = load_pid(gw.service.paths());
    assert!(pid > 0 && process_alive(pid));
    let st = load_state(gw.service.paths()).unwrap();
    assert_eq!((st.short_id.as_str(), st.tunnel_url.as_str(), st.mode.as_str()), (short_id, url.as_str(), MODE_QUICK));
    // The URL is not copied into settings; only the flag is.
    let settings = gw.state.repo.get_settings_raw().unwrap();
    assert_eq!(settings["tunnelEnabled"], true);
    assert!(settings.get("tunnelUrl").is_none());
    let spawns = gw.host.spawns.lock().clone();
    assert_eq!(spawns.len(), 1);
    assert!(spawns[0].quick && spawns[0].token.is_empty());
    assert_eq!(spawns[0].origin, "http://127.0.0.1:20130");

    gw.service.disable().await.unwrap();
}

// An operator's token and domain run a named connector, and the credentials are kept for a restore.
#[tokio::test]
async fn enable_named_tunnel_route() {
    let origin = serve(health_router()).await;
    // A named tunnel's endpoint is the operator's https hostname; the test answers for it locally.
    let target = format!("http://{origin}");
    let rewrite: UrlRewrite = Arc::new(move |url: &str| {
        if url == "https://router.example.com" { target.clone() } else { url.to_owned() }
    });
    let gw = gateway("", Some(rewrite)).await;
    let token = "eyJhIjoiNGIyMDllNDNhNzYwODY2MjNmZjZlOTEyNDhiNmE4MWIiLCJ0IjoiMjcwMWFhYjctNzEyOS00NzkwLWIwYTMtOTA2Y2NkNmExYzU0In0";

    let request = json!({"token": token, "customDomain": "router.example.com:8080", "shortId": "mygw"});
    let (status, body) = call(&gw.state, "POST", "/api/tunnel/enable", Some(&request.to_string())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["mode"], "named");
    assert_eq!(body["tunnelUrl"], "https://router.example.com");
    assert_eq!(body["publicUrl"], "https://rmygw.abc-tunnel.us");
    assert_eq!(body["shortId"], "mygw");

    let spawns = gw.host.spawns.lock().clone();
    assert_eq!(spawns.len(), 1);
    assert!(!spawns[0].quick, "a token must run a named connector");
    assert_eq!(spawns[0].token, token);
    let st = load_state(gw.service.paths()).unwrap();
    assert_eq!((st.mode.as_str(), st.tunnel_url.as_str()), (MODE_NAMED, "https://router.example.com"));
    let settings = gw.state.repo.get_settings_raw().unwrap();
    assert_eq!(settings["tunnelToken"], token);
    assert_eq!(settings["tunnelCustomDomain"], "router.example.com:8080");
    assert_eq!(settings["tunnelEnabled"], true);

    // A named tunnel's status reports the operator's hostname, not the worker alias.
    let (_, status_body) = call(&gw.state, "GET", "/api/tunnel/status", None).await;
    let tunnel = &status_body["tunnel"];
    assert_eq!(tunnel["mode"], "named");
    assert_eq!(tunnel["tunnelUrl"], "https://router.example.com");
    assert_eq!(tunnel["publicUrl"], "https://router.example.com");
    assert_eq!(tunnel["state"], "connected");
    assert_eq!(tunnel["token"], token);

    gw.service.disable().await.unwrap();
}

// The status route reports a live process, and the exact shape the dashboard reads.
#[tokio::test]
async fn tunnel_status_route() {
    let origin = serve(health_router()).await;
    let url = format!("http://{origin}");
    let gw = gateway(&url, None).await;

    let (_, off) = call(&gw.state, "GET", "/api/tunnel/status", None).await;
    assert_eq!(off["tunnel"]["state"], "off");
    assert_eq!(off["tunnel"]["rotatedAt"], "0001-01-01T00:00:00Z");
    assert_eq!(off["tunnel"]["workerUrl"], gw.service.worker_url());
    assert_eq!(off["tunnel"]["reconnecting"], false);
    assert_eq!(off["download"], json!({"downloading": false, "progress": 0}));

    let (status, enabled) = call(&gw.state, "POST", "/api/tunnel/enable", None).await;
    assert_eq!(status, StatusCode::OK, "{enabled}");
    let (_, on) = call(&gw.state, "GET", "/api/tunnel/status", None).await;
    let tunnel = &on["tunnel"];
    assert_eq!(tunnel["enabled"], true);
    assert_eq!(tunnel["settingsEnabled"], true);
    assert_eq!(tunnel["running"], true);
    assert_eq!(tunnel["state"], "connected");
    assert_eq!(tunnel["mode"], "quick");
    assert_eq!(tunnel["tunnelUrl"], url.as_str());
    assert_eq!(tunnel["shortId"], enabled["shortId"]);
    assert_eq!(tunnel["publicUrl"], enabled["publicUrl"]);
    assert_eq!(tunnel["previousUrl"], "");

    gw.service.disable().await.unwrap();
}

// Disable stops the connector, keeps the identity and answers like Go.
#[tokio::test]
async fn disable_tunnel_route() {
    let origin = serve(health_router()).await;
    let gw = gateway(&format!("http://{origin}"), None).await;
    let (_, enabled) = call(&gw.state, "POST", "/api/tunnel/enable", None).await;
    let pid = load_pid(gw.service.paths());
    assert!(process_alive(pid));

    let (status, body) = call(&gw.state, "POST", "/api/tunnel/disable", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({"success": true}));
    wait_until_dead(pid).await;
    assert_eq!(load_pid(gw.service.paths()), 0);
    // The short id survives so a re-enable keeps the same public hostname.
    let st = load_state(gw.service.paths()).unwrap();
    assert_eq!(st.short_id, enabled["shortId"].as_str().unwrap());
    assert_eq!(st.tunnel_url, "");
    assert_eq!(gw.state.repo.get_settings_raw().unwrap()["tunnelEnabled"], false);
    assert!(gw.host.kills.lock().contains(&20130), "the port sweep must run");

    let (_, after) = call(&gw.state, "GET", "/api/tunnel/status", None).await;
    assert_eq!(after["tunnel"]["state"], "off");
    assert_eq!(after["tunnel"]["running"], false);

    // Disabling again, with nothing running, still succeeds.
    let (status, _) = call(&gw.state, "POST", "/api/tunnel/disable", None).await;
    assert_eq!(status, StatusCode::OK);
}

// A gateway restart loses the in-memory service but the connector, its PID file and the state
// file survive; a watchdog start brings back a connector that died while the gateway was down.
#[tokio::test]
async fn tunnel_recovers_after_gateway_restart() {
    let origin = serve(health_router()).await;
    let url = format!("http://{origin}");
    let gw = gateway(&url, None).await;
    let (_, enabled) = call(&gw.state, "POST", "/api/tunnel/enable", None).await;
    let short_id = enabled["shortId"].as_str().unwrap().to_owned();
    let pid = load_pid(gw.service.paths());

    // "Restart": a fresh service over the same data dir, with nothing in memory. The worker
    // alias a quick tunnel is probed through is answered by the local origin.
    let alias_target = url.clone();
    let alias: UrlRewrite = Arc::new(move |probed: &str| {
        if probed.ends_with(".abc-tunnel.us") { alias_target.clone() } else { probed.to_owned() }
    });
    let restarted = service_on(gw.dir.path(), gw.host.clone(), Some(alias));
    restarted.set_worker_url(&gw.worker);
    super::install(restarted.clone());
    let (_, status) = call(&gw.state, "GET", "/api/tunnel/status", None).await;
    assert_eq!(status["tunnel"]["running"], true, "the surviving connector was not found again");
    assert_eq!(status["tunnel"]["shortId"], short_id.as_str());
    assert_eq!(status["tunnel"]["state"], "connected");

    // A healthy tunnel is left alone by the startup tick: no second connector.
    let watchdog = Watchdog::new(restarted.clone(), Arc::new(|| true));
    watchdog.restart("startup").await;
    assert_eq!(gw.host.spawns.lock().len(), 1);
    assert_eq!(load_pid(restarted.paths()), pid);

    // The connector dies while the gateway is down: the dashboard says so, the watchdog heals it.
    kill_process(pid);
    wait_until_dead(pid).await;
    let (_, dead) = call(&gw.state, "GET", "/api/tunnel/status", None).await;
    assert_eq!(dead["tunnel"]["running"], false);
    assert_eq!(dead["tunnel"]["state"], "error");

    // A gate that is off (the operator disabled the tunnel) restarts nothing.
    Watchdog::new(restarted.clone(), Arc::new(|| false)).restart("startup").await;
    assert_eq!(gw.host.spawns.lock().len(), 1);

    watchdog.restart("startup").await;
    assert_eq!(gw.host.spawns.lock().len(), 2, "no connector was started");
    let (_, healed) = call(&gw.state, "GET", "/api/tunnel/status", None).await;
    assert_eq!(healed["tunnel"]["running"], true);
    assert_eq!(healed["tunnel"]["shortId"], short_id.as_str(), "the public hostname rotated");
    assert_eq!(healed["tunnel"]["state"], "connected");

    restarted.disable().await.unwrap();
}

#[tokio::test]
async fn enable_route_error_statuses() {
    let gw = gateway("", None).await;

    // The safety gate refuses to publish an open dashboard.
    set_settings(&gw.state, json!({"requireApiKey": false}));
    let (status, body) = call(&gw.state, "POST", "/api/tunnel/enable", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body["error"],
        "security required: enable \"Require API key\" before activating the tunnel"
    );
    // Without a stored value a key is required, so nothing has to be switched on first.
    assert!(super::handlers::safety_gate(&serde_json::Map::new()).is_none());
    set_settings(&gw.state, json!({"requireApiKey": true, "requireLogin": false}));
    let (status, body) = call(&gw.state, "POST", "/api/tunnel/enable", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"].as_str().unwrap().contains("Require login"));
    set_settings(&gw.state, json!({"requireLogin": true}));

    // A start already in flight is a retry hint (409), not a failure.
    gw.service.inner.lock().spawn_in_progress = true;
    let (status, body) = call(&gw.state, "POST", "/api/tunnel/enable", None).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(body["error"].as_str().unwrap().contains("already in progress"));
    gw.service.inner.lock().spawn_in_progress = false;

    // Anything else is a 500 carrying the cause.
    *gw.host.spawn_error.lock() = Some("boom".into());
    let (status, body) = call(&gw.state, "POST", "/api/tunnel/enable", None).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(body["error"], "tunnel.Enable: boom");
    assert_eq!(gw.state.repo.get_settings_raw().unwrap().get("tunnelEnabled"), None);
}

// go: internal/handlers/dashboard/tunnel_test.go::TestHandleTunnelEndpoints
#[tokio::test]
async fn go_handle_tunnel_endpoints() {
    let (_db, mut state) = test_state();
    let dir = tempfile::tempdir().unwrap();
    // The state file is the authority for the live hostname, so the data dir is isolated.
    with_data_dir(&mut state, dir.path());
    state.process_runner = FakeRunner::none();
    // The port sweep of a disable must not reach the developer's real processes.
    super::install(service_on(dir.path(), FakeHost::new(None, ""), None));

    // TunnelStatus_Empty
    let (status, body) = call(&state, "GET", "/api/tunnel/status", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["tunnel"]["enabled"], false);
    assert_eq!(body["tunnel"]["running"], false);
    assert_eq!(body["tailscale"]["enabled"], false);

    // TunnelStatus_WithSettings: a settings flag with no live connector is a dead tunnel, and
    // the stored URL is only the fallback for a missing state file.
    set_settings(&state, json!({"tunnelEnabled": true, "tunnelUrl": "https://test.trycloudflare.com"}));
    let (_, body) = call(&state, "GET", "/api/tunnel/status", None).await;
    assert_eq!(body["tunnel"]["settingsEnabled"], true);
    assert_eq!(body["tunnel"]["enabled"], false);
    assert_eq!(body["tunnel"]["running"], false);
    assert_eq!(body["tunnel"]["tunnelUrl"], "https://test.trycloudflare.com");

    // TunnelEnable_ReturnsCleanError: serving without a key fails the safety gate.
    set_settings(&state, json!({"requireApiKey": false}));
    let (status, body) = call(&state, "POST", "/api/tunnel/enable", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(!body["error"].as_str().unwrap_or_default().is_empty());

    // TunnelDisable_Success
    let (status, body) = call(&state, "POST", "/api/tunnel/disable", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["success"], true);

    // TailscaleCheck: no binary means not installed and not logged in, and nothing is exec'd.
    let (status, body) = call(&state, "GET", "/api/tunnel/tailscale-check", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["installed"], false);
    assert_eq!(body["loggedIn"], false);

    // TailscaleEnable_ReturnsCleanError
    let (status, body) = call(&state, "POST", "/api/tunnel/tailscale-enable", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(!body["error"].as_str().unwrap_or_default().is_empty());

    // TailscaleEnable_NeedsLoginIsNotAnError: the dashboard needs the auth URL for its login
    // button, so a logged-out daemon answers 200 with needsLogin.
    state.process_runner = FakeRunner::tailscale(|_, args| {
        if args.first().is_some_and(|a| a == "status") {
            Ok(br#"{"BackendState":"NoState"}"#.to_vec())
        } else {
            Ok(b"To authenticate, visit: https://login.tailscale.com/a/abc123".to_vec())
        }
    });
    let (status, body) = call(&state, "POST", "/api/tunnel/tailscale-enable", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["success"], false);
    assert_eq!(body["needsLogin"], true);
    assert_eq!(body["authUrl"], "https://login.tailscale.com/a/abc123");

    // TailscaleDisable_Success: the funnel is reset exactly once.
    let runner = FakeRunner::tailscale(|_, _| Ok(Vec::new()));
    state.process_runner = runner.clone();
    let (status, body) = call(&state, "POST", "/api/tunnel/tailscale-disable", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["success"], true);
    let resets = runner.calls.lock().iter().filter(|args| args.first().is_some_and(|a| a == "funnel")).count();
    assert_eq!(resets, 1, "funnel reset ran {resets} times");
}
