//! Go `proxy_connection_test.go`, `proxy_pool_client_test.go`, `noproxy_dial_test.go` and
//! `proxy_egress_failure_test.go`.
//!
//! Go asserts on the `http.Client` a connection resolves to; the equivalent here is the route the
//! egress resolves to (and the shared client the executor's pool hands that route).

use std::sync::Arc;
use std::time::Duration;

use busbar_chat::conn_data::ConnectionData;
use busbar_chat::connections::SelectCtx;
use busbar_chat::egress::{Route, resolve_egress};
use busbar_db::SqlExt;
use serde_json::{Value, json};

use crate::common::{Fixture, Reply, call, chat, fixture, spawn_mock};
use crate::insert_pool;

fn proxy_route(f: &Fixture, data: &ConnectionData) -> Option<String> {
    match resolve_egress(&f.repo, data, &data.base_url).expect("resolve egress").route {
        Route::Proxy { url, .. } => Some(url),
        _ => None,
    }
}

fn legacy_proxy(url: &str) -> ConnectionData {
    ConnectionData {
        connection_proxy_enabled: true,
        connection_proxy_url: url.into(),
        provider_specific_data: json!({"connectionProxyEnabled": true, "connectionProxyUrl": url})
            .as_object()
            .cloned()
            .unwrap_or_default(),
        ..ConnectionData::default()
    }
}

// go: internal/handlers/chat/proxy_pool_client_test.go::TestGetClientForConnection_PoolsAndReusesClient
#[tokio::test]
async fn a_proxied_connection_reuses_one_pooled_client() {
    let f = fixture();
    let data = ConnectionData {
        connection_proxy_enabled: true,
        connection_proxy_url: "http://127.0.0.1:8888".into(),
        ..ConnectionData::default()
    };
    let (first, second) = (proxy_route(&f, &data), proxy_route(&f, &data));
    assert_eq!(first.as_deref(), Some("http://127.0.0.1:8888"));
    assert_eq!(first, second);
    // The same route hands back the same client, and with it the same connection pool.
    let pool = busbar_executor::HttpPool::new();
    let url = first.expect("proxy route");
    let one = pool.client(Some(&url), "rustls", "https://api.openai.com/v1", false).await.expect("client");
    let two = pool.client(Some(&url), "rustls", "https://api.openai.com/v1", false).await.expect("client");
    assert!(Arc::ptr_eq(&one, &two), "expected one pooled client for one proxy");
}

// go: internal/handlers/chat/proxy_pool_client_test.go::TestGetClientForConnection_Socks5ProxyPool
#[test]
fn a_socks5_proxy_resolves_to_a_proxy_route() {
    let f = fixture();
    for (name, url) in [
        ("socks5h scheme with socks5 type", "socks5h://192.168.22.206:1080"),
        ("socks5 scheme with socks type", "socks5://192.168.22.206:1080"),
        ("socks5 scheme with default type", "socks5://10.0.0.1:1080"),
    ] {
        assert_eq!(
            proxy_route(&f, &legacy_proxy(url)).as_deref(),
            Some(url),
            "{name}: expected a SOCKS5 proxy route, not the direct fallback"
        );
    }
}

// go: internal/handlers/chat/proxy_connection_test.go::TestGetClientForConnection_ProxyPool
#[test]
fn a_proxy_pool_resolves_to_its_url() {
    let f = fixture();
    let created = f
        .repo
        .insert_proxy_pool_data(&busbar_db::repo::ProxyPoolData {
            name: "sg-proxy".into(),
            proxy_url: "http://user:pass@proxy.example.com:8080".into(),
            no_proxy: String::new(),
            r#type: "http".into(),
            strict_proxy: false,
            last_tested_at: None,
            last_error: None,
            is_active: None,
        })
        .expect("insert pool");
    let data = ConnectionData {
        proxy_pool_id: created["id"].as_str().expect("id").to_owned(),
        ..ConnectionData::default()
    };
    assert_eq!(
        proxy_route(&f, &data).as_deref(),
        Some("http://user:pass@proxy.example.com:8080")
    );
}

