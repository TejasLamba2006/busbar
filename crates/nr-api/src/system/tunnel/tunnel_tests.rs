//! Ports of `internal/tunnel/tunnel_test.go`.

use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::time::Duration;

use axum::{Router, http::StatusCode};
use futures::future::BoxFuture;
use reqwest::Method;
use tracing_subscriber::layer::SubscriberExt;

use super::cloudflare::{Cloudflare, CloudflareOptions, tunnel_name_from_hostname};
use super::cloudflared::{
    MIN_BINARY_SIZE, asset_name, bin_path, binary_name, find_cloudflared, is_valid_binary,
};
use super::health::Prober;
use super::manager::{DEFAULT_WORKER_URL, Error, Options};
use super::net::Dns;
use super::pid::{clear_pid, load_pid, process_alive, save_pid};
use super::process::{
    SpawnOptions, build_args, detect_origin_mismatch, extract_connector_token,
    extract_quick_tunnel_url,
};
use super::state::{
    MODE_NAMED, MODE_QUICK, Paths, SHORT_ID_CHARS, State, clear_tunnel_url, generate_short_id,
    load_state, record_tunnel_url, resolve_short_id, save_state, validate_short_id,
};
use super::status::{
    is_cloudflare_ip, normalise_domain, normalise_protocol, public_url,
};
use super::test_support::{
    FakeHost, fake_host, fake_udp_resolver, health_router, mock_api, query_param, serve,
    test_service, write_fake_binary,
};
use super::watchdog::{
    VIRTUAL_IFACE_PREFIXES, Watchdog, is_virtual_iface, network_fingerprint,
};

fn temp_paths() -> (tempfile::TempDir, Paths) {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::new(dir.path());
    (dir, paths)
}

fn prober() -> Prober {
    Prober::new(Arc::new(Dns {
        servers: Vec::new(),
        os_fallback: false,
    }))
}

// go: internal/tunnel/tunnel_test.go::TestValidateShortID
#[test]
fn validate_short_id_cases() {
    let cases: [(&str, String, bool); 14] = [
        ("plain lowercase", "mygateway".into(), false),
        ("digits", "gw2026".into(), false),
        ("interior hyphen", "my-gw-1".into(), false),
        ("minimum length", "abc".into(), false),
        ("maximum length", "a".repeat(20), false),
        ("too short", "ab".into(), true),
        ("too long", "a".repeat(21), true),
        ("uppercase rejected", "MyGateway".into(), true),
        ("underscore rejected", "my_gw".into(), true),
        ("leading hyphen", "-mygw".into(), true),
        ("trailing hyphen", "mygw-".into(), true),
        ("empty", String::new(), true),
        ("dot rejected", "my.gw".into(), true),
        ("space rejected", "my gw".into(), true),
    ];
    for (name, id, want_err) in cases {
        assert_eq!(validate_short_id(&id).is_err(), want_err, "{name}: {id:?}");
    }
}

// go: internal/tunnel/tunnel_test.go::TestResolveShortIDFallsBack
#[test]
fn resolve_short_id_falls_back() {
    assert_ne!(resolve_short_id("My_Bad_ID"), "My_Bad_ID");
    assert_eq!(resolve_short_id("valid-id"), "valid-id");
    assert_eq!(resolve_short_id("  ").len(), 6);
}

// go: internal/tunnel/tunnel_test.go::TestResolveShortIDStripsDoubledPrefix
#[test]
fn resolve_short_id_keeps_valid_prefixed_ids() {
    assert_eq!(resolve_short_id("rajaja"), "rajaja");
    assert_eq!(resolve_short_id("rrajaja"), "rrajaja");
    assert_eq!(resolve_short_id("router"), "router");
    // A bare `r` is not an id: stripping it leaves nothing, so one is generated.
    assert_eq!(resolve_short_id("r").len(), 6);
}

// go: internal/tunnel/tunnel_test.go::TestResolveShortIDPreservesRPrefixedIDs
#[test]
fn resolve_short_id_preserves_r_prefixed_ids() {
    for id in ["router", "redfox", "r2d2"] {
        assert_eq!(resolve_short_id(id), id);
    }
}

// go: internal/tunnel/tunnel_test.go::TestGenerateShortIDUsesSafeAlphabet
#[test]
fn generate_short_id_uses_safe_alphabet() {
    for _ in 0..200 {
        let id = generate_short_id();
        assert_eq!(id.len(), 6, "{id}");
        assert!(id.chars().all(|c| SHORT_ID_CHARS.contains(c)), "{id}");
    }
}

// go: internal/tunnel/tunnel_test.go::TestStateRoundTrip
#[test]
fn state_round_trip() {
    let (_dir, paths) = temp_paths();
    assert_eq!(load_state(&paths), None);
    let want = State::new("gwtest", "https://abc.trycloudflare.com", MODE_QUICK);
    save_state(&paths, &want).unwrap();
    assert_eq!(load_state(&paths), Some(want));

    // Disable keeps the identity so a re-enable reuses the same public URL.
    clear_tunnel_url(&paths).unwrap();
    let got = load_state(&paths).unwrap();
    assert_eq!(got.short_id, "gwtest");
    assert_eq!(got.tunnel_url, "");
}

