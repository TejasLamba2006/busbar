//! The reactive auto-ping adapter, ticked for real over a temporary database and loopback quota
//! endpoints. The cache of last readings is process-wide, so the tests take turns.

use std::{
    collections::BTreeMap,
    sync::{
        Mutex as StdMutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use axum::{
    Router,
    extract::State,
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use chrono::TimeZone;
use busbar_chat::{codex_quota_block::clear_codex_quota_block, codexquota::Endpoints};
use serde_json::{Value, json};

use super::*;

static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Clone)]
struct Reply {
    status: u16,
    body: String,
    retry_after: Option<&'static str>,
}

struct Mock {
    url: String,
    hits: AtomicUsize,
    reply: StdMutex<Reply>,
}

impl Mock {
    fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }

    fn set(&self, body: impl Into<String>) {
        self.set_reply(Reply {
            status: 200,
            body: body.into(),
            retry_after: None,
        });
    }

    fn set_reply(&self, reply: Reply) {
        *self.reply.lock().unwrap() = reply;
    }
}

async fn serve(body: impl Into<String>) -> Arc<Mock> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock = Arc::new(Mock {
        url: format!("http://{}", listener.local_addr().unwrap()),
        hits: AtomicUsize::new(0),
        reply: StdMutex::new(Reply {
            status: 200,
            body: body.into(),
            retry_after: None,
        }),
    });
    let app = Router::new().fallback(answer).with_state(mock.clone());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    mock
}

async fn answer(State(mock): State<Arc<Mock>>) -> Response {
    mock.hits.fetch_add(1, Ordering::SeqCst);
    let reply = mock.reply.lock().unwrap().clone();
    let mut response = (
        StatusCode::from_u16(reply.status).unwrap(),
        [(header::CONTENT_TYPE, "application/json")],
        reply.body,
    )
        .into_response();
    if let Some(retry_after) = reply.retry_after {
        response
            .headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from_static(retry_after));
    }
    response
}

/// An address nothing listens on: a transport error.
fn dead_url() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    format!("http://{}", listener.local_addr().unwrap())
}

fn claude_body(reset: &str) -> String {
    json!({"five_hour": {"utilization": 10, "resets_at": reset}}).to_string()
}

fn codex_body(session_reset: Value, weekly: Option<(f64, Value)>) -> String {
    let mut limit = json!({"primary_window": {"used_percent": 10, "reset_at": session_reset}});
    if let Some((used, reset)) = weekly {
        limit["secondary_window"] = json!({"used_percent": used, "reset_at": reset});
    }
    json!({"rate_limit": limit}).to_string()
}

struct StubPing {
    calls: AtomicUsize,
    error: Option<&'static str>,
}

impl StubPing {
    fn ok() -> Self {
        Self {
            calls: AtomicUsize::new(0),
            error: None,
        }
    }

    fn failing(error: &'static str) -> Self {
        Self {
            calls: AtomicUsize::new(0),
            error: Some(error),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl Pinger for StubPing {
    fn ping<'a>(
        &'a self,
        _provider: &'a str,
        _connection_id: &'a str,
    ) -> schedule::BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.error.map_or(Ok(()), |error| Err(error.to_owned()))
        })
    }
}

struct Env {
    _dir: tempfile::TempDir,
    state: AppState,
    deps: ServerReactiveDeps,
    fixed: Arc<StdMutex<Option<DateTime<Utc>>>>,
}

type Tick = (ReactiveState, bool, Option<String>);

impl Env {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::open(crate::Config {
            port: 0,
            data_dir: dir.path().to_owned(),
            jwt_secret: Some("reactive-adapter-test-secret".into()),
            ..crate::Config::default()
        })
        .expect("application state");
        let mut deps = ServerReactiveDeps::new(busbar_api::ApiState::from_ref(&state));
        let fixed = Arc::new(StdMutex::new(None::<DateTime<Utc>>));
        let clock = fixed.clone();
        deps.clock = Arc::new(move || clock.lock().unwrap().unwrap_or_else(Utc::now));
        Self {
            _dir: dir,
            state,
            deps,
            fixed,
        }
    }

    fn claude_at(mut self, url: &str) -> Self {
        self.deps.claude_usage_url = url.to_owned();
        self
    }

    fn codex_at(mut self, url: &str) -> Self {
        self.deps.api_state.chat = self
            .deps
            .api_state
            .chat
            .clone()
            .with_codex_quota_endpoints(Endpoints {
                usage: url.to_owned(),
                ..Endpoints::default()
            });
        self
    }

    fn freeze(&self, at: DateTime<Utc>) {
        *self.fixed.lock().unwrap() = Some(at);
    }

    fn connection(&self, id: &str, provider: &str, auth_type: &str, data: Value) {
        self.state
            .repo
            .create_provider_connection(id, provider, auth_type, id, None, data.as_object().unwrap())
            .unwrap();
    }

    fn oauth(&self, id: &str, provider: &str) {
        self.connection(
            id,
            provider,
            "oauth",
            json!({"accessToken": "tok", "allowPrivateNetworking": true}),
        );
    }

    async fn tick(&self, provider: &str, id: &str, last: ReactiveState, ping: &StubPing) -> Tick {
        let cfg = schedule::Config {
            connections: BTreeMap::from([(id.to_owned(), true)]),
            ..schedule::Config::default()
        };
        self.deps.reactive_tick(provider, id, &cfg, last, ping).await
    }
}

