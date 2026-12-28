//! Go `proxy_pool_walk_test.go`.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use busbar_chat::conn_data::ConnectionData;
use busbar_chat::egress::{Route, resolve_egress_with};
use busbar_chat::proxy_pool::{
    ProxyWalk, proxy_cooling_down, proxy_egress_is_dead, reset_pool_rotation_cursor,
    select_proxy_url,
};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::common::{Fixture, Reply, call, chat, fixture, spawn_mock};
use crate::{insert_pool, insert_pool_urls, serial, serial_async};

/// A connection bound to a pool of the given URLs, the shape a hundred-proxy pool has.
fn walk_fixture(pool_id: &str, urls: &[&str]) -> Fixture {
    let f = fixture();
    insert_pool_urls(&f, pool_id, "pool", "socks5", urls);
    f
}

/// Resolves the pool's proxy under `walk`, as one attempt of a turn does.
fn resolve(f: &Fixture, pool_id: &str, walk: &ProxyWalk) -> Option<String> {
    let data = ConnectionData {
        proxy_pool_id: pool_id.into(),
        ..ConnectionData::default()
    };
    match resolve_egress_with(&f.repo, &data, "", Some(walk)).expect("resolve").route {
        Route::Proxy { url, .. } => Some(url),
        _ => None,
    }
}

// go: internal/handlers/chat/proxy_pool_walk_test.go::TestResolveWalksPastARefusedProxy
#[test]
fn resolve_walks_past_a_refused_proxy() {
    let f = walk_fixture(
        "walk-pool-1",
        &["socks5://u:p@10.0.0.1:1080", "socks5://u:p@10.0.0.2:1080", "socks5://u:p@10.0.0.3:1080"],
    );
    let walk = ProxyWalk::default();
    let first = resolve(&f, "walk-pool-1", &walk).expect("first resolve dialled directly, want a proxy");
    walk.refuse_current();
    let second = resolve(&f, "walk-pool-1", &walk).expect("second resolve");
    // Which URL comes first is not fixed; what matters is that the refused one is not handed back.
    assert_ne!(second, first, "after one refusal the resolver dialled {second:?} again");
}

// go: internal/handlers/chat/proxy_pool_walk_test.go::TestResolveReportsExhaustionWhenEveryProxyIsRefused
#[test]
fn resolve_reports_exhaustion_when_every_proxy_is_refused() {
    let urls = ["socks5://u:p@10.0.0.1:1080", "socks5://u:p@10.0.0.2:1080"];
    let f = walk_fixture("walk-pool-2", &urls);
    let walk = ProxyWalk::default();
    for _ in urls {
        resolve(&f, "walk-pool-2", &walk).expect("resolve");
        walk.refuse_current();
    }
    let pool = f.repo.get_proxy_pool("walk-pool-2").expect("read pool").expect("pool");
    assert_eq!(
        select_proxy_url("", &pool, &walk.refused_for("walk-pool-2"), false),
        "",
        "nothing is left to offer once every proxy is spent"
    );
}

// go: internal/handlers/chat/proxy_pool_walk_test.go::TestResolveWithoutRefusalsIsPlainRotation
#[test]
fn resolve_without_refusals_is_plain_rotation() {
    let urls = ["socks5://u:p@10.0.0.1:1080", "socks5://u:p@10.0.0.2:1080"];
    let f = walk_fixture("walk-pool-3", &urls);
    let pool = f.repo.get_proxy_pool("walk-pool-3").expect("read pool").expect("pool");
    let mut seen = HashSet::new();
    for _ in 0..4 {
        let got = select_proxy_url("", &pool, &HashSet::new(), false);
        assert!(urls.contains(&got.as_str()), "{got:?} is not in the pool");
        seen.insert(got);
    }
    assert_eq!(seen.len(), 2, "walked {} distinct proxies over 4 draws, want both", seen.len());
}

// go: internal/handlers/chat/proxy_pool_walk_test.go::TestRefusalsAreScopedPerPool
#[test]
fn refusals_are_scoped_per_pool() {
    let f = walk_fixture("walk-pool-4", &["socks5://u:p@10.0.0.1:1080", "socks5://u:p@10.0.0.2:1080"]);
    let walk = ProxyWalk::default();
    resolve(&f, "walk-pool-4", &walk).expect("resolve");
    walk.refuse_current();
    let pool = f.repo.get_proxy_pool("walk-pool-4").expect("read pool").expect("pool");
    // A different pool id must not see the refusal.
    assert_ne!(
        select_proxy_url("", &pool, &walk.refused_for("other-pool"), false),
        "",
        "a refusal in one pool must not exhaust another pool"
    );
}