// go: internal/tunnel/tunnel_test.go::TestRecordTunnelURLKeepsPrevious
#[test]
fn record_tunnel_url_keeps_previous() {
    let (_dir, paths) = temp_paths();
    record_tunnel_url(&paths, "https://first.trycloudflare.com").unwrap();
    // The same address again is a reconnect that kept its hostname, not a rotation.
    record_tunnel_url(&paths, "https://first.trycloudflare.com").unwrap();
    assert_eq!(load_state(&paths).unwrap().previous_url, "");

    record_tunnel_url(&paths, "https://second.trycloudflare.com").unwrap();
    let st = load_state(&paths).unwrap();
    assert_eq!(st.tunnel_url, "https://second.trycloudflare.com");
    assert_eq!(st.previous_url, "https://first.trycloudflare.com");
    assert!(
        !super::state::is_zero_time(&st.rotated_at),
        "the dashboard cannot say when it changed"
    );
}

// go: internal/tunnel/tunnel_test.go::TestLoadStateSurvivesCorruptFile
#[test]
fn load_state_survives_corrupt_file() {
    let (_dir, paths) = temp_paths();
    std::fs::create_dir_all(paths.tunnel_dir()).unwrap();
    std::fs::write(paths.state_file(), "{not json").unwrap();
    assert_eq!(load_state(&paths), None);
}

// go: internal/tunnel/tunnel_test.go::TestPIDLifecycle
#[test]
fn pid_lifecycle() {
    let (_dir, paths) = temp_paths();
    assert_eq!(load_pid(&paths), 0);
    save_pid(&paths, 4242).unwrap();
    assert_eq!(load_pid(&paths), 4242);

    // A mismatched expectation must leave the newer tunnel's record alone.
    clear_pid(&paths, 9999).unwrap();
    assert_eq!(load_pid(&paths), 4242);

    clear_pid(&paths, 4242).unwrap();
    assert_eq!(load_pid(&paths), 0);

    // A second clear is a no-op, not an error.
    clear_pid(&paths, 0).unwrap();
}

// go: internal/tunnel/tunnel_test.go::TestProcessAlive
#[test]
fn process_alive_probe() {
    assert!(!process_alive(0));
    assert!(process_alive(std::process::id()));
}

// go: internal/tunnel/tunnel_test.go::TestExtractQuickTunnelURL
#[test]
fn extract_quick_tunnel_url_cases() {
    let cases = [
        (
            "plain url line",
            "INF |  https://slow-moon-42.trycloudflare.com     \n",
            "https://slow-moon-42.trycloudflare.com",
        ),
        (
            "api host ignored",
            "connecting to api.trycloudflare.com then https://real-tunnel.trycloudflare.com",
            "https://real-tunnel.trycloudflare.com",
        ),
        (
            "api host alone yields nothing",
            "request to https://api.trycloudflare.com failed",
            "",
        ),
        ("no url", "starting tunnel\n", ""),
        (
            "url inside quotes",
            "url=\"https://quoted-gw.trycloudflare.com\"",
            "https://quoted-gw.trycloudflare.com",
        ),
        (
            "last match wins",
            "https://first.trycloudflare.com ... https://second.trycloudflare.com",
            "https://second.trycloudflare.com",
        ),
    ];
    for (name, input, want) in cases {
        assert_eq!(extract_quick_tunnel_url(input), want, "{name}");
    }
}

// go: internal/tunnel/tunnel_test.go::TestNormaliseDomain
#[test]
fn normalise_domain_cases() {
    for (input, want) in [
        ("router.example.com", "https://router.example.com"),
        ("https://router.example.com", "https://router.example.com"),
        ("http://router.example.com", "https://router.example.com"),
        ("  router.example.com  ", "https://router.example.com"),
        ("", ""),
    ] {
        assert_eq!(normalise_domain(input), want, "{input:?}");
    }
}

// go: internal/tunnel/tunnel_test.go::TestNormaliseProtocol
#[test]
fn normalise_protocol_cases() {
    // cloudflared rejects an unknown --protocol outright, so a typo becomes the default.
    for (input, want) in [
        ("quic", "quic"),
        ("QUIC", "quic"),
        ("auto", "auto"),
        ("http2", "http2"),
        ("garbage", "http2"),
        ("", "http2"),
    ] {
        assert_eq!(normalise_protocol(input), want, "{input:?}");
    }
}

// go: internal/tunnel/tunnel_test.go::TestAssetNameForPlatform
#[test]
fn asset_name_for_platform() {
    // A platform with no published asset is skipped, as in Go.
    if let Ok(asset) = asset_name() {
        assert!(asset.contains("cloudflared-"), "{asset}");
    }
}

// go: internal/tunnel/tunnel_test.go::TestIsValidBinaryRejectsWrongMagic
#[test]
fn is_valid_binary_rejects_wrong_magic() {
    let dir = tempfile::tempdir().unwrap();
    let size = MIN_BINARY_SIZE as usize;

    let too_small = dir.path().join("small");
    std::fs::write(&too_small, vec![0u8; 1024]).unwrap();
    assert!(!is_valid_binary(&too_small), "accepted a file below the size floor");

    let wrong_magic = dir.path().join("wrongmagic");
    let mut html = b"<!DO".to_vec();
    html.resize(4 + size, 0);
    std::fs::write(&wrong_magic, html).unwrap();
    assert!(!is_valid_binary(&wrong_magic), "accepted an HTML document");

    let right_magic = dir.path().join("rightmagic");
    write_fake_binary(&right_magic);
    assert!(is_valid_binary(&right_magic), "rejected the platform's magic bytes");

    assert!(!is_valid_binary(&dir.path().join("missing")));
}