fn seed(key: &str, remaining: f64, reset_at: &str) {
    REACTIVE_OBSERVATIONS
        .lock()
        .unwrap()
        .insert(
            key.to_owned(),
            ReactiveObservation {
                remaining,
                reset_at: reset_at.to_owned(),
                blocking_dead: false,
            },
        );
}

fn cached_reset(key: &str) -> Option<String> {
    REACTIVE_OBSERVATIONS
        .lock()
        .unwrap()
        .get(key)
        .map(|observation| observation.reset_at.clone())
}

fn rfc(time: DateTime<Utc>) -> String {
    time.to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn nanos(time: DateTime<Utc>) -> String {
    time.to_rfc3339_opts(SecondsFormat::AutoSi, true)
}

fn parsed(value: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(value).unwrap().with_timezone(&Utc)
}

/// Rounds down to the minute, the granularity of a normalized reset key.
fn minute(time: DateTime<Utc>) -> DateTime<Utc> {
    Utc.timestamp_opt(time.timestamp() / 60 * 60, 0).unwrap()
}

fn key(value: &str) -> String {
    schedule::normalize_reactive_reset_key(value)
}

// go: internal/handlers/dashboard/usage_reactive_test.go::TestReactiveAdapterSkipsInactiveConnection
#[tokio::test]
async fn reactive_adapter_skips_inactive_connection() {
    let _serial = SERIAL.lock().await;
    // The endpoint counts every request; an inactive row must produce zero.
    let mock = serve(claude_body("2026-01-01T17:00:00Z")).await;
    let env = Env::new().claude_at(&mock.url);
    env.oauth("claude-inactive", "claude");
    // The adapter refuses to ping the row, whatever the settings map says, and never touches the
    // usage endpoint.
    env.state.repo.set_connection_active("claude-inactive", false).unwrap();

    let ping = StubPing::ok();
    let (_, did, error) = env
        .tick("claude", "claude-inactive", ReactiveState::default(), &ping)
        .await;
    assert_eq!(error, None);
    assert!(!did && ping.calls() == 0, "inactive connection pinged: did={did}");
    assert_eq!(mock.hits(), 0, "inactive connection hit the usage endpoint");
}

// go: internal/handlers/dashboard/usage_reactive_test.go::TestReactiveAdapterSkipsNonOAuthConnection
#[tokio::test]
async fn reactive_adapter_skips_non_oauth_connection() {
    let _serial = SERIAL.lock().await;
    let env = Env::new();
    env.connection("claude-key", "claude", "apikey", json!({"apiKey": "sk-1"}));

    let ping = StubPing::ok();
    let (_, did, error) = env
        .tick("claude", "claude-key", ReactiveState::default(), &ping)
        .await;
    assert_eq!(error, None);
    assert!(!did && ping.calls() == 0, "non-oauth connection pinged: did={did}");
}

// go: internal/handlers/dashboard/usage_reactive_test.go::TestReactiveAdapterClaudeRefreshAheadAndCooldown
#[tokio::test]
async fn reactive_adapter_claude_refresh_ahead() {
    let _serial = SERIAL.lock().await;
    // The cached deadline is far in the future, so the refresh-ahead gate keeps the second tick
    // from refetching.
    let far = rfc(Utc::now() + chrono::Duration::hours(2));
    let mock = serve(claude_body(&far)).await;
    let env = Env::new().claude_at(&mock.url);
    env.oauth("claude-ahead", "claude");
    let ping = StubPing::ok();

    // First tick: no cached deadline, so the window is read (one hit).
    let (_, _, error) = env
        .tick("claude", "claude-ahead", ReactiveState::default(), &ping)
        .await;
    assert_eq!(error, None, "tick 1");
    assert_eq!(mock.hits(), 1, "first tick hits");

    // Second tick: far from the cached deadline, so the cached window is reused: no new hit.
    let (_, _, error) = env
        .tick("claude", "claude-ahead", ReactiveState::default(), &ping)
        .await;
    assert_eq!(error, None, "tick 2");
    assert_eq!(mock.hits(), 1, "refresh-ahead gate failed");
}

/// An oauth connection bound to a pool of `kind` whose address is `pool_url`.
fn pooled(env: &Env, id: &str, provider: &str, kind: &str, pool_url: &str) {
    let pool = json!({"name": "egress-pool", "proxyUrl": pool_url, "type": kind});
    let pool_id = env.state.repo.insert_proxy_pool(pool.as_object().unwrap()).unwrap();
    env.connection(
        id,
        provider,
        "oauth",
        json!({"accessToken": "tok", "allowPrivateNetworking": true, "proxyPoolId": pool_id}),
    );
}

// The window read of a connection bound to an edge relay leaves through the relay: the usage host
// does not resolve, so a read that went out directly would fail.
#[tokio::test]
async fn reactive_adapter_reads_the_window_through_an_edge_relay() {
    let _serial = SERIAL.lock().await;
    let relay = serve(claude_body(&rfc(Utc::now() + chrono::Duration::hours(2)))).await;
    let env = Env::new().claude_at("http://claude-usage.invalid/api/oauth/usage");
    pooled(&env, "claude-relay", "claude", "vercel", &relay.url);
    let (_, _, error) = env
        .tick("claude", "claude-relay", ReactiveState::default(), &StubPing::ok())
        .await;
    assert_eq!(error, None);
    assert_eq!(relay.hits(), 1, "the read must go through the relay");
}

// The same read on a connection bound to a CONNECT/HTTP proxy leaves through that proxy.
#[tokio::test]
async fn reactive_adapter_reads_the_window_through_a_proxy_pool() {
    let _serial = SERIAL.lock().await;
    let proxy = serve(claude_body(&rfc(Utc::now() + chrono::Duration::hours(2)))).await;
    let env = Env::new().claude_at("http://claude-usage.invalid/api/oauth/usage");
    pooled(&env, "claude-proxy", "claude", "http", &proxy.url);
    let (_, _, error) = env
        .tick("claude", "claude-proxy", ReactiveState::default(), &StubPing::ok())
        .await;
    assert_eq!(error, None);
    assert_eq!(proxy.hits(), 1, "the read must go through the proxy");
}

// go: internal/handlers/dashboard/usage_reactive_test.go::TestReactiveAdapterUsageFailureCooldown
#[tokio::test]
async fn reactive_adapter_usage_failure_cooldown() {
    let _serial = SERIAL.lock().await;
    // A dead endpoint is a transport error, which the adapter treats as a connection failure.
    let env = Env::new().claude_at(&dead_url());
    env.oauth("claude-usage-down", "claude");

    let ping = StubPing::ok();
    let (state, did, error) = env
        .tick("claude", "claude-usage-down", ReactiveState::default(), &ping)
        .await;
    assert!(error.is_some(), "want usage failure error");
    assert!(!did, "pinged despite usage failure");
    assert!(!state.failed_at.is_empty(), "usage failure did not set the cooldown marker");
}

// go: internal/handlers/dashboard/usage_reactive_test.go::TestReactiveAdapterClaudeWeeklyDoesNotBlock
#[tokio::test]
async fn reactive_adapter_claude_weekly_does_not_block() {
    let _serial = SERIAL.lock().await;
    let due = rfc(Utc::now() - chrono::Duration::minutes(1));
    let mock = serve(
        json!({
            "five_hour": {"utilization": 10, "resets_at": due},
            "seven_day": {"utilization": 100, "resets_at": due},
        })
        .to_string(),
    )
    .await;
    let env = Env::new().claude_at(&mock.url);
    env.oauth("claude-weekly", "claude");

    // Seed the cache with a no-op ping; the due tick must then still ping though the weekly
    // window is spent.
    let noop = StubPing::ok();
    let (_, _, error) = env
        .tick("claude", "claude-weekly", ReactiveState::default(), &noop)
        .await;
    assert_eq!(error, None, "seed tick");
    let ping = StubPing::ok();
    let (_, did, error) = env
        .tick("claude", "claude-weekly", ReactiveState::default(), &ping)
        .await;
    assert_eq!(error, None, "due tick");
    assert!(did && ping.calls() == 1, "spent weekly blocked the session ping: did={did}");
}

// go: internal/handlers/dashboard/usage_reactive_test.go::TestReactiveAdapterCodexFirstObservationThenSlide
#[tokio::test]
async fn reactive_adapter_codex_first_observation_then_slide() {
    let _serial = SERIAL.lock().await;
    // The cached deadline is far in the future, so the first read seeds it.
    let seed_reset = (Utc::now() + chrono::Duration::hours(3)).timestamp();
    let body = |reset: i64| codex_body(json!(reset), Some((10.0, json!(reset))));
    let mock = serve(body(seed_reset)).await;
    let env = Env::new().codex_at(&mock.url);
    env.oauth("codex-slide", "codex");
    clear_codex_quota_block("codex-slide");
    let ping = StubPing::ok();

    // First tick: exactly one quota read, zero pings (cache-only).
    let (_, did, error) = env
        .tick("codex", "codex-slide", ReactiveState::default(), &ping)
        .await;
    assert_eq!(error, None, "tick 1");
    assert!(!did, "first observation pinged");
    assert_eq!(mock.hits(), 1, "first tick reads");
    assert_eq!(ping.calls(), 0, "first tick pings");

    // The 30s minimum refresh interval would serve the cached window; drop it so the next tick
    // performs a real read. The deadline slides 60s (over the 30s drift) but only 1m elapsed:
    // the 10m minimum interval blocks the ping.
    clear_codex_quota_block("codex-slide");
    let slide = (Utc::now() + chrono::Duration::hours(3) + chrono::Duration::minutes(1)).timestamp();
    mock.set(body(slide));
    let recent = ReactiveState {
        last_ping_at: nanos(Utc::now()),
        ..ReactiveState::default()
    };
    let (_, _, error) = env.tick("codex", "codex-slide", recent, &ping).await;
    assert_eq!(error, None, "tick 2");
    assert_eq!(ping.calls(), 0, "ping inside 10m interval");

    // A pinged marker 11m ago plus a fresh slide: the ping fires.
    clear_codex_quota_block("codex-slide");
    let slide2 = (Utc::now() + chrono::Duration::hours(5)).timestamp();
    mock.set(body(slide2));
    let state = ReactiveState {
        last_ping_at: nanos(Utc::now() - chrono::Duration::minutes(11)),
        last_reset_at: rfc(Utc::now() + chrono::Duration::hours(3)),
        ..ReactiveState::default()
    };
    let (_, did, error) = env.tick("codex", "codex-slide", state, &ping).await;
    assert_eq!(error, None, "tick 3");
    assert!(did && ping.calls() == 1, "slide after interval: did={did} pings={}", ping.calls());
}

// go: internal/handlers/dashboard/usage_reactive_test.go::TestReactiveAdapterKeepsPeerBaselinesAndPrunesRemoved
#[tokio::test]
async fn reactive_adapter_keeps_peer_baselines_and_prunes_removed() {
    let _serial = SERIAL.lock().await;
    let seed_reset = (Utc::now() + chrono::Duration::hours(3)).timestamp();
    let mock = serve(codex_body(json!(seed_reset), Some((10.0, json!(seed_reset))))).await;
    let env = Env::new().codex_at(&mock.url);
    env.oauth("codex-peer-1", "codex");
    env.oauth("codex-peer-2", "codex");
    for id in ["codex-peer-1", "codex-peer-2"] {
        clear_codex_quota_block(id);
        REACTIVE_OBSERVATIONS.lock().unwrap().remove(&format!("codex:{id}"));
    }
    let ping = StubPing::ok();

    // The first tick of each connection seeds its own baseline.
    for id in ["codex-peer-1", "codex-peer-2"] {
        let (_, _, error) = env.tick("codex", id, ReactiveState::default(), &ping).await;
        assert_eq!(error, None, "tick {id}");
    }
    assert!(
        cached_reset("codex:codex-peer-1").is_some() && cached_reset("codex:codex-peer-2").is_some(),
        "peer baseline lost"
    );

    // A pass with only codex-peer-1 enabled prunes codex-peer-2's entry.
    env.deps
        .prune_reactive_observations(&HashSet::from(["codex:codex-peer-1".to_owned()]));
    assert!(cached_reset("codex:codex-peer-1").is_some(), "the kept baseline was pruned");
    assert!(cached_reset("codex:codex-peer-2").is_none(), "the removed baseline survived");
}

// go: internal/handlers/dashboard/usage_reactive_test.go::TestReactiveAdapterClaudeCatchUpSurvivesFailedPing
#[tokio::test]
async fn reactive_adapter_claude_catch_up_survives_failed_ping() {
    let _serial = SERIAL.lock().await;
    let now = Utc::now();
    let a = rfc(now - chrono::Duration::minutes(1)); // due, unpinged
    let b = rfc(now + chrono::Duration::hours(2)); // the window usage reports
    let mock = serve(claude_body(&b)).await;
    let env = Env::new().claude_at(&mock.url);
    env.oauth("claude-catchup-fail", "claude");
    let cache_key = "claude:claude-catchup-fail";

    // Tick 1: the cache holds the due A and usage reports B. The catch-up pings A and fails: A
    // stays the pending deadline, and the cache keeps it.
    seed(cache_key, 10.0, &a);
    let failing = StubPing::failing("ping boom");
    let (got, did, error) = env
        .tick("claude", "claude-catchup-fail", ReactiveState::default(), &failing)
        .await;
    assert!(error.is_some(), "want ping error");
    assert!(!did, "failed ping reported success");
    assert_eq!(got.last_reset_at, "", "failed ping must not consume the deadline");
    assert!(!got.failed_at.is_empty(), "failed ping did not set the cooldown marker");
    assert_eq!(
        cached_reset(cache_key).as_deref(),
        Some(a.as_str()),
        "failed ping must keep the pending deadline cached"
    );
    let reads_after_failure = mock.hits();

    // Tick 2: inside the cooldown, nothing happens and the endpoint is not read.
    let ping = StubPing::ok();
    let (_, did, error) = env
        .tick("claude", "claude-catchup-fail", got.clone(), &ping)
        .await;
    assert_eq!(error, None, "tick 2");
    assert!(!did && ping.calls() == 0, "pinged inside the cooldown: did={did}");
    assert_eq!(mock.hits(), reads_after_failure, "a cooling-down tick must not reach the usage endpoint");

    // Tick 3: cooldown over. The cache holds B (not due) but the marker still says A, so the
    // pending A catches up; success marks A and caches B.
    let mut cooled = got;
    cooled.failed_at = nanos(now - chrono::Duration::minutes(20));
    let (ok, did, error) = env.tick("claude", "claude-catchup-fail", cooled, &ping).await;
    assert_eq!(error, None, "tick 3");
    assert!(did && ping.calls() == 1, "catch-up after cooldown: did={did}");
    assert_eq!(ok.last_reset_at, a, "success must mark the caught-up deadline");
    assert_eq!(ok.failed_at, "", "success must clear the failure marker");
    assert_eq!(
        cached_reset(cache_key).as_deref(),
        Some(b.as_str()),
        "success must cache the fresh deadline"
    );
    assert!(!ok.last_ping_at.is_empty(), "success must stamp last_ping_at");
}

// go: internal/handlers/dashboard/usage_reactive_test.go::TestReactiveAdapterClaudeRetryAfterBoundary
#[tokio::test]
async fn reactive_adapter_claude_retry_after_boundary() {
    let _serial = SERIAL.lock().await;
    let mock = serve("").await;
    mock.set_reply(Reply {
        status: 429,
        body: String::new(),
        retry_after: Some("3600"),
    });
    let env = Env::new().claude_at(&mock.url);
    env.oauth("claude-retry-after", "claude");
    // A due baseline lets the refresh-ahead gate read on the first tick.
    seed(
        "claude:claude-retry-after",
        10.0,
        &rfc(Utc::now() - chrono::Duration::minutes(1)),
    );
    let ping = StubPing::ok();

    let (mut state, _, error) = env
        .tick("claude", "claude-retry-after", ReactiveState::default(), &ping)
        .await;
    assert!(error.is_some(), "want rate-limit error");
    let cooldown = parsed(&state.failed_at) - Utc::now();
    assert!(
        cooldown >= chrono::Duration::minutes(55),
        "Retry-After not honoured: cooldown={cooldown}"
    );

    // One second before the boundary the cooldown has not elapsed, so no request is made.
    let hits_before = mock.hits();
    state.failed_at = nanos(Utc::now() + chrono::Duration::seconds(1));
    let (_, did, error) = env
        .tick("claude", "claude-retry-after", state.clone(), &ping)
        .await;
    assert_eq!(error, None, "tick before boundary");
    assert!(!did, "retried before the Retry-After boundary");
    assert_eq!(mock.hits(), hits_before, "a cooling-down tick must not reach the usage endpoint");

    // Just past the boundary the tick is allowed through (and 429s again).
    state.failed_at = nanos(Utc::now() - chrono::Duration::milliseconds(1));
    let (_, _, error) = env.tick("claude", "claude-retry-after", state, &ping).await;
    assert!(error.is_some(), "expected the endpoint to be reached at the boundary");
    assert_ne!(mock.hits(), hits_before, "boundary tick did not reach the usage endpoint");
}

// go: internal/handlers/dashboard/usage_reactive_test.go::TestParseRetryAfter
#[test]
fn parse_retry_after_rejects_garbage_and_caps_overflow() {
    let now = Utc::now();
    let past_date = (now - chrono::Duration::hours(1))
        .format("%a, %d %b %Y %H:%M:%S GMT")
        .to_string();
    for (name, input, want) in [
        ("empty", "", Duration::ZERO),
        ("garbage", "soon", Duration::ZERO),
        ("negative", "-5", Duration::ZERO),
        ("seconds", "120", Duration::from_secs(120)),
        ("overflow", "999999999999", Duration::from_secs(24 * 60 * 60)),
        ("past date", past_date.as_str(), Duration::ZERO),
    ] {
        assert_eq!(parse_retry_after(input, now), want, "{name}: {input:?}");
    }
}

// go: internal/handlers/dashboard/usage_reactive_test.go::TestReactiveAdapterCodexDistinctMinuteHeldUntilIntervalBoundary
#[tokio::test]
async fn reactive_adapter_codex_distinct_minute_held_until_interval_boundary() {
    let _serial = SERIAL.lock().await;
    // The cached deadline is a full minute below the reading, so the slide is on a distinct
    // normalized minute and clears the 30s drift threshold.
    let cached = rfc(minute(Utc::now() + chrono::Duration::hours(2)));
    let reset_at = rfc(Utc::now() + chrono::Duration::hours(2) + chrono::Duration::minutes(1));
    let mock = serve(codex_body(json!(reset_at), Some((10.0, json!(reset_at))))).await;
    let env = Env::new().codex_at(&mock.url);
    env.oauth("codex-boundary", "codex");
    let seed_cache = || {
        seed("codex:codex-boundary", 90.0, &cached);
        clear_codex_quota_block("codex-boundary");
    };
    let ping = StubPing::ok();
    let mut state = ReactiveState {
        last_ping_at: nanos(Utc::now() - chrono::Duration::minutes(10) + chrono::Duration::seconds(1)),
        last_reset_at: cached.clone(),
        ..ReactiveState::default()
    };

    // One second before the 10m boundary: the slide is a new window, but the minimum interval
    // still holds the ping.
    seed_cache();
    let (_, did, error) = env.tick("codex", "codex-boundary", state.clone(), &ping).await;
    assert_eq!(error, None, "tick before boundary");
    assert!(!did && ping.calls() == 0, "pinged before the 10m boundary: did={did}");

    // At the boundary: the same distinct-minute slide is eligible and pings.
    seed_cache();
    state.last_ping_at = nanos(Utc::now() - chrono::Duration::minutes(10));
    let (got, did, error) = env.tick("codex", "codex-boundary", state, &ping).await;
    assert_eq!(error, None, "tick at boundary");
    assert!(did && ping.calls() == 1, "ping at the 10m boundary: did={did}");
    assert_eq!(got.last_reset_at, reset_at, "boundary ping must mark the fresh deadline");
}

// go: internal/handlers/dashboard/usage_reactive_test.go::TestReactiveAdapterCodexWeeklyExhaustionBlocks
#[tokio::test]
async fn reactive_adapter_codex_weekly_exhaustion_blocks() {
    let _serial = SERIAL.lock().await;
    let now = Utc::now();
    let cached = rfc(minute(now - chrono::Duration::hours(2)));
    let reset_at = rfc(now - chrono::Duration::seconds(30));
    // The weekly window is the only variable: present-and-spent, present-and-healthy, or absent.
    for (name, weekly, want_pinged) in [
        ("exhausted weekly blocks", Some(100.0), false),
        ("healthy weekly permits", Some(10.0), true),
        ("missing weekly permits", None, true),
    ] {
        let id = format!("codex-weekly-{}", name.replace(' ', "-"));
        let mock = serve(codex_body(
            json!(reset_at),
            weekly.map(|used| (used, json!(reset_at))),
        ))
        .await;
        let env = Env::new().codex_at(&mock.url);
        env.oauth(&id, "codex");
        clear_codex_quota_block(&id);
        seed(&format!("codex:{id}"), 90.0, &cached);
        let ping = StubPing::ok();
        // The 10m interval has elapsed and the deadline slid by 2h: only the weekly window can
        // hold this ping back.
        let state = ReactiveState {
            last_ping_at: nanos(now - chrono::Duration::minutes(11)),
            last_reset_at: cached.clone(),
            ..ReactiveState::default()
        };
        let (_, did, error) = env.tick("codex", &id, state, &ping).await;
        assert_eq!(error, None, "{name}");
        assert!(
            did == want_pinged && (ping.calls() == 1) == want_pinged,
            "{name}: did={did} pings={} want {want_pinged}",
            ping.calls()
        );
    }
}

fn at(hour: u32, minute: u32, second: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 1, 1, hour, minute, second).unwrap()
}

