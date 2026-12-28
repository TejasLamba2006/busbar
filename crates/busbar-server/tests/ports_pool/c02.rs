//! Batch of ported Go tests: internal/app lifecycle, wiring and connection limits.

use std::{
    collections::HashMap,
    convert::Infallible,
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use axum::{Router, body::Body, http::header, routing::{get, post}};
use bytes::Bytes;
use busbar_core::config::EnvSource;
use busbar_policy::semanticcache::LookupCtx;
use busbar_server::{AppState, Config, ConnectionLimits, serve_with_limits, try_build_router};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

use crate::common::Env;

fn state_config(dir: &std::path::Path, port: u16) -> Config {
    Config {
        host: "127.0.0.1".into(),
        port,
        data_dir: dir.to_owned(),
        jwt_secret: Some("c02-jwt-secret".into()),
        ..Config::default()
    }
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .expect("probe port")
        .local_addr()
        .expect("probe addr")
        .port()
}

fn ping(state: &AppState) -> bool {
    state
        .db
        .with(|conn| Ok(conn.query_row("SELECT 1", [], |row| row.get::<_, i64>(0)).unwrap()))
        .is_ok_and(|one| one == 1)
}

// go: internal/app/app_test.go::TestAppModule_Validate
#[test]
fn app_module_graph_builds_the_router() {
    let env = Env::new();
    assert!(
        try_build_router(env.state.clone()).is_ok(),
        "the production state must wire into a router"
    );
}

// go: internal/app/app_test.go::TestDatabaseModule
#[test]
fn database_module_opens_a_working_database_and_closes_it_on_drop() {
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::open(state_config(dir.path(), 20131)).expect("database boot");
    assert!(ping(&state), "expected database to be pingable");
    assert!(state.repo.get_settings_raw().is_ok(), "the repo sits on that database");
    drop(state);

    // The last handle closing checkpoints the WAL and removes its sidecar: the OnStop close.
    let path = dir.path().join("closing.sqlite");
    let db = busbar_db::Db::open(&path).expect("open");
    db.with(|conn| {
        conn.execute_batch("CREATE TABLE t(x); INSERT INTO t VALUES (1);").unwrap();
        Ok(())
    })
    .unwrap();
    let wal = path.with_extension("sqlite-wal");
    assert!(wal.exists(), "an open WAL database keeps its -wal file");
    drop(db);
    assert!(!wal.exists(), "dropping the last handle must close the connections");
}

// go: internal/app/app_test.go::TestDatabaseModule_SecondBootAfterAFirstOneWasClosed
#[test]
fn database_second_boot_after_a_first_one_was_closed() {
    let first_dir = tempfile::tempdir().unwrap();
    let first = AppState::open(state_config(first_dir.path(), 20133)).expect("first boot");
    assert!(ping(&first), "first boot is not usable");
    let first_path = first.db.path().to_owned();
    drop(first);

    let second_dir = tempfile::tempdir().unwrap();
    let second = AppState::open(state_config(second_dir.path(), 20133)).expect("second boot");
    assert!(ping(&second), "second boot inherited a closed handle");
    assert_ne!(second.db.path(), first_path, "second boot reused the first handle");
}

// go: internal/app/app_test.go::TestHandlersModule
#[tokio::test]
async fn handlers_module_serves_health() {
    let env = Env::new();
    let res = env.req(axum::http::Method::GET, "/health").no_auth().send().await;
    assert_eq!(res.status, 200, "expected status 200 from /health, got {}", res.trunc());
}

// go: internal/app/app_test.go::TestNewApp_FullLifecycle
#[tokio::test]
async fn full_lifecycle_starts_serves_and_stops() {
    let dir = tempfile::tempdir().unwrap();
    let port = free_port();
    let state = AppState::open(state_config(dir.path(), port)).expect("boot");
    let server = tokio::spawn(busbar_server::serve(state.clone()));

    let client = reqwest::Client::new();
    let url = format!("http://127.0.0.1:{port}/health");
    let mut served = false;
    for _ in 0..100 {
        if let Ok(res) = client.get(&url).send().await {
            assert_eq!(res.status().as_u16(), 200);
            served = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(served, "full app Start never opened the listener");

    state.request_stop();
    let stopped = tokio::time::timeout(Duration::from_secs(10), server)
        .await
        .expect("full app Stop must finish")
        .expect("server task");
    assert!(stopped.is_ok(), "full app Stop failed: {stopped:?}");
}

// go: internal/app/app_test.go::TestProvideTokenSaverConfig_EnvOverrides
#[test]
fn token_saver_pins_from_env_win_over_stored_settings() {
    let env = HashMap::from([
        ("RTK_ENABLED".to_owned(), "false".to_owned()),
        ("CAVEMAN_ENABLED".to_owned(), "true".to_owned()),
        ("PONYTAIL_ENABLED".to_owned(), "true".to_owned()),
        ("ADHD_ENABLED".to_owned(), "true".to_owned()),
    ]);
    let dir = tempfile::tempdir().unwrap();
    let mut config = Config::from_source(&EnvSource::new(|_| None, env), &[]);
    config.data_dir = dir.path().to_owned();
    config.jwt_secret = Some("c02-jwt-secret".into());
    let state = AppState::open(config).expect("boot");

    // What every chat request does with the stored settings before it runs the savers.
    let settings = busbar_db::settings::get_settings(&state.db).expect("settings");
    let saver = &state.chat.token_saver;
    saver.update_from_settings(&busbar_chat::token_saver::saver_settings(&settings));
    state.chat.saver_flags.read().apply(saver);
    assert!(!saver.rtk_enabled(), "expected RTK false");
    assert!(saver.caveman_enabled(), "expected Caveman true");
    assert!(saver.ponytail_enabled(), "expected Ponytail true");
    assert!(saver.adhd_enabled(), "expected ADHD true");
}

// go: internal/app/app_test.go::TestRun_StartFailure
#[tokio::test]
async fn run_returns_the_startup_error() {
    let dir = tempfile::tempdir().unwrap();
    let taken = std::net::TcpListener::bind("127.0.0.1:0").expect("occupy a port");
    let port = taken.local_addr().unwrap().port();
    let state = AppState::open(state_config(dir.path(), port)).expect("boot");
    let result = busbar_server::serve(state).await;
    assert!(result.is_err(), "expected serve to return the startup error");
}

fn write_cache_probe(state: &AppState) {
    state.chat.semantic_cache_enabled.store(true, Ordering::Relaxed);
    state
        .chat
        .semantic_cache
        .store(
            &LookupCtx::default(),
            &json!({"model":"gpt-4o","messages":[{"role":"user","content":"wiring probe"}]}),
            br#"{"ok":true}"#,
            "application/json",
        )
        .expect("store on the engine's cache");
}

async fn cache_entry_total(env: &Env) -> Value {
    let res = env.req(axum::http::Method::GET, "/api/cache/entries").no_auth().send().await;
    assert_eq!(res.status, 200, "GET /api/cache/entries = {}", res.trunc());
    res.json()["pagination"]["total"].clone()
}

// go: internal/app/handlers_wiring_test.go::TestHandlersModule_ProvidesTheEngineChatHandler
#[tokio::test]
async fn engine_routes_are_built_around_the_state_chat_handler() {
    let env = Env::new();
    env.patch_settings(json!({"requireLogin": false}));
    // A second router over the same state is the container handing out the same handler again.
    let again = busbar_server::build_router(env.state.clone());
    assert!(
        Arc::ptr_eq(&env.state.chat.semantic_cache, &env.state.clone().chat.semantic_cache),
        "the state must hand out one chat cache"
    );
    write_cache_probe(&env.state);
    assert_eq!(cache_entry_total(&env).await, 1);
    let res = tower::ServiceExt::oneshot(
        again,
        axum::http::Request::get("/api/cache/entries").body(Body::empty()).unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(res.status().as_u16(), 200);
    let health = env.req(axum::http::Method::GET, "/health").no_auth().send().await;
    assert_eq!(health.status, 200, "GET /health");
}

// go: internal/app/handlers_wiring_test.go::TestProvideRouter_SharesOneChatHandler
#[tokio::test]
async fn router_shares_one_chat_handler() {
    let env = Env::new();
    env.patch_settings(json!({"requireLogin": false}));
    // Built first, so it hydrates from an empty file and its in-memory LRU never sees the write
    // below: the "second handler" the wiring must not produce.
    let control = busbar_chat::ChatState::new(env.db.clone(), env.repo.clone());
    assert!(
        !Arc::ptr_eq(&control.semantic_cache, &env.state.chat.semantic_cache),
        "the control probe shares the engine's cache instance; the test cannot distinguish them"
    );

    write_cache_probe(&env.state);
    assert_eq!(
        control.semantic_cache.store_ref().len(),
        0,
        "a separate instance must not see the engine's write"
    );
    assert_eq!(
        cache_entry_total(&env).await,
        1,
        "the router is mounted on a different chat handler"
    );
}

// go: internal/app/handlers_wiring_test.go::TestAppModule_ResolvesTheEngineChatHandler
#[tokio::test]
async fn production_state_resolves_the_engine_chat_handler() {
    // The state `serve` boots from, not the integration harness: its chat handler is what the
    // router and the auto-ping scheduler share.
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::open(state_config(dir.path(), 20136)).expect("boot");
    busbar_db::settings::patch_settings(
        &state.db,
        json!({"requireLogin": false}).as_object().unwrap(),
    )
    .unwrap();
    write_cache_probe(&state);
    let router = try_build_router(state.clone()).expect("router");
    let res = tower::ServiceExt::oneshot(
        router,
        axum::http::Request::get("/api/cache/entries").body(Body::empty()).unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(res.status().as_u16(), 200);
    let body = axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap();
    let parsed: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        parsed["pagination"]["total"], 1,
        "the production graph resolved a chat handler the router does not share"
    );
}

/// Runs `app` under `limits` on a loopback port until the returned guard is dropped.
struct Served {
    addr: SocketAddr,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    task: tokio::task::JoinHandle<()>,
}

impl Served {
    async fn start(app: Router, limits: ConnectionLimits) -> Served {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let task = tokio::spawn(async move {
            let _ = serve_with_limits(listener, app, limits, async {
                let _ = stopped.await;
            })
            .await;
        });
        Served { addr, stop: Some(stop), task }
    }
}

impl Drop for Served {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        self.task.abort();
    }
}

fn plain_app() -> Router {
    Router::new().route("/ok", get(|| async { "ok" }))
}

const GET_OK: &str = "GET /ok HTTP/1.1\r\nHost: localhost\r\n\r\n";

/// Reads one complete `/ok` reply (head plus the 2 byte body).
async fn read_ok(stream: &mut TcpStream) -> String {
    let mut seen = Vec::new();
    let mut chunk = [0u8; 256];
    while !String::from_utf8_lossy(&seen).contains("\r\n\r\nok") {
        let n = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut chunk))
            .await
            .expect("reply within 5s")
            .expect("read reply");
        assert!(n > 0, "connection closed before a full reply: {:?}", String::from_utf8_lossy(&seen));
        seen.extend_from_slice(&chunk[..n]);
    }
    String::from_utf8_lossy(&seen).into_owned()
}

/// True once the server has closed the connection (EOF or reset) within `within`.
async fn closed_within(stream: &mut TcpStream, within: Duration) -> bool {
    let mut chunk = [0u8; 256];
    tokio::time::timeout(within, async {
        loop {
            match stream.read(&mut chunk).await {
                Ok(0) | Err(_) => return,
                Ok(_) => {}
            }
        }
    })
    .await
    .is_ok()
}

// go: internal/app/server_test.go::TestServer_ConnectionLimitsAreEnforced
#[tokio::test]
async fn connection_limits_are_enforced() {
    let defaults = ConnectionLimits::default();
    assert!(
        defaults.read_header_timeout > Duration::ZERO,
        "ReadHeaderTimeout is 0: a client can hold a connection open by dribbling headers"
    );
    assert!(
        defaults.read_header_timeout <= Duration::from_secs(30),
        "ReadHeaderTimeout = {:?}, want at most 30s for a slow-header guard",
        defaults.read_header_timeout
    );
    assert!(
        defaults.idle_timeout > Duration::ZERO,
        "IdleTimeout is 0: abandoned keep-alive connections are never reaped"
    );
    assert!(
        defaults.idle_timeout >= Duration::from_secs(60),
        "IdleTimeout = {:?}, want at least 1m so dashboard keep-alive survives a normal pause",
        defaults.idle_timeout
    );
    assert!(defaults.max_header_bytes > 0, "MaxHeaderBytes is 0");
    assert!(
        defaults.max_header_bytes <= 4 << 20,
        "MaxHeaderBytes = {}, want at most 4 MiB",
        defaults.max_header_bytes
    );
    // There is no write deadline field at all: a long-lived SSE stream is never cut (see the
    // slow streaming test), which is what the Go WriteTimeout == 0 assertion protects.

    // The values are enforced by the server, scaled down so the test stays quick.
    let limits = ConnectionLimits {
        read_header_timeout: Duration::from_millis(300),
        idle_timeout: Duration::from_millis(1500),
        max_header_bytes: 16 * 1024,
        ..ConnectionLimits::default()
    };
    let served = Served::start(plain_app(), limits).await;

    // A client that connects and never sends a byte is dropped.
    let mut silent = TcpStream::connect(served.addr).await.unwrap();
    assert!(closed_within(&mut silent, Duration::from_secs(5)).await, "a silent socket was kept open");

    // A client that dribbles half a request head is dropped.
    let mut dribbler = TcpStream::connect(served.addr).await.unwrap();
    dribbler.write_all(b"GET /ok HTTP/1.1\r\nHo").await.unwrap();
    assert!(closed_within(&mut dribbler, Duration::from_secs(5)).await, "a stalled head was kept open");

    // A keep-alive connection survives a pause longer than the header limit, then is reaped.
    let mut keepalive = TcpStream::connect(served.addr).await.unwrap();
    keepalive.write_all(GET_OK.as_bytes()).await.unwrap();
    assert!(read_ok(&mut keepalive).await.starts_with("HTTP/1.1 200"));
    for _ in 0..4 {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    keepalive.write_all(GET_OK.as_bytes()).await.unwrap();
    assert!(read_ok(&mut keepalive).await.starts_with("HTTP/1.1 200"));
    assert!(closed_within(&mut keepalive, Duration::from_secs(8)).await, "an idle connection was never reaped");

    // A header block far over the limit never reaches the handler.
    let mut oversize = TcpStream::connect(served.addr).await.unwrap();
    let request = format!("GET /ok HTTP/1.1\r\nHost: localhost\r\nX-Pad: {}\r\n\r\n", "a".repeat(64 * 1024));
    let _ = oversize.write_all(request.as_bytes()).await;
    let mut reply = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), oversize.read_to_end(&mut reply)).await;
    assert!(
        !String::from_utf8_lossy(&reply).contains("200 OK"),
        "an oversized header block was served: {:?}",
        String::from_utf8_lossy(&reply)
    );
}