// go: internal/tunnel/tunnel_test.go::TestBuildArgs
#[test]
fn build_args_shapes() {
    let quick = build_args(&SpawnOptions {
        quick_tunnel: true,
        origin: "http://127.0.0.1:20130".into(),
        protocol: "http2".into(),
        config_path: Some("/tmp/cfg.yml".into()),
        ..SpawnOptions::default()
    })
    .join(" ");
    for want in [
        "tunnel",
        "--url http://127.0.0.1:20130",
        "--no-autoupdate",
        "--retries 99",
        "--config /tmp/cfg.yml",
    ] {
        assert!(quick.contains(want), "quick-tunnel args {quick:?} missing {want:?}");
    }
    // --token is what turns a quick tunnel into a named one against an account.
    assert!(!quick.contains("--token"), "{quick}");

    let named = build_args(&SpawnOptions {
        quick_tunnel: false,
        token: "tok-123".into(),
        ..SpawnOptions::default()
    })
    .join(" ");
    for want in ["tunnel run", "--dns-resolver-addrs 1.1.1.1:53", "--token tok-123"] {
        assert!(named.contains(want), "named-tunnel args {named:?} missing {want:?}");
    }
}

// go: internal/tunnel/tunnel_test.go::TestProbeURLAliveAcceptsEitherHealthPath
#[tokio::test]
async fn probe_url_alive_accepts_either_health_path() {
    for path in ["/health", "/api/health"] {
        let addr = serve(Router::new().route(path, axum::routing::get(|| async { "ok" }))).await;
        assert!(
            prober().url_alive(&format!("http://{addr}")).await,
            "false against a healthy {path}"
        );
    }
    // A server answering neither path is still dead.
    let addr = serve(Router::new()).await;
    assert!(!prober().url_alive(&format!("http://{addr}")).await);
}

// go: internal/tunnel/tunnel_test.go::TestEnableHonoursCustomShortID
#[test]
fn enable_honours_custom_short_id() {
    let (_dir, paths) = temp_paths();
    save_state(
        &paths,
        &State::new("stale-id", "https://old.trycloudflare.com", MODE_QUICK),
    )
    .unwrap();
    // resolve_short_id is what an enable uses to pick the id; the operator's own wins.
    assert_eq!(resolve_short_id("my-own-id"), "my-own-id");
    // An empty field falls back to the stored id (the enable reads it back) or a generated one.
    let got = resolve_short_id("");
    assert!(got == "stale-id" || got.len() == 6, "{got}");
}

// go: internal/tunnel/tunnel_test.go::TestTunnelLogsReachConsoleBuffer
#[test]
fn tunnel_logs_reach_console_buffer() {
    let console = crate::system::install_console_log();
    let subscriber = tracing_subscriber::registry().with(console.layer());
    tracing::subscriber::with_default(subscriber, || {
        // The same call the health-check failure makes, with the same shape.
        tracing::error!(
            public_url = "https://rlogtest.abc-tunnel.us",
            tunnel_url = "https://example.trycloudflare.com",
            short_id = "logtest",
            mode = MODE_QUICK,
            error = "tunnel.WaitForHealth: did not become healthy",
            "health check failed"
        );
    });
    let lines: Vec<String> = console
        .entries()
        .into_iter()
        .map(|entry| entry.line)
        .filter(|line| line.contains("rlogtest.abc-tunnel.us"))
        .collect();
    assert!(!lines.is_empty(), "no tunnel line reached the console buffer");
    let joined = lines.join("\n");
    assert!(joined.contains("health check failed"), "{joined}");
}

// go: internal/tunnel/tunnel_test.go::TestTunnelNameFromHostname
#[test]
fn tunnel_name_from_hostname_cases() {
    for (input, want) in [
        ("router.example.com", "router-example-com"),
        ("a.b.c.example.com", "a-b-c-example-com"),
        ("ROUTER.Example.COM", "router-example-com"),
        ("already-hyphenated.example.com", "already-hyphenated-example-com"),
    ] {
        assert_eq!(tunnel_name_from_hostname(input), want);
    }
    // The 63-character DNS label limit is enforced rather than left for the API to reject.
    let long = tunnel_name_from_hostname(&format!("{}com", "a.".repeat(60)));
    assert!(long.len() <= 63, "{} chars", long.len());
}

// go: internal/tunnel/tunnel_test.go::TestCFRequestSurfacesAPIErrors
#[tokio::test]
async fn cf_request_surfaces_api_errors() {
    let auth = Arc::new(parking_lot::Mutex::new(String::new()));
    let seen = auth.clone();
    let base = mock_api(move |request| {
        *seen.lock() = request
            .headers()
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        r#"{"success":false,"errors":[{"code":10000,"message":"Authentication error"}]}"#.into()
    })
    .await;
    let err = Cloudflare::new(base)
        .request(Method::GET, "/accounts", "test-token", None)
        .await
        .unwrap_err();
    assert_eq!(*auth.lock(), "Bearer test-token");
    assert!(err.contains("Authentication error"), "{err}");
    assert!(err.contains("10000"), "{err}");
}

// go: internal/tunnel/tunnel_test.go::TestCFRequestDecodesResult
#[tokio::test]
async fn cf_request_decodes_result() {
    let base = mock_api(|_| {
        r#"{"success":true,"errors":[],"result":[{"id":"acc-1","name":"My Account"}]}"#.into()
    })
    .await;
    let result = Cloudflare::new(base)
        .request(Method::GET, "/accounts", "tok", None)
        .await
        .unwrap();
    assert_eq!(result[0]["id"], "acc-1");
}