// go: internal/handlers/dashboard/usage_credentials_test.go::TestClaudeAutoPingCatchup_MissedTickCatchupTable
#[tokio::test]
async fn claude_auto_ping_catchup_missed_tick_table() {
    let _serial = SERIAL.lock().await;
    struct Row {
        name: &'static str,
        cached_reset: &'static str,
        last_pinged_key: &'static str,
        newly_observed: &'static str,
        tick: DateTime<Utc>,
        want_ping: bool,
        want_reset_at: &'static str,
        want_reset_key: &'static str,
    }
    let rows = [
        Row {
            name: "catches Claude reset when tick is 10 seconds late",
            cached_reset: "2026-01-01T12:00:00.000Z",
            last_pinged_key: "",
            newly_observed: "2026-01-01T17:00:00.000Z",
            tick: at(12, 0, 10),
            want_ping: true,
            want_reset_at: "2026-01-01T12:00:00.000Z",
            want_reset_key: "2026-01-01T12:00:00Z",
        },
        Row {
            name: "catches Claude reset when tick is 30 seconds late",
            cached_reset: "2026-01-01T12:00:00.000Z",
            last_pinged_key: "",
            newly_observed: "2026-01-01T17:00:00.000Z",
            tick: at(12, 0, 30),
            want_ping: true,
            want_reset_at: "2026-01-01T12:00:00.000Z",
            want_reset_key: "2026-01-01T12:00:00Z",
        },
        Row {
            name: "catches Claude reset when tick is 54 seconds late",
            cached_reset: "2026-01-01T12:00:00.000Z",
            last_pinged_key: "",
            newly_observed: "2026-01-01T17:00:00.000Z",
            tick: at(12, 0, 54),
            want_ping: true,
            want_reset_at: "2026-01-01T12:00:00.000Z",
            want_reset_key: "2026-01-01T12:00:00Z",
        },
        Row {
            name: "does not catch up if already pinged for that deadline",
            cached_reset: "2026-01-01T12:00:00.000Z",
            last_pinged_key: "2026-01-01T12:00:00Z",
            newly_observed: "2026-01-01T17:00:00.000Z",
            tick: at(12, 0, 30),
            want_ping: false,
            want_reset_at: "",
            want_reset_key: "",
        },
        Row {
            name: "does not ping if deadline not yet due",
            cached_reset: "2026-01-01T12:00:00.000Z",
            last_pinged_key: "",
            newly_observed: "2026-01-01T12:00:00.000Z",
            tick: at(11, 59, 50),
            want_ping: false,
            want_reset_at: "",
            want_reset_key: "",
        },
    ];
    for (index, row) in rows.iter().enumerate() {
        let id = format!("claude-catchup-table-{index}");
        let cache_key = format!("claude:{id}");
        let mock = serve(claude_body(row.newly_observed)).await;
        let env = Env::new().claude_at(&mock.url);
        env.oauth(&id, "claude");
        env.freeze(row.tick);
        seed(&cache_key, 10.0, row.cached_reset);
        let ping = StubPing::ok();
        let last = ReactiveState {
            last_reset_at: row.last_pinged_key.to_owned(),
            ..ReactiveState::default()
        };

        let (state, did, error) = env.tick("claude", &id, last, &ping).await;
        assert_eq!(error, None, "{}", row.name);
        assert_eq!(did, row.want_ping, "{}: should ping", row.name);
        if !row.want_ping {
            assert_eq!(ping.calls(), 0, "{}", row.name);
            continue;
        }
        assert_eq!(state.last_reset_at, row.want_reset_at, "{}: effective reset", row.name);
        assert_eq!(key(&state.last_reset_at), row.want_reset_key, "{}: effective key", row.name);
        // The caught-up deadline is not the one the fresh reading reports.
        assert_ne!(key(&state.last_reset_at), key(row.newly_observed), "{}: catching up", row.name);
        // A successful ping leaves the newly observed reset in the cache for the next cycle.
        assert_eq!(
            key(&cached_reset(&cache_key).unwrap()),
            key(row.newly_observed),
            "{}: after success the cache holds the newly observed reset",
            row.name
        );
    }
}