fn relay_pool(f: &Fixture, strict: bool) -> String {
    let created = f
        .repo
        .insert_proxy_pool_data(&busbar_db::repo::ProxyPoolData {
            name: "vercel-relay".into(),
            proxy_url: "https://relay-deploy.vercel.app".into(),
            no_proxy: String::new(),
            r#type: "http".into(),
            strict_proxy: strict,
            last_tested_at: None,
            last_error: None,
            is_active: None,
        })
        .expect("insert pool");
    created["id"].as_str().expect("id").to_owned()
}

// go: internal/handlers/chat/proxy_connection_test.go::TestGetClientForConnection_RelayPoolDeclaredAsHTTP
#[test]
fn a_relay_pool_declared_as_http_is_a_relay_not_a_tunnel() {
    let f = fixture();
    let data = ConnectionData {
        proxy_pool_id: relay_pool(&f, true),
        ..ConnectionData::default()
    };
    let route = resolve_egress(&f.repo, &data, "").expect("resolve egress").route;
    assert_eq!(
        route,
        Route::Relay { url: "https://relay-deploy.vercel.app".into() },
        "a relay pool must neither go direct nor be dialed as a CONNECT proxy"
    );
}

// go: internal/handlers/chat/proxy_connection_test.go::TestRelayPoolAssignedToNoAuthProviderUsesRelayHeaders
#[test]
fn a_relay_pool_assigned_to_a_no_auth_provider_uses_relay_headers() {
    let f = fixture();
    let pool_id = relay_pool(&f, true);
    f.raw_settings(&json!({"providerStrategies": {"opencode": {"proxyPoolId": pool_id}}}).to_string());
    let selected = f
        .state
        .get_best_connection("opencode", "", &[], "mimo-v2.5-free", &SelectCtx::default())
        .expect("a virtual connection for opencode");
    assert_eq!(selected.data.proxy_pool_id, pool_id, "the assigned pool on the no-auth connection");
    let route = resolve_egress(&f.repo, &selected.data, "").expect("resolve egress").route;
    let Route::Relay { url } = route else {
        panic!("a relay pool must not hand out a direct or tunnel route: {route:?}");
    };
    assert_eq!(url, "https://relay-deploy.vercel.app");
    // The provider keeps its own endpoint (a relay host as base URL would land every executor's
    // hand-built URL on the relay's root); the relay only moves the dial.
    let endpoint = busbar_providers::registry::get("opencode").and_then(|config| config.base_url).expect("opencode endpoint");
    assert_eq!(endpoint, "https://opencode.ai/inference/openai/v1/chat/completions");
    let mut headers = Vec::new();
    let dialed = busbar_chat::egress::apply_relay(&url, endpoint, &mut headers);
    assert_eq!(dialed, url);
    assert!(headers.contains(&("x-relay-target".to_owned(), "https://opencode.ai".to_owned())));
    assert!(headers.contains(&(
        "x-relay-path".to_owned(),
        "/inference/openai/v1/chat/completions".to_owned()
    )));
}

fn no_proxy_fixture(no_proxy: &str) -> Fixture {
    let f = fixture();
    let mut data = json!({
        "name": "socks5", "urls": ["socks5://user:pass@127.0.0.1:1080"], "type": "socks5"
    });
    if !no_proxy.is_empty() {
        data["noProxy"] = json!(no_proxy);
    }
    insert_pool(&f, "pool-noproxy", &data.to_string(), true, "2026-07-18T00:00:00Z");
    f
}

// go: internal/handlers/chat/noproxy_dial_test.go::TestDialablePoolNoProxyIsHonoured
#[test]
fn a_dialable_pools_no_proxy_list_is_honoured() {
    let f = no_proxy_fixture("api.skipped.example");
    for (name, base_url, want_direct) in [
        ("a target the list names dials direct", "https://api.skipped.example/v1", true),
        ("a subdomain of a listed host dials direct", "https://eu.api.skipped.example/v1", true),
        ("a target outside the list keeps the proxy", "https://api.proxied.example/v1", false),
    ] {
        let data = ConnectionData {
            proxy_pool_id: "pool-noproxy".into(),
            base_url: base_url.into(),
            ..ConnectionData::default()
        };
        let route = resolve_egress(&f.repo, &data, base_url).expect("resolve egress").route;
        assert_eq!(matches!(route, Route::Direct), want_direct, "{name}: {route:?}");
    }
}