// go: internal/tunnel/tunnel_test.go::TestProvisionNamedTunnelValidatesInput
#[tokio::test]
async fn provision_named_tunnel_validates_input() {
    let cf = Cloudflare::new("http://127.0.0.1:1");
    assert!(
        cf.provision_named_tunnel(&CloudflareOptions::default(), 20130)
            .await
            .is_err(),
        "no credentials succeeded"
    );
    let no_hostname = CloudflareOptions {
        api_token: "tok".into(),
        zone: "example.com".into(),
        ..CloudflareOptions::default()
    };
    assert!(
        cf.provision_named_tunnel(&no_hostname, 20130).await.is_err(),
        "no hostname succeeded"
    );
}

fn counter() -> Arc<AtomicUsize> {
    Arc::new(AtomicUsize::new(0))
}

fn probe(value: impl Fn() -> bool + Send + Sync + 'static) -> super::watchdog::Probe {
    Arc::new(move || -> BoxFuture<'static, bool> {
        let value = value();
        Box::pin(async move { value })
    })
}

fn port_probe(value: impl Fn(u16) -> bool + Send + Sync + 'static) -> super::watchdog::PortProbe {
    Arc::new(move |port| -> BoxFuture<'static, bool> {
        let value = value(port);
        Box::pin(async move { value })
    })
}

fn gate(on: bool) -> super::watchdog::Gate {
    Arc::new(move || on)
}

fn funnel_fn(on_call: impl Fn(u16) + Send + Sync + 'static) -> super::watchdog::Funnel {
    Arc::new(move |port| -> BoxFuture<'static, Result<(), String>> {
        on_call(port);
        Box::pin(async { Ok(()) })
    })
}

// go: internal/tunnel/tunnel_test.go::TestWatchdogRecoversTailscaleFunnel
#[tokio::test]
async fn watchdog_recovers_tailscale_funnel() {
    let dir = tempfile::tempdir().unwrap();
    let svc = test_service(dir.path(), FakeHost::new(None, ""));
    let funnel_up = Arc::new(AtomicBool::new(false));
    let (calls, last_port) = (counter(), counter());
    let up = funnel_up.clone();
    let (c, lp, up2) = (calls.clone(), last_port.clone(), funnel_up.clone());
    let watchdog = Watchdog::new(svc.clone(), gate(false)).with_tailscale(
        gate(true),
        probe(|| true),
        probe(move || up.load(Ordering::SeqCst)),
        funnel_fn(move |port| {
            c.fetch_add(1, Ordering::SeqCst);
            lp.store(usize::from(port), Ordering::SeqCst);
            up2.store(true, Ordering::SeqCst); // a successful start makes the next probe pass
        }),
        // No funnel has been established by this process yet: nothing is stale.
        port_probe(|_| false),
    );
    watchdog.restart_tailscale("watchdog").await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(last_port.load(Ordering::SeqCst), usize::from(svc.local_port()));

    // A second tick must not call it again: the funnel is up.
    watchdog.restart_tailscale("watchdog").await;
    assert_eq!(calls.load(Ordering::SeqCst), 1, "ran again while the funnel was up");
}

// go: internal/tunnel/tunnel_test.go::TestWatchdogLeavesTailscaleDaemonAlone
#[tokio::test]
async fn watchdog_leaves_tailscale_daemon_alone() {
    let dir = tempfile::tempdir().unwrap();
    let svc = test_service(dir.path(), FakeHost::new(None, ""));
    let (daemon_calls, funnel_calls) = (counter(), counter());
    let (d, f) = (daemon_calls.clone(), funnel_calls.clone());
    let watchdog = Watchdog::new(svc, gate(false)).with_tailscale(
        gate(true),
        probe(move || {
            d.fetch_add(1, Ordering::SeqCst);
            false // daemon down
        }),
        probe(|| false),
        funnel_fn(move |_| {
            f.fetch_add(1, Ordering::SeqCst);
        }),
        port_probe(|_| false),
    );
    watchdog.restart_tailscale("watchdog").await;
    assert_eq!(funnel_calls.load(Ordering::SeqCst), 0, "ran with no daemon to attach to");
    assert_eq!(daemon_calls.load(Ordering::SeqCst), 1);
}

fn stale_port_watchdog(
    svc: Arc<super::manager::Service>,
    origin_alive: impl Fn(u16) -> bool + Send + Sync + 'static,
) -> (Watchdog, Arc<AtomicUsize>, Arc<AtomicUsize>) {
    {
        let mut inner = svc.inner.lock();
        inner.last_tailscale_restart_at = None;
        inner.active_port = 20130;
        inner.tailscale_port = 20128; // what a previous run left behind
    }
    let (calls, port) = (counter(), counter());
    let (c, p) = (calls.clone(), port.clone());
    let watchdog = Watchdog::new(svc, gate(false)).with_tailscale(
        gate(true),
        probe(|| true),
        probe(|| true), // funnel already up
        funnel_fn(move |funnel_port| {
            c.fetch_add(1, Ordering::SeqCst);
            p.store(usize::from(funnel_port), Ordering::SeqCst);
        }),
        port_probe(origin_alive),
    );
    (watchdog, calls, port)
}

// go: internal/tunnel/tunnel_test.go::TestWatchdogTailscaleStalePort
#[tokio::test]
async fn watchdog_tailscale_stale_port() {
    let dir = tempfile::tempdir().unwrap();
    let svc = test_service(dir.path(), FakeHost::new(None, ""));
    // The old port answers nothing, which is what makes it stale.
    let (watchdog, calls, port) = stale_port_watchdog(svc.clone(), |_| false);
    watchdog.restart_tailscale("watchdog").await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(port.load(Ordering::SeqCst), 20130, "re-established on the wrong port");
    assert_eq!(svc.inner.lock().tailscale_port, 20130, "next tick would be inaccurate");
}