// go: internal/handlers/dashboard/usage_credentials_test.go::TestClaudeAutoPingCatchup_RetainsNewlyObservedResetForNextCycle
#[tokio::test]
async fn claude_auto_ping_catchup_retains_newly_observed_reset_for_next_cycle() {
    let _serial = SERIAL.lock().await;
    let id = "claude-catchup-cycle";
    let cache_key = "claude:claude-catchup-cycle";
    let mock = serve("").await;
    let env = Env::new().claude_at(&mock.url);
    env.oauth(id, "claude");
    REACTIVE_OBSERVATIONS.lock().unwrap().remove(cache_key);
    let ping = StubPing::ok();

    // Tick 1: observed 12:00 reset deadline before the lead window.
    mock.set(claude_body("2026-01-01T12:00:00.000Z"));
    env.freeze(at(11, 59, 10));
    let (_, did, error) = env.tick("claude", id, ReactiveState::default(), &ping).await;
    assert_eq!(error, None, "tick 1");
    assert!(!did, "tick 1 should not ping before the 5s lead window");

    // Tick 2 (60s later): 12:00:10. The next usage poll reports 17:00:00.
    mock.set(claude_body("2026-01-01T17:00:00.000Z"));
    env.freeze(at(12, 0, 10));
    let (marked, did, error) = env.tick("claude", id, ReactiveState::default(), &ping).await;
    assert_eq!(error, None, "tick 2");
    assert!(did, "tick 2 must catch up the missed 12:00 deadline");
    assert_eq!(key(&marked.last_reset_at), "2026-01-01T12:00:00Z", "the caught-up deadline is 12:00");
    assert_ne!(key(&marked.last_reset_at), "2026-01-01T17:00:00Z", "catching up, not marking the next cycle");
    // 12:00 is marked pinged; 17:00 is retained in the cache for the next cycle.
    assert_eq!(key(&cached_reset(cache_key).unwrap()), "2026-01-01T17:00:00Z", "17:00 retained for next cycle");

    // Tick 3: 12:01:10, inside the same cycle: no duplicate ping.
    env.freeze(at(12, 1, 10));
    let calls = ping.calls();
    let (_, did, error) = env.tick("claude", id, marked.clone(), &ping).await;
    assert_eq!(error, None, "tick 3");
    assert!(!did && ping.calls() == calls, "tick 3 must not ping a duplicate in the same cycle");

    // Tick 4: 17:00:30, the next cycle arrived and the tick is 30s late: catch up 17:00.
    mock.set(claude_body("2026-01-01T22:00:00.000Z"));
    env.freeze(at(17, 0, 30));
    let (next, did, error) = env.tick("claude", id, marked, &ping).await;
    assert_eq!(error, None, "tick 4");
    assert!(did, "tick 4 must ping the next cycle (17:00)");
    assert_eq!(key(&next.last_reset_at), "2026-01-01T17:00:00Z", "tick 4 effective reset");
}