/// A port that is open now and closed afterwards, so a dial sees a refused connection.
async fn closed_port() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("listen");
    let address = listener.local_addr().expect("address").to_string();
    drop(listener);
    address
}

// go: internal/handlers/chat/proxy_pool_walk_test.go::TestProxyEgressIsDeadDistinguishesDeadSocketFromLiveProxy
#[tokio::test]
async fn a_dead_socket_is_told_apart_from_a_live_proxy() {
    let closed = closed_port().await;
    for (name, url, want) in [
        ("closed port is dead", format!("socks5://u:p@{closed}"), true),
        ("empty url is not a dead egress", String::new(), false),
        ("unparseable url is not a dead egress", "://nonsense".to_owned(), false),
    ] {
        assert_eq!(proxy_egress_is_dead(&url).await, want, "{name}: {url:?}");
    }
    let live = TcpListener::bind("127.0.0.1:0").await.expect("listen");
    let url = format!("socks5://u:p@{}", live.local_addr().expect("address"));
    assert!(!proxy_egress_is_dead(&url).await, "a proxy that accepts connections is alive");
}

/// A real RFC 1928 + RFC 1929 SOCKS5 server on loopback that sends all tunnelled traffic to
/// `target`, counting the tunnels it opened.
async fn mock_socks5(user: &'static str, pass: &'static str, target: String, hits: Arc<AtomicUsize>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("listen socks5");
    let address = listener.local_addr().expect("address");
    tokio::spawn(async move {
        loop {
            let Ok((conn, _)) = listener.accept().await else { return };
            let (target, hits) = (target.clone(), hits.clone());
            tokio::spawn(async move {
                let _ = socks5_session(conn, user, pass, &target, &hits).await;
            });
        }
    });
    format!("socks5://{user}:{pass}@{address}")
}

async fn socks5_session(
    mut conn: TcpStream,
    user: &str,
    pass: &str,
    target: &str,
    hits: &AtomicUsize,
) -> std::io::Result<()> {
    let mut header = [0u8; 2];
    conn.read_exact(&mut header).await?;
    if header[0] != 5 {
        return Ok(());
    }
    let mut methods = vec![0u8; usize::from(header[1])];
    conn.read_exact(&mut methods).await?;
    conn.write_all(&[5, 2]).await?;
    let mut auth = [0u8; 2];
    conn.read_exact(&mut auth).await?;
    if auth[0] != 1 {
        return Ok(());
    }
    let mut name = vec![0u8; usize::from(auth[1])];
    conn.read_exact(&mut name).await?;
    let mut length = [0u8; 1];
    conn.read_exact(&mut length).await?;
    let mut secret = vec![0u8; usize::from(length[0])];
    conn.read_exact(&mut secret).await?;
    if name != user.as_bytes() || secret != pass.as_bytes() {
        return conn.write_all(&[1, 1]).await;
    }
    conn.write_all(&[1, 0]).await?;
    let mut request = [0u8; 4];
    conn.read_exact(&mut request).await?;
    if request[0] != 5 || request[1] != 1 {
        return Ok(());
    }
    let skip = match request[3] {
        1 => 6,
        3 => {
            let mut size = [0u8; 1];
            conn.read_exact(&mut size).await?;
            usize::from(size[0]) + 2
        }
        4 => 18,
        _ => return Ok(()),
    };
    conn.read_exact(&mut vec![0u8; skip]).await?;
    hits.fetch_add(1, Ordering::SeqCst);
    let Ok(mut upstream) = TcpStream::connect(target).await else {
        return conn.write_all(&[5, 5, 0, 1, 0, 0, 0, 0, 0, 0]).await;
    };
    conn.write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 0]).await?;
    let _ = tokio::io::copy_bidirectional(&mut conn, &mut upstream).await;
    Ok(())
}