// go: internal/handlers/chat/noproxy_dial_test.go::TestEmptyNoProxyStillProxies
#[test]
fn an_empty_no_proxy_list_still_proxies() {
    let f = no_proxy_fixture("");
    let data = ConnectionData {
        proxy_pool_id: "pool-noproxy".into(),
        base_url: "https://api.example.com/v1".into(),
        ..ConnectionData::default()
    };
    assert_eq!(
        proxy_route(&f, &data).as_deref(),
        Some("socks5://user:pass@127.0.0.1:1080"),
        "a pool with no noProxy list must still proxy"
    );
}

fn flushed(f: &Fixture, sql: &'static str) -> i64 {
    assert!(f.state.usage_writer.flush(Duration::from_secs(5)), "usage writer did not drain");
    f.db.with(move |c| c.query_row(sql, [], |row| row.get(0)).db()).expect(sql)
}

// go: internal/handlers/chat/proxy_egress_failure_test.go::TestProxyFailClosed_RecordsDiagnosticWithoutUsage
#[tokio::test]
async fn a_failed_closed_proxy_records_a_diagnostic_without_usage() {
    for (name, pool_id, want) in [
        ("inactive pool", "pool-inactive".to_owned(), "pool-inactive"),
        (
            "quote in the pool id still yields a readable reason",
            "pool-\"quoted\"".to_owned(),
            "quoted",
        ),
    ] {
        let f = fixture();
        insert_pool(
            &f,
            &pool_id,
            r#"{"name":"inactive pool","proxyUrl":"http://p1:8080"}"#,
            false,
            "2026-07-18T00:00:00Z",
        );
        let upstream = spawn_mock(|_, _| Reply::ok("direct")).await;
        f.insert_conn(
            "deepseek",
            "conn-pool",
            1,
            &json!({
                "apiKey": "sk-x", "baseUrl": upstream.url, "allowPrivateNetworking": true,
                "proxyPoolId": pool_id
            })
            .to_string(),
        );
        let (status, _, body) = call(&f.app(), "/chat/completions", &chat("ds/deepseek-chat")).await;
        assert_eq!(status, 502, "{name}: {body}");
        assert_eq!(upstream.hits(), 0, "{name}: nothing may leave the process");
        let wire: Value = serde_json::from_str(&body)
            .unwrap_or_else(|error| panic!("{name}: client-facing body is not valid JSON ({error}): {body}"));
        assert_eq!(wire["error"]["type"], "proxy_error", "{name}: {body}");
        let message = wire["error"]["message"].as_str().unwrap_or_default();
        assert!(message.contains(want), "{name}: message {message:?} does not mention {want:?}");

        let detail_rows = flushed(&f, "SELECT COUNT(*) FROM requestDetails WHERE status = 'error'");
        assert_eq!(
            detail_rows, 1,
            "{name}: a refusal the dashboard cannot show is a silent failure"
        );
        assert_eq!(
            flushed(&f, "SELECT COUNT(*) FROM usageHistory"),
            0,
            "{name}: a refusal serves no tokens"
        );
        let raw = f
            .db
            .with(|c| {
                c.query_row("SELECT data FROM requestDetails WHERE status = 'error'", [], |row| {
                    row.get::<_, String>(0)
                })
                .db()
            })
            .expect("detail row");
        let detail: Value = serde_json::from_str(&raw).expect("stored detail is valid JSON");
        let reason = detail["response"]["error"].as_str().unwrap_or_default();
        assert!(reason.contains(want), "{name}: detail row lost the reason: {reason:?}");
        assert_eq!(detail["response"]["status"], 502, "{name}: {raw}");
    }
}