// go: internal/handlers/dashboard/usage_credentials_test.go::TestClaudeAutoPingCatchup_FailureRetainsDeadlineAndRespectsCooldown
#[tokio::test]
async fn claude_auto_ping_catchup_failure_retains_deadline_and_respects_cooldown() {
    let _serial = SERIAL.lock().await;
    let id = "claude-catchup-failure";
    let cache_key = "claude:claude-catchup-failure";
    let mock = serve(claude_body("2026-01-01T17:00:00.000Z")).await;
    let env = Env::new().claude_at(&mock.url);
    env.oauth(id, "claude");
    seed(cache_key, 10.0, "2026-01-01T12:00:00.000Z");

    let failing = StubPing::failing("HTTP 500");
    env.freeze(at(12, 0, 30));
    let (failed, did, error) = env.tick("claude", id, ReactiveState::default(), &failing).await;
    assert!(!did && error.is_some(), "plan 1 should ping, catching up, and fail");
    assert_eq!(failing.calls(), 1, "plan 1 should ping catching up");

    // The deadline must remain in the cache.
    assert_eq!(
        cached_reset(cache_key).as_deref(),
        Some("2026-01-01T12:00:00.000Z"),
        "after failure the 12:00 deadline is retained"
    );

    // A tick 1 minute later (during the cooldown) must not ping.
    let ping = StubPing::ok();
    env.freeze(at(12, 1, 30));
    let (_, did, error) = env.tick("claude", id, failed.clone(), &ping).await;
    assert_eq!(error, None, "tick during the cooldown");
    assert!(!did && ping.calls() == 0, "must skip during failure cooldown");

    // A tick 16 minutes later (after the 15 minute cooldown) retries the missed deadline.
    env.freeze(at(12, 16, 0));
    let (retried, did, error) = env.tick("claude", id, failed, &ping).await;
    assert_eq!(error, None, "tick after the cooldown");
    assert!(did && ping.calls() == 1, "after cooldown expired, must retry the missed deadline");
    assert_eq!(retried.last_reset_at, "2026-01-01T12:00:00.000Z", "retry targets the 12:00 deadline");

    // A successful retry clears the cooldown and moves the cache to the newly observed reset.
    assert_eq!(key(&cached_reset(cache_key).unwrap()), "2026-01-01T17:00:00Z", "after a successful retry the cache holds 17:00");
    assert_eq!(retried.failed_at, "", "the failure marker must be cleared after success");
}