// Go drives the keyless conn=default lane and patches the provider's base URL. Here the lane is
// an opencode connection with its base URL on a loopback address the SOCKS servers never dial:
// they tunnel to a fixed upstream. The provider-level round-robin alone picks the pools.
// go: internal/handlers/chat/proxy_pool_walk_test.go::TestWalkAcrossSeparateImportedPools_Until200OK
#[tokio::test]
async fn a_walk_across_separate_imported_pools_ends_on_a_healthy_one() {
    let _guard = serial_async().await;
    // SAFETY: only this test reads these, and it holds the serial lock.
    unsafe { std::env::set_var("OPENCODE_PLAIN_HTTP", "1") };
    unsafe { std::env::set_var("ALLOW_PRIVATE_NETWORKING", "true") };
    let refusal = spawn_mock(|_, _| {
        Reply::json(
            429,
            r#"{"type":"error","error":{"type":"FreeUsageLimitError","message":"Free usage limit reached."}}"#,
        )
        .header("Retry-After", "7200")
    })
    .await;
    let healthy = spawn_mock(|_, _| Reply::ok("OK_FROM_HEALTHY_PROXY")).await;
    let strip = |url: &str| url.trim_start_matches("http://").to_owned();
    let hits: Vec<Arc<AtomicUsize>> = (0..4).map(|_| Arc::default()).collect();
    let dead = format!("socks5://u1:p1@{}", closed_port().await);
    let dead_url = dead.clone();
    let s2 = mock_socks5("u2", "p2", strip(&refusal.url), hits[0].clone()).await;
    let s3 = mock_socks5("u3", "p3", strip(&refusal.url), hits[1].clone()).await;
    let s4 = mock_socks5("u4", "p4", strip(&healthy.url), hits[2].clone()).await;
    let s5 = mock_socks5("u5", "p5", strip(&healthy.url), hits[3].clone()).await;

    let f = fixture();
    for (index, url) in [dead, s2, s3, s4, s5].iter().enumerate() {
        let number = index + 1;
        insert_pool(
            &f,
            &format!("imp-socks-{number}"),
            &json!({"name": format!("Imported {number}"), "urls": [url], "type": "socks5"}).to_string(),
            true,
            &format!("2026-11-17T00:00:0{number}Z"),
        );
    }
    f.raw_settings(
        &json!({"providerStrategies": {"opencode": {"rotateStrategy": "round-robin"}}}).to_string(),
    );
    f.insert_conn(
        "opencode",
        "conn-oc",
        1,
        &json!({
            "apiKey": "public",
            "baseUrl": "http://127.0.0.1:9/inference/openai/v1/chat/completions",
            "allowPrivateNetworking": true
        })
        .to_string(),
    );
    reset_pool_rotation_cursor("opencode");
    let app = f.app();
    let request = chat("opencode/deepseek-v4-flash-free");
    let ask = || call(&app, "/chat/completions", &request);

    // Request 1 steps past the dead socket (pool 1) and the two refusing pools to pool 4.
    let (status, _, body) = ask().await;
    assert!(status == 200 && body.contains("OK_FROM_HEALTHY_PROXY"), "request 1: {status} {body}");
    assert_eq!(
        (hits[0].load(Ordering::SeqCst), hits[1].load(Ordering::SeqCst)),
        (1, 1),
        "pools 2 and 3 are tried once each, in order"
    );
    assert_eq!(hits[2].load(Ordering::SeqCst), 1, "healthy pool 4 serves request 1");

    // Request 2: the parked pools are skipped and rotation lands on pool 5.
    let (status, _, body) = ask().await;
    assert!(status == 200 && body.contains("OK_FROM_HEALTHY_PROXY"), "request 2: {status} {body}");
    assert_eq!(
        (hits[0].load(Ordering::SeqCst), hits[1].load(Ordering::SeqCst)),
        (1, 1),
        "cooled pools 2 and 3 must not be hit on request 2"
    );
    assert_eq!(hits[3].load(Ordering::SeqCst), 1, "healthy pool 5 serves request 2");

    // Request 3 wraps around to the healthy pool 4 without touching the cooled ones.
    let (status, _, body) = ask().await;
    assert!(status == 200, "request 3: {status} {body}");
    assert_eq!(
        (hits[0].load(Ordering::SeqCst), hits[1].load(Ordering::SeqCst)),
        (1, 1),
        "cooled pools stay skipped on the wrap-around"
    );
    assert_eq!(healthy.hits(), 3, "all three requests reach the healthy upstream via pools 4, 5, 4");
    // The dead socket and the refusing proxies stay parked for opencode, and only for opencode.
    let now = std::time::Instant::now();
    assert!(proxy_cooling_down("opencode", &dead_url, now), "the dead proxy must be parked");
    assert!(!proxy_cooling_down("gemini", &dead_url, now), "a refusal is one provider's verdict");
    reset_pool_rotation_cursor("opencode");
}