// go: internal/app/server_stream_test.go::TestServer_SlowStreamingRequestSurvivesTheLimits
#[tokio::test]
async fn slow_streaming_request_survives_the_limits() {
    const HEADER_UPLOAD_PIECE: Duration = Duration::from_millis(100);
    const FIRST_BYTE_DELAY: Duration = Duration::from_millis(100);
    const CHUNK_GAP: Duration = Duration::from_millis(100);
    const CHUNK_COUNT: usize = 6;

    let served_count = Arc::new(AtomicUsize::new(0));
    let counter = served_count.clone();
    let app = Router::new().route(
        "/slow/stream",
        post(move || {
            let counter = counter.clone();
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
                let stream = async_stream::stream! {
                    // A slow provider: silence before the first token.
                    tokio::time::sleep(FIRST_BYTE_DELAY).await;
                    yield Ok::<_, Infallible>(Bytes::from_static(b"data: {\"delta\":\"hal\"}\n\n"));
                    for i in 0..CHUNK_COUNT {
                        tokio::time::sleep(CHUNK_GAP).await;
                        yield Ok(Bytes::from(format!("data: {{\"delta\":\"o-{i}\"}}\n\n")));
                    }
                    yield Ok(Bytes::from_static(b"data: [DONE]\n\n"));
                };
                (
                    [(header::CONTENT_TYPE, "text/event-stream")],
                    Body::from_stream(stream),
                )
            }
        }),
    );
    // The whole exchange (headers 500ms, then 700ms of trickling) outlasts the header limit, so
    // any deadline on the response or on the whole connection would sever it.
    let limits = ConnectionLimits {
        read_header_timeout: Duration::from_millis(1000),
        idle_timeout: Duration::from_millis(3000),
        max_header_bytes: 1 << 20,
        ..ConnectionLimits::default()
    };
    let served = Served::start(app, limits).await;
    let mut conn = TcpStream::connect(served.addr).await.unwrap();
    let (mut read_half, mut write_half) = conn.split();

    let upload = async {
        for part in [
            "POST /slow/stream HTTP/1.1\r\n",
            "Host: localhost\r\n",
            "Content-Type: text/plain\r\n",
            "Content-Length: 2\r\n",
            "\r\n",
        ] {
            tokio::time::sleep(HEADER_UPLOAD_PIECE).await;
            write_half.write_all(part.as_bytes()).await.unwrap();
        }
        write_half.write_all(b"hi").await.unwrap();
    };
    let download = async {
        let mut body = Vec::new();
        let mut buf = [0u8; 256];
        while !String::from_utf8_lossy(&body).contains("[DONE]") {
            let n = tokio::time::timeout(Duration::from_secs(30), read_half.read(&mut buf))
                .await
                .expect("stream stalled")
                .unwrap_or_else(|e| panic!("stream broke after {} bytes: {e}", body.len()));
            assert!(n > 0, "stream ended without [DONE]: {:?}", String::from_utf8_lossy(&body));
            body.extend_from_slice(&buf[..n]);
        }
        String::from_utf8_lossy(&body).into_owned()
    };
    let (_, got) = tokio::join!(upload, download);

    assert_eq!(served_count.load(Ordering::SeqCst), 1, "handler ran more than once");
    assert!(got.contains("200 OK"), "response line missing 200: {:?}", got.lines().next());
    for i in 0..CHUNK_COUNT {
        assert!(got.contains(&format!("o-{i}")), "chunk o-{i} never arrived, the stream was cut: {got:?}");
    }
    assert!(got.contains("[DONE]"), "stream ended without [DONE]: {got:?}");
}

#[tokio::test]
async fn a_stream_that_never_ends_does_not_hold_up_a_stop() {
    let app = Router::new().route(
        "/endless",
        axum::routing::get(|| async {
            Body::from_stream(async_stream::stream! {
                loop {
                    yield Ok::<_, Infallible>(Bytes::from_static(b"data: x\n\n"));
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let limits = ConnectionLimits { drain_timeout: Duration::from_millis(300), ..Default::default() };
    let server = tokio::spawn(busbar_server::serve_with_limits(listener, app, limits, async {
        let _ = stopped.await;
    }));
    let mut client = TcpStream::connect(addr).await.unwrap();
    client.write_all(b"GET /endless HTTP/1.1\r\nHost: x\r\n\r\n").await.unwrap();
    let mut byte = [0u8; 1];
    client.read_exact(&mut byte).await.unwrap();
    stop.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), server).await.expect("the stop hung").unwrap().unwrap();
}
