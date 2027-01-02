//! Busbar's global outbound proxy (`outboundProxyEnabled`, `outboundProxyUrl`, `outboundNoProxy`):
//! every provider-bound request without a more specific proxy leaves through it, a switch needs no
//! restart, and a proxy that cannot be used never turns into a direct request. A fake provider
//! counts what reaches it directly; a fake proxy answers in its place and counts what reaches it.

#[path = "it/common.rs"]
mod common;

use axum::http::Method;
use common::{Env, Reply, Upstream, chat_body, chat_completion};
use busbar_auth::token_refresh::TokenRefresher;
use busbar_db::repo::ProxyPoolData;
use serde_json::{Map, json};
use tokio::sync::Mutex;

/// The setting is process-wide state: one scenario at a time, and each takes the lock before it
/// builds its server (building one loads that server's settings).
static SERIAL: Mutex<()> = Mutex::const_new(());

const CHAT: &str = "/v1/chat/completions";

/// What a proxy answers instead of the provider, by path.
fn stand_in() -> Reply {
    Reply::json(200, r#"{"data":[{"embedding":[0.5],"index":0}],"model":"m","object":"list"}"#)
}

async fn proxy() -> Upstream {
    Upstream::start(|request| match request.path.as_str() {
        "/token" => Reply::json(
            200,
            r#"{"access_token":"via-proxy","refresh_token":"rotated","expires_in":3600}"#,
        ),
        path if path.ends_with("embeddings") => stand_in(),
        _ => chat_completion(),
    })
    .await
}

/// Retries while the usage writer of the request just served holds the database.
async fn set_proxy(env: &Env, enabled: bool, url: &str, no_proxy: &str) {
    // The shell may export NO_PROXY for loopback (OpenChamber sets localhost,127.0.0.1).
    // An explicit outboundNoProxy replaces it so the proxy scenarios do not inherit it.
    let bypass = if enabled && no_proxy.is_empty() {
        "outbound-proxy-test.invalid"
    } else {
        no_proxy
    };
    let updates = json!({
        "outboundProxyEnabled": enabled,
        "outboundProxyUrl": url,
        "outboundNoProxy": bypass,
    });
    let updates = updates.as_object().expect("settings object");
    for _ in 0..40 {
        if busbar_db::settings::patch_settings(&env.db, updates).is_ok() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("settings stayed locked");
}

async fn chat(env: &Env) -> u16 {
    env.req(Method::POST, CHAT)
        .api_key(&env.api_key)
        .json(&chat_body("deepseek/deepseek-chat", false))
        .send()
        .await
        .status
}

async fn embed(env: &Env) -> u16 {
    env.req(Method::POST, "/v1/embeddings")
        .api_key(&env.api_key)
        .json(&json!({"model": "deepseek/deepseek-chat", "input": "hi"}))
        .send()
        .await
        .status
}

async fn world() -> (Env, Upstream, Upstream) {
    let (env, provider) = Env::provider().await;
    (env, provider, proxy().await)
}

#[tokio::test]
async fn chat_and_media_leave_through_the_proxy_and_a_switch_needs_no_restart() {
    let _serial = SERIAL.lock().await;
    let (env, provider, proxy) = world().await;

    assert_eq!(chat(&env).await, 200);
    assert_eq!((provider.count(), proxy.count()), (1, 0), "off: direct");

    set_proxy(&env, true, &proxy.url, "").await;
    assert_eq!(chat(&env).await, 200);
    assert_eq!((provider.count(), proxy.count()), (1, 1), "chat through the proxy");
    assert_eq!(embed(&env).await, 200);
    assert_eq!((provider.count(), proxy.count()), (1, 2), "media through the proxy");

    set_proxy(&env, false, &proxy.url, "").await;
    assert_eq!(chat(&env).await, 200);
    assert_eq!((provider.count(), proxy.count()), (2, 2), "switched off at run time");

    set_proxy(&env, true, &proxy.url, "").await;
    assert_eq!(chat(&env).await, 200);
    assert_eq!((provider.count(), proxy.count()), (2, 3), "switched on again");
    set_proxy(&env, false, "", "").await;
}

#[tokio::test]
async fn a_no_proxy_host_goes_direct() {
    let _serial = SERIAL.lock().await;
    let (env, provider, proxy) = world().await;
    set_proxy(&env, true, &proxy.url, "127.0.0.1").await;
    assert_eq!(chat(&env).await, 200);
    assert_eq!(embed(&env).await, 200);
    assert_eq!((provider.count(), proxy.count()), (2, 0));
    set_proxy(&env, false, "", "").await;
}

#[tokio::test]
async fn an_oauth_refresh_leaves_through_the_proxy() {
    let _serial = SERIAL.lock().await;
    let (env, provider, proxy) = world().await;
    let refresher = busbar_oauth::OauthRefresher::new(env.state.http.clone())
        .with_endpoint("antigravity", format!("{}/token", provider.url));
    let connection = Map::from_iter([("refreshToken".into(), json!("old"))]);

    set_proxy(&env, true, &proxy.url, "").await;
    let refreshed = refresher.refresh("antigravity", &connection).await.expect("refresh");
    assert_eq!(refreshed.access_token, "via-proxy");
    assert_eq!((provider.count(), proxy.count()), (0, 1));

    set_proxy(&env, false, "", "").await;
    // A new token: the refresher answers a repeat of the same one from its cache.
    let again = Map::from_iter([("refreshToken".into(), json!("old-2"))]);
    let _ = refresher.refresh("antigravity", &again).await;
    assert_eq!((provider.count(), proxy.count()), (1, 1));
}

#[tokio::test]
async fn a_connections_own_proxy_wins() {
    let _serial = SERIAL.lock().await;
    let (env, provider, global) = world().await;
    let own = proxy().await;
    let pool = env
        .repo
        .insert_proxy_pool_data(&ProxyPoolData {
            name: "own".into(),
            proxy_url: own.url.clone(),
            no_proxy: String::new(),
            r#type: "http".into(),
            strict_proxy: false,
            last_tested_at: None,
            last_error: None,
            is_active: None,
        })
        .expect("create pool");
    let id = pool["id"].as_str().expect("pool id");
    env.put(
        "/api/connections/conn-deepseek",
        &json!({"proxyPoolId": id, "providerSpecificData": {"proxyPoolId": id}}),
    )
    .await
    .assert_status(200);

    set_proxy(&env, true, &global.url, "").await;
    assert_eq!(chat(&env).await, 200);
    assert_eq!((provider.count(), global.count(), own.count()), (0, 0, 1));
    set_proxy(&env, false, "", "").await;
}

#[tokio::test]
async fn an_unusable_proxy_is_an_error_and_never_a_direct_request() {
    let _serial = SERIAL.lock().await;
    let (env, provider, proxy) = world().await;
    // Nothing listens on port 1; the second is not a proxy URL at all.
    for url in ["http://127.0.0.1:1", "not a proxy url", "ftp://127.0.0.1:1"] {
        set_proxy(&env, true, url, "").await;
        assert_ne!(chat(&env).await, 200, "{url}");
        assert_ne!(embed(&env).await, 200, "{url}");
        let refresher = busbar_oauth::OauthRefresher::new(env.state.http.clone())
            .with_endpoint("antigravity", format!("{}/token", provider.url));
        // Refreshes are cached by token across the process: each attempt needs its own.
        let connection = Map::from_iter([("refreshToken".into(), json!(format!("dead-{url}")))]);
        let refreshed = refresher.refresh("antigravity", &connection).await;
        assert!(refreshed.is_err(), "{url}: {refreshed:?}");
    }
    assert_eq!((provider.count(), proxy.count()), (0, 0));
    set_proxy(&env, false, "", "").await;
    assert_eq!(chat(&env).await, 200);
    assert_eq!(provider.count(), 1);
}

#[tokio::test]
async fn the_child_cli_lanes_follow_the_global_proxy() {
    let _only = SERIAL.lock().await;
    let env = Env::new();
    set_proxy(&env, true, "http://proxy.example:3128", "").await;
    let has = |vars: &[(String, String)], name: &str, value: &str| {
        vars.iter().any(|(key, found)| key == name && found == value)
    };
    // No proxy of the connection's own: the child CLI starts behind the global one.
    let vars = busbar_executor::acp::proxy_env(None).await.expect("proxy env");
    assert!(has(&vars, "HTTPS_PROXY", "http://proxy.example:3128"), "{vars:?}");
    // A connection's own proxy wins.
    let vars = busbar_executor::acp::proxy_env(Some("http://own.example:1")).await.expect("proxy env");
    assert!(has(&vars, "HTTPS_PROXY", "http://own.example:1"), "{vars:?}");
    // A setting that cannot be dialed is an error, never a CLI that starts direct.
    set_proxy(&env, true, "ftp://unusable.example", "").await;
    assert!(busbar_executor::acp::proxy_env(None).await.is_err());
    set_proxy(&env, false, "", "").await;
    assert!(busbar_executor::acp::proxy_env(None).await.expect("proxy env").is_empty());
}