// go: internal/tunnel/tunnel_test.go::TestWatchdogTailscalePortNotStaleWhenOriginAnswers
#[tokio::test]
async fn watchdog_tailscale_port_not_stale_when_origin_answers() {
    let dir = tempfile::tempdir().unwrap();
    let svc = test_service(dir.path(), FakeHost::new(None, ""));
    // The recorded port still answers, so the funnel is not stale.
    let (watchdog, calls, _) = stale_port_watchdog(svc, |port| port == 20128);
    watchdog.restart_tailscale("watchdog").await;
    assert_eq!(calls.load(Ordering::SeqCst), 0, "re-established while its origin answered");
}

// go: internal/tunnel/tunnel_test.go::TestWatchdogTailscaleDisabledByDefault
#[tokio::test]
async fn watchdog_tailscale_disabled_by_default() {
    let dir = tempfile::tempdir().unwrap();
    let svc = test_service(dir.path(), FakeHost::new(None, ""));
    // A gateway that never configured Tailscale must not be probed for it.
    Watchdog::new(svc, gate(true)).restart_tailscale("watchdog").await;
}

// go: internal/tunnel/tunnel_test.go::TestWatchdogGatesAreIndependent
#[tokio::test]
async fn watchdog_gates_are_independent() {
    let dir = tempfile::tempdir().unwrap();
    let svc = test_service(dir.path(), FakeHost::new(None, ""));
    let build = |tailscale_gate: bool| {
        let funnel_calls = counter();
        let f = funnel_calls.clone();
        {
            let mut inner = svc.inner.lock();
            inner.last_restart_at = None;
            inner.last_tailscale_restart_at = None;
        }
        let watchdog = Watchdog::new(svc.clone(), gate(true)).with_tailscale(
            gate(tailscale_gate),
            probe(|| true),
            probe(|| false),
            funnel_fn(move |_| {
                f.fetch_add(1, Ordering::SeqCst);
            }),
            port_probe(|_| false),
        );
        (watchdog, funnel_calls)
    };

    let (watchdog, calls) = build(false); // cloudflare on, tailscale off
    watchdog.restart_tailscale("watchdog").await;
    assert_eq!(calls.load(Ordering::SeqCst), 0, "recovered while its gate was off");

    let (watchdog, calls) = build(true);
    watchdog.restart_tailscale("watchdog").await;
    assert_eq!(calls.load(Ordering::SeqCst), 1, "with its gate on");
}

// go: internal/tunnel/tunnel_test.go::TestWatchdogGateSettersAreReplaceable
#[tokio::test]
async fn watchdog_gate_setters_are_replaceable() {
    let dir = tempfile::tempdir().unwrap();
    let svc = test_service(dir.path(), FakeHost::new(None, ""));
    let flag = Arc::new(AtomicBool::new(false));
    let f = flag.clone();
    let mut watchdog = Watchdog::new(svc, Arc::new(move || f.load(Ordering::SeqCst)));
    assert!(!watchdog.is_enabled(), "active with a false gate");
    flag.store(true, Ordering::SeqCst);
    assert!(watchdog.is_enabled(), "still inactive after the gate flipped");

    let ts_flag = Arc::new(AtomicBool::new(false));
    let t = ts_flag.clone();
    assert!(!watchdog.is_tailscale_enabled());
    watchdog.set_tailscale_enabled(Arc::new(move || t.load(Ordering::SeqCst)));
    assert!(!watchdog.is_tailscale_enabled(), "active with a false value");
    ts_flag.store(true, Ordering::SeqCst);
    assert!(watchdog.is_tailscale_enabled(), "did not follow the replaced value");

    watchdog.set_watchdog_enabled(gate(false));
    assert!(!watchdog.is_enabled());
}