// go: internal/handlers/chat/proxy_rotation_test.go::TestComboLockRetryable_OpencodeFreeUsageLimitDoesNotLock
#[tokio::test]
async fn a_free_usage_limit_does_not_lock_the_connection() {
    let _guard = serial_async().await;
    // SAFETY: only the opencode tests in this binary read these, and they hold the serial lock.
    unsafe { std::env::set_var("OPENCODE_PLAIN_HTTP", "1") };
    unsafe { std::env::set_var("ALLOW_PRIVATE_NETWORKING", "true") };
    let free_limit = spawn_mock(|_, _| {
        Reply::json(
            429,
            r#"{"type":"error","error":{"type":"FreeUsageLimitError","message":"Free usage limit reached. Subscribe to OpenCode Go to keep going: https://opencode.ai/go"}}"#,
        )
    })
    .await;
    let rate_limit = spawn_mock(|_, _| {
        Reply::json(429, r#"{"error":{"type":"RateLimitError","message":"too many requests"}}"#)
    })
    .await;
    let f = fixture();
    f.upstream_conn("opencode", "conn-open", 1, &free_limit.url);
    let app = f.app();
    let model = "opencode/deepseek-v4-flash-free";

    // The free-tier 429 is an egress verdict: no model lock, no account cooldown.
    let (status, _, body) = call(&app, "/chat/completions", &chat(model)).await;
    assert!(status == 429 || status == 503, "free-tier refusal answer: {status} {body}");
    let data = f.connection_data("conn-open");
    assert!(!data.contains("rateLimitedUntil"), "the free-tier 429 must not set an account cooldown: {data}");
    assert!(!data.contains("modelLock_"), "the free-tier 429 must not lock the model: {data}");

    // A genuine 429 from the same provider still cools the account down.
    f.exec(
        "UPDATE providerConnections SET data = ? WHERE id = 'conn-open'",
        vec![json!({
            "apiKey": "sk-conn-open", "baseUrl": rate_limit.url, "allowPrivateNetworking": true
        })
        .to_string()],
    );
    let (_, _, body) = call(&app, "/chat/completions", &chat(model)).await;
    let data = f.connection_data("conn-open");
    assert!(
        data.contains("rateLimitedUntil") || data.contains("modelLock_"),
        "a genuine 429 must still lock: {body} {data}"
    );
}

// Route test: the provider-level pool refuses where the connection-level one does.
#[tokio::test]
async fn a_strict_provider_level_pool_with_dead_proxies_refuses() {
    let _guard = serial_async().await;
    let upstream = spawn_mock(|_, _| Reply::ok("direct")).await;
    let f = fixture();
    let dead = [format!("http://{}", closed_port().await), format!("http://{}", closed_port().await)];
    insert_pool(
        &f,
        "strict-dead",
        &json!({"name": "strict", "urls": dead, "type": "http", "strictProxy": true}).to_string(),
        true,
        "2026-07-18T00:00:00Z",
    );
    f.raw_settings(&json!({"providerStrategies": {"ds": {"proxyPoolId": "strict-dead"}}}).to_string());
    f.upstream_conn("deepseek", "conn-ds", 1, &upstream.url);
    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("ds/deepseek-chat")).await;
    assert_eq!(status, 502, "{body}");
    assert_eq!(upstream.hits(), 0, "a strict pool must never leak a direct dial to the upstream");
}

// Route test: an unusable provider-level pool refuses the request rather than going direct.
#[tokio::test]
async fn an_unusable_provider_level_pool_refuses_instead_of_going_direct() {
    let _guard = serial_async().await;
    let upstream = spawn_mock(|_, _| Reply::ok("direct")).await;
    let f = fixture();
    insert_pool(
        &f,
        "pool-off",
        r#"{"name":"off","proxyUrl":"http://p1:8080"}"#,
        false,
        "2026-07-18T00:00:00Z",
    );
    f.raw_settings(&json!({"providerStrategies": {"ds": {"proxyPoolId": "pool-off"}}}).to_string());
    f.upstream_conn("deepseek", "conn-ds", 1, &upstream.url);
    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("ds/deepseek-chat")).await;
    assert_eq!(status, 502, "{body}");
    assert!(body.contains("proxy_error") && body.contains("pool-off"), "{body}");
    assert_eq!(upstream.hits(), 0, "nothing may leave the process");
}

// Route test: round-robin pool rotation reaches the request path, one pool per request.
#[test]
fn provider_rotation_advances_the_pool_of_each_selection() {
    let _guard = serial();
    reset_pool_rotation_cursor("opencode");
    let f = fixture();
    f.raw_settings(r#"{"providerStrategies":{"opencode":{"rotateStrategy":"round-robin"}}}"#);
    let ids = crate::insert_pools(&f, 2);
    let picks: Vec<String> = (0..4)
        .map(|_| {
            f.state
                .get_best_connection("opencode", "", &[], "", &busbar_chat::connections::SelectCtx::default())
                .expect("a virtual connection")
                .data
                .proxy_pool_id
        })
        .collect();
    assert_eq!(picks[0], picks[2]);
    assert_eq!(picks[1], picks[3]);
    assert_ne!(picks[0], picks[1], "consecutive selections must use different pools: {picks:?}");
    assert!(picks.iter().all(|id| ids.contains(id)));
    reset_pool_rotation_cursor("opencode");
}