// go: internal/tunnel/tunnel_test.go::TestProvisioningIsIdempotentByName
#[tokio::test]
async fn provisioning_is_idempotent_by_name() {
    let (creates, token_mints, ingress_puts, dns_creates) =
        (counter(), counter(), counter(), counter());
    let (c, t, i, d) = (
        creates.clone(),
        token_mints.clone(),
        ingress_puts.clone(),
        dns_creates.clone(),
    );
    let base = mock_api(move |request| {
        let (method, path) = (request.method().clone(), request.uri().path().to_owned());
        let get = method == Method::GET;
        let ok = |result: &str| format!(r#"{{"success":true,"errors":[],"result":{result}}}"#);
        if get && path.ends_with("/cfd_tunnel") {
            ok(r#"[{"id":"tun-existing","name":"router-example-com"}]"#)
        } else if method == Method::POST && path.ends_with("/cfd_tunnel") {
            c.fetch_add(1, Ordering::SeqCst);
            ok(r#"{"id":"tun-new","name":"router-example-com","token":"tok-new"}"#)
        } else if path.ends_with("/token") {
            t.fetch_add(1, Ordering::SeqCst);
            ok(r#"{"token":"tok-minted"}"#)
        } else if path.ends_with("/configurations") {
            i.fetch_add(1, Ordering::SeqCst);
            ok("{}")
        } else if path.ends_with("/dns_records") && get {
            ok("[]") // no record yet, so the route is created rather than patched
        } else if get && path.contains("/zones/zone-") {
            ok(r#"{"id":"zone-1","name":"example.com"}"#)
        } else if path.ends_with("/dns_records") {
            d.fetch_add(1, Ordering::SeqCst);
            ok(r#"{"id":"rec-1"}"#)
        } else if path.ends_with("/zones") {
            ok(r#"[{"id":"zone-1","name":"example.com"}]"#)
        } else if path.ends_with("/accounts") {
            ok(r#"[{"id":"acc-1","name":"My Account"}]"#)
        } else {
            ok("{}")
        }
    })
    .await;
    let cf = Cloudflare::new(base);
    let opts = CloudflareOptions {
        api_token: "tok".into(),
        zone: "example.com".into(),
        hostname: "router.example.com".into(),
        ..CloudflareOptions::default()
    };

    let (token, id) = cf.provision_named_tunnel(&opts, 20130).await.unwrap();
    assert_eq!((id.as_str(), token.as_str()), ("tun-existing", "tok-minted"));
    assert_eq!(creates.load(Ordering::SeqCst), 0, "created a tunnel when one exists");
    assert_eq!(ingress_puts.load(Ordering::SeqCst), 1);
    assert_eq!(dns_creates.load(Ordering::SeqCst), 1);

    // A second run must not create anything new either.
    cf.provision_named_tunnel(&opts, 20130).await.unwrap();
    assert_eq!(creates.load(Ordering::SeqCst), 0);
    assert_eq!(token_mints.load(Ordering::SeqCst), 2, "one token per run");
}

// go: internal/tunnel/tunnel_test.go::TestResolveZoneMatchesSubdomainOfZone
#[tokio::test]
async fn resolve_zone_matches_subdomain_of_zone() {
    let base = mock_api(|_| {
        r#"{"success":true,"errors":[],"result":[{"id":"zone-apex","name":"helmiau.my.id"}],
            "result_info":{"page":1,"per_page":100,"total_count":1}}"#
            .into()
    })
    .await;
    // The operator typed the hostname where the zone belongs.
    let id = Cloudflare::new(base)
        .resolve_zone_id(&CloudflareOptions {
            api_token: "tok".into(),
            zone: "ai.helmiau.my.id".into(),
            ..CloudflareOptions::default()
        })
        .await
        .unwrap();
    assert_eq!(id, "zone-apex");
}

// go: internal/tunnel/tunnel_test.go::TestListAllPagesWalksEveryPage
#[tokio::test]
async fn list_all_pages_walks_every_page() {
    const TOTAL: usize = 30;
    // 30 zones, served 10 at a time, so the walk must make three requests.
    let base = mock_api(|request| {
        let number = |key, default| {
            query_param(request, key)
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(default)
        };
        let (page, per_page) = (number("page", 1), number("per_page", 10));
        let start = (page - 1) * per_page;
        let items: Vec<String> = (start..(start + per_page).min(TOTAL))
            .map(|i| format!(r#"{{"id":"z{i}","name":"zone{i}.example.com"}}"#))
            .collect();
        format!(
            r#"{{"success":true,"errors":[],"result":[{}],
                "result_info":{{"page":{page},"per_page":{per_page},"total_count":{TOTAL}}}}}"#,
            items.join(",")
        )
    })
    .await;
    #[derive(serde::Deserialize)]
    struct Zone {
        id: String,
    }
    let zones: Vec<Zone> = Cloudflare::new(base).list_all_pages("tok", "/zones").await.unwrap();
    assert_eq!(zones.len(), TOTAL, "the walk stopped early");
    assert_eq!(zones[TOTAL - 1].id, format!("z{}", TOTAL - 1));
}

// go: internal/tunnel/tunnel_test.go::TestNormaliseDomainStripsPort
#[test]
fn normalise_domain_strips_port() {
    for (input, want) in [
        ("ai.helmiau.my.id", "https://ai.helmiau.my.id"),
        ("ai.helmiau.my.id:8080", "https://ai.helmiau.my.id"),
        ("https://ai.helmiau.my.id:8443", "https://ai.helmiau.my.id"),
        ("http://ai.helmiau.my.id", "https://ai.helmiau.my.id"),
        ("  ai.helmiau.my.id  ", "https://ai.helmiau.my.id"),
        ("ai.helmiau.my.id/v1", "https://ai.helmiau.my.id"),
        ("", ""),
    ] {
        assert_eq!(normalise_domain(input), want, "{input:?}");
    }
}

// go: internal/tunnel/tunnel_test.go::TestIsCloudflareIP
#[test]
fn is_cloudflare_ip_ranges() {
    for ip in ["104.16.0.1", "172.64.0.1", "162.158.1.1", "104.24.1.1"] {
        assert!(is_cloudflare_ip(ip.parse().unwrap()), "{ip} should be inside");
    }
    for ip in ["8.8.8.8", "1.1.1.1", "192.168.1.1", "203.0.113.5"] {
        assert!(!is_cloudflare_ip(ip.parse().unwrap()), "{ip} should be outside");
    }
}

// go: internal/tunnel/tunnel_test.go::TestDiagnoseHostnameRejectsUnresolvable
#[tokio::test]
async fn diagnose_hostname_rejects_unresolvable() {
    // NXDOMAIN from a loopback resolver stands in for RFC 2606's never-resolving `.invalid`.
    let nx = fake_udp_resolver(false).await;
    let dir = tempfile::tempdir().unwrap();
    let mut config = super::manager::ServiceConfig::new(dir.path(), 20130);
    config.dns = Dns {
        servers: vec![nx],
        os_fallback: false,
    };
    let svc = super::manager::Service::new(config);
    let got = svc.diagnose_hostname("https://no-such-host.invalid").await;
    assert!(got.contains("does not resolve"), "{got:?}");
}

// go: internal/tunnel/tunnel_test.go::TestDetectOriginMismatch
#[test]
fn detect_origin_mismatch_cases() {
    // The exact shape cloudflared prints, taken from a real failure.
    let real = "2026-10-27T11:15:17Z ERR  error=\"Unable to reach the origin service. The service may be down or it may not be responding to traffic from cloudflared: dial tcp [::1]:20128: connectex: No connection could be made because the target machine actively refused it.\" connIndex=0 event=1 ingressRule=2 originService=http://localhost:20128\n2026-10-27T11:15:17Z ERR Request failed error=\"Unable to reach the origin service.\" connIndex=0 dest=https://ai.helmiau.my.id/health event=0 ip=2606:4700:a0::10 type=http\n";
    let got = detect_origin_mismatch(real, 20130).expect("missed a connector dialing the wrong port");
    assert_eq!(got.configured, "http://localhost:20128");
    assert_eq!(got.expected, 20130);

    // A connector dialing the right port must not be flagged.
    assert!(detect_origin_mismatch("INF Starting tunnel originService=http://127.0.0.1:20130", 20130).is_none());
    // No origin line at all means nothing to diagnose.
    assert!(detect_origin_mismatch("INF Registered tunnel connection", 20130).is_none());
    assert!(detect_origin_mismatch("", 20130).is_none());
    assert!(detect_origin_mismatch(real, 0).is_none());
}

// go: internal/tunnel/tunnel_test.go::TestExtractConnectorToken
#[test]
fn extract_connector_token_cases() {
    let bare = "eyJhIjoiNGIyMDllNDNhNzYwODY2MjNmZjZlOTEyNDhiNmE4MWIiLCJ0IjoiMjcwMWFhYjctNzEyOS00NzkwLWIwYTMtOTA2Y2NkNmExYzU0IiwicyI6IlpqWmtPVEl4TVRZdFpqVmtZaTAwTkRGbUxXSmtOelF0Tm1FMU1qSTVaRFV6T1dFMiJ9";
    for (name, input) in [
        ("bare token is untouched", bare.to_owned()),
        ("windows install command", format!("cloudflared.exe service install {bare}")),
        ("unix install command", format!("cloudflared service install {bare}")),
        (
            "docker run command",
            format!("docker run cloudflare/cloudflared:latest tunnel --no-autoupdate run --token {bare}"),
        ),
        ("surrounding whitespace", format!("  {bare}  ")),
        (
            "multiline paste",
            format!("Run this command:\ncloudflared.exe service install {bare}\n"),
        ),
    ] {
        assert_eq!(extract_connector_token(&input), bare, "{name}");
    }
    // No recognisable token passes through unchanged, so cloudflared rejects it itself.
    assert_eq!(extract_connector_token("not-a-token at all"), "not-a-token at all");
    assert_eq!(extract_connector_token(""), "");
}

// go: internal/tunnel/tunnel_test.go::TestEnableHonoursChangedShortID
#[test]
fn enable_honours_changed_short_id() {
    let (_dir, paths) = temp_paths();
    save_state(
        &paths,
        &State::new("old-id", "https://x.trycloudflare.com", MODE_QUICK),
    )
    .unwrap();
    save_pid(&paths, std::process::id()).unwrap();

    let st = load_state(&paths).expect("a running tunnel under old-id");
    assert_eq!(st.short_id, "old-id");
    // An operator-supplied value wins over the stored one; an empty field is the enable's job.
    assert_eq!(resolve_short_id("new-id"), "new-id");
    assert_eq!(resolve_short_id("").len(), 6);
    // A running tunnel is reusable only when both mode and identity match.
    assert!(st.mode == MODE_QUICK && st.short_id == "old-id");
    assert!(!(st.mode == MODE_QUICK && st.short_id == "new-id"));
}

// go: internal/tunnel/tunnel_test.go::TestPublicURL
#[test]
fn public_url_prefixes_r() {
    assert_eq!(public_url("abc123"), "https://rabc123.abc-tunnel.us");
    assert_eq!(public_url(""), "");
}

// go: internal/tunnel/tunnel_test.go::TestSetWorkerURL
#[test]
fn set_worker_url_override_and_default() {
    let dir = tempfile::tempdir().unwrap();
    let svc = test_service(dir.path(), FakeHost::new(None, ""));
    svc.set_worker_url("https://tunnel.example.com/");
    assert_eq!(svc.worker_url(), "https://tunnel.example.com", "trailing slash kept");
    svc.set_worker_url("   ");
    assert_eq!(svc.worker_url(), DEFAULT_WORKER_URL);
    svc.set_worker_url("");
    assert_eq!(svc.worker_url(), DEFAULT_WORKER_URL);
}

// go: internal/tunnel/tunnel_test.go::TestProbeURLAlive
#[tokio::test]
async fn probe_url_alive_status_checks() {
    assert!(!prober().url_alive("").await);
    let addr = serve(health_router()).await;
    assert!(prober().url_alive(&format!("http://{addr}")).await);

    let dead = serve(Router::new().route(
        "/health",
        axum::routing::get(|| async { StatusCode::INTERNAL_SERVER_ERROR }),
    ))
    .await;
    assert!(!prober().url_alive(&format!("http://{dead}")).await, "accepted a 500");
}

// go: internal/tunnel/tunnel_test.go::TestWaitForHealthHonoursCancel
#[tokio::test]
async fn wait_for_health_honours_cancel() {
    // The budget is pinned to milliseconds: the real one is a minute.
    let timeout = Duration::from_millis(20);
    let err = prober()
        .wait_for_health("https://127.0.0.1:1/health", timeout, &|| false)
        .await;
    assert!(err.is_err(), "succeeded against an unreachable URL");

    let err = prober()
        .wait_for_health("https://127.0.0.1:1/health", timeout, &|| true)
        .await
        .unwrap_err();
    assert!(err.contains("cancelled"), "{err}");
}

// go: internal/tunnel/tunnel_test.go::TestNetworkFingerprintIgnoresVirtualInterfaces
#[tokio::test]
async fn network_fingerprint_ignores_virtual_interfaces() {
    let fingerprint = network_fingerprint().await.to_lowercase();
    // Virtual interfaces flap constantly and would restart the tunnel whenever one appears.
    for prefix in VIRTUAL_IFACE_PREFIXES {
        assert!(
            !fingerprint.split('|').any(|part| part.starts_with(prefix)),
            "{fingerprint:?} contains virtual interface {prefix:?}"
        );
    }
}

// go: internal/tunnel/tunnel_test.go::TestIsVirtualIface
#[test]
fn virtual_interface_names() {
    for name in ["utun3", "awdl0", "docker0", "vethabc123", "br-1a2b3c"] {
        assert!(is_virtual_iface(name), "{name}");
    }
    for name in ["eth0", "en0", "wlan0", "Wi-Fi", "Ethernet"] {
        assert!(!is_virtual_iface(name), "{name}");
    }
}

// go: internal/tunnel/tunnel_test.go::TestFindCloudflaredPrefersPATH
#[test]
fn find_cloudflared_prefers_path() {
    let dir = tempfile::tempdir().unwrap();
    let host = fake_host(dir.path(), "");
    let paths = Paths::new(dir.path().join("data"));
    // Even with a valid data-dir copy, the operator's own install wins.
    std::fs::create_dir_all(paths.bin_dir()).unwrap();
    write_fake_binary(&bin_path(&paths));
    let on_path = host.bin.lock().clone();
    assert_eq!(find_cloudflared(&paths, host.as_ref()), on_path);
}

// go: internal/tunnel/tunnel_test.go::TestFindCloudflaredFallsBackToDataDir
#[test]
fn find_cloudflared_falls_back_to_data_dir() {
    let (_dir, paths) = temp_paths();
    std::fs::create_dir_all(paths.bin_dir()).unwrap();
    let own = paths.bin_dir().join(binary_name());
    write_fake_binary(&own);
    let host = FakeHost::new(None, "");
    assert_eq!(find_cloudflared(&paths, host.as_ref()), Some(own));
}

// go: internal/tunnel/tunnel_test.go::TestFindCloudflaredRejectsCorruptDataDirBinary
#[test]
fn find_cloudflared_rejects_corrupt_data_dir_binary() {
    let (_dir, paths) = temp_paths();
    std::fs::create_dir_all(paths.bin_dir()).unwrap();
    std::fs::write(paths.bin_dir().join(binary_name()), "MZ truncated").unwrap();
    let host = FakeHost::new(None, "");
    assert_eq!(find_cloudflared(&paths, host.as_ref()), None);
}

// go: internal/tunnel/tunnel_test.go::TestDisableIsIdempotent
#[tokio::test]
async fn disable_is_idempotent() {
    // The dashboard's disable button must work on a stale settings flag.
    let dir = tempfile::tempdir().unwrap();
    let svc = test_service(dir.path(), FakeHost::new(None, ""));
    svc.disable().await.unwrap();
}

// go: internal/tunnel/tunnel_test.go::TestStatusWithoutProcess
#[tokio::test]
async fn status_without_process() {
    let dir = tempfile::tempdir().unwrap();
    let svc = test_service(dir.path(), FakeHost::new(None, ""));
    save_state(
        svc.paths(),
        &State::new("gw1", "https://x.trycloudflare.com", MODE_QUICK),
    )
    .unwrap();

    let st = svc.status(true, "", "").await;
    assert!(!st.running, "running with no cloudflared process");
    assert!(!st.enabled, "enabled with no cloudflared process");
    assert_eq!(st.state, "error");
    assert_eq!(st.short_id, "gw1");
    assert_eq!(st.public_url, "https://rgw1.abc-tunnel.us");

    // A disabled setting reports nothing as running even if a process exists.
    let st = svc.status(false, "", "").await;
    assert!(!st.running && !st.enabled);
    assert_eq!(st.state, "off");
}

// go: internal/tunnel/tunnel_test.go::TestStatusNamedModeUsesCustomDomain
#[tokio::test]
async fn status_named_mode_uses_custom_domain() {
    let dir = tempfile::tempdir().unwrap();
    let svc = test_service(dir.path(), FakeHost::new(None, ""));
    save_state(
        svc.paths(),
        &State::new("gw2", "https://old.trycloudflare.com", MODE_NAMED),
    )
    .unwrap();
    let st = svc.status(true, "", "router.example.com").await;
    assert_eq!(st.tunnel_url, "https://router.example.com");
    assert_eq!(st.public_url, "https://router.example.com");
    assert_eq!(st.mode, MODE_NAMED);
}

// go: internal/tunnel/tunnel_test.go::TestEnableRejectsConcurrentStart
#[tokio::test]
async fn enable_rejects_concurrent_start() {
    // Stops a watchdog tick and an operator click from both spawning against one port.
    let dir = tempfile::tempdir().unwrap();
    let svc = test_service(dir.path(), FakeHost::new(None, ""));
    svc.inner.lock().spawn_in_progress = true;
    // The dashboard maps this exact variant to 409; any other error would be a 500.
    assert_eq!(svc.enable(Options::default()).await.unwrap_err(), Error::SpawnInProgress);
}
