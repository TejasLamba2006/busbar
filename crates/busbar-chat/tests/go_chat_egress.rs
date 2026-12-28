mod common;

use common::{Fixture, Reply, call, chat, fixture, spawn_mock};
use busbar_chat::conn_data::ConnectionData;
use busbar_chat::egress::{EgressError, Route, apply_relay, resolve_egress};
use busbar_db::repo::ProxyPoolData;
use serde_json::{Map, Value, json};

fn pool(f: &Fixture, name: &str, url: &str, kind: &str, strict: bool, no_proxy: &str) -> String {
    let row = f
        .repo
        .insert_proxy_pool_data(&ProxyPoolData {
            name: name.into(),
            proxy_url: url.into(),
            no_proxy: no_proxy.into(),
            r#type: kind.into(),
            strict_proxy: strict,
            last_tested_at: None,
            last_error: None,
            is_active: None,
        })
        .expect("insert pool");
    row["id"].as_str().expect("pool id").to_owned()
}

fn psd(entries: &[(&str, Value)]) -> Map<String, Value> {
    entries
        .iter()
        .map(|(key, value)| ((*key).to_owned(), value.clone()))
        .collect()
}

fn is_strict_refusal(error: &EgressError) -> bool {
    matches!(error, EgressError::StrictProxyRequired(_))
        && error.message().contains(busbar_executor::STRICT_PROXY_REQUIRED)
}

// go: internal/handlers/chat/strict_proxy_test.go::TestStrictConnectionRefusesUnparseableProxyURL
#[test]
fn strict_connection_refuses_unparseable_proxy_url() {
    let f = fixture();
    let data = ConnectionData {
        connection_proxy_enabled: true,
        connection_proxy_url: "://nonsense".into(),
        strict_proxy: true,
        ..ConnectionData::default()
    };
    let error = resolve_egress(&f.repo, &data, "")
        .expect_err("a strict connection with an unusable proxy url must fail");
    assert!(is_strict_refusal(&error), "{error}");
}

// go: internal/handlers/chat/strict_proxy_test.go::TestNonStrictConnectionStillFallsBackOnBadProxyURL
#[test]
fn non_strict_connection_still_falls_back_on_bad_proxy_url() {
    let f = fixture();
    let data = ConnectionData {
        connection_proxy_enabled: true,
        connection_proxy_url: "://nonsense".into(),
        ..ConnectionData::default()
    };
    let egress =
        resolve_egress(&f.repo, &data, "").expect("a non-strict connection must still fall back");
    assert_eq!(egress.route, Route::Direct);
}

// go: internal/handlers/chat/strict_proxy_test.go::TestStrictProxyFlagAloneDoesNotBlockDirectUpstream
#[test]
fn strict_proxy_flag_alone_does_not_block_direct_upstream() {
    let f = fixture();
    let data = ConnectionData {
        strict_proxy: true,
        ..ConnectionData::default()
    };
    assert_eq!(
        resolve_egress(&f.repo, &data, "").expect("direct").route,
        Route::Direct
    );
}

// go: internal/handlers/chat/strict_proxy_test.go::TestStrictConnectionRefusesWhenNoProxyResolves
#[test]
fn strict_connection_refuses_when_no_proxy_resolves() {
    let cases = [
        (
            "proxy enabled with no url at all",
            ConnectionData {
                connection_proxy_enabled: true,
                strict_proxy: true,
                ..ConnectionData::default()
            },
        ),
        (
            "proxy url present but not enabled",
            ConnectionData {
                connection_proxy_url: "http://127.0.0.1:8888".into(),
                strict_proxy: true,
                ..ConnectionData::default()
            },
        ),
        (
            "strict flag only in provider specific data, proxy enabled with no url",
            ConnectionData {
                provider_specific_data: psd(&[
                    ("connectionProxyEnabled", json!(true)),
                    ("strictProxy", json!(true)),
                ]),
                ..ConnectionData::default()
            },
        ),
    ];
    let f = fixture();
    for (name, data) in cases {
        let error = resolve_egress(&f.repo, &data, "").expect_err(name);
        assert!(is_strict_refusal(&error), "{name}: {error}");
    }
}

/// A strict pool pointed at a dead proxy, a connection bound to it, and a provider that
/// answers only when something dials it without the proxy.
async fn strict_dead_pool_request() -> (axum::http::StatusCode, String, common::Mock) {
    let upstream = spawn_mock(|_, _| Reply::ok("direct")).await;
    let f = fixture();
    let pool_id = pool(&f, "dead-strict", "http://127.0.0.1:1", "http", true, "");
    let data = json!({
        "apiKey": "sk-direct", "baseUrl": upstream.url, "allowPrivateNetworking": true,
        "providerSpecificData": {"proxyPoolId": pool_id}
    });
    f.insert_conn("openai-compatible-ok", "conn-strict", 0, &data.to_string());
    let (status, _, body) = call(
        &f.app(),
        "/chat/completions",
        &chat("openai-compatible-ok/gpt-4o"),
    )
    .await;
    (status, body, upstream)
}

// go: internal/handlers/chat/strict_proxy_test.go::TestStrictPoolTrafficNeverReachesTheProviderDirectly
#[tokio::test]
async fn strict_pool_traffic_never_reaches_the_provider_directly() {
    let (status, body, upstream) = strict_dead_pool_request().await;
    assert_ne!(
        status, 200,
        "the strict pool's dead proxy must fail the request: {body}"
    );
    assert_eq!(
        upstream.hits(),
        0,
        "the provider answered: strict traffic escaped over the real IP"
    );
}

// go: internal/handlers/chat/strict_proxy_test.go::TestStrictAndLaxPoolsDoNotShareACachedClient
#[test]
fn strict_and_lax_pools_do_not_share_a_cached_client() {
    let f = fixture();
    let strict_pool = pool(
        &f,
        "shared-url-strict",
        "http://127.0.0.1:8888",
        "http",
        true,
        "",
    );
    let lax_pool = pool(
        &f,
        "shared-url-lax",
        "http://127.0.0.1:8888",
        "http",
        false,
        "",
    );
    let route = |id: &str| {
        resolve_egress(
            &f.repo,
            &ConnectionData {
                proxy_pool_id: id.into(),
                ..ConnectionData::default()
            },
            "",
        )
        .expect("egress")
        .route
    };
    let proxy = |strict| Route::Proxy {
        url: "http://127.0.0.1:8888".into(),
        strict,
    };
    assert_eq!(route(&strict_pool), proxy(true));
    assert_eq!(route(&lax_pool), proxy(false));
}

// go: internal/handlers/chat/strict_proxy_test.go::TestStrictProxy_ZeroDirectToUpstreamDialOnDeadProxy
#[tokio::test]
async fn strict_proxy_zero_direct_to_upstream_dial_on_dead_proxy() {
    let (status, body, upstream) = strict_dead_pool_request().await;
    assert_eq!(status, 502, "{body}");
    assert_eq!(
        upstream.hits(),
        0,
        "strict proxy leaked a direct dial to the upstream"
    );
}

// go: internal/handlers/chat/relay_connection_test.go::TestGetProviderConfig_EdgeRelayKeepsTheProviderEndpoint
#[test]
fn edge_relay_keeps_the_provider_endpoint() {
    let f = fixture();
    let id = pool(
        &f,
        "relay-pool",
        "https://my-relay.vercel.app",
        "vercel",
        false,
        "",
    );
    let openai = busbar_providers::registry::get("openai").expect("openai");
    let egress = resolve_egress(
        &f.repo,
        &ConnectionData {
            proxy_pool_id: id,
            ..ConnectionData::default()
        },
        openai.base_url.expect("base url"),
    )
    .expect("egress");
    assert_eq!(
        egress.route,
        Route::Relay {
            url: "https://my-relay.vercel.app".into()
        }
    );
    assert_eq!(
        openai.base_url,
        Some("https://api.openai.com/v1/chat/completions"),
        "the provider endpoint stays the real one"
    );
    assert!(
        !openai
            .static_headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("x-relay-target")),
        "the relay is the transport's job, not the provider config's"
    );
}

// go: internal/handlers/chat/relay_connection_test.go::TestGetProviderConfig_EdgeRelay_NoProxyBypass
#[test]
fn edge_relay_no_proxy_bypass() {
    let f = fixture();
    let id = pool(
        &f,
        "vercel-relay",
        "https://my-relay.vercel.app",
        "vercel",
        false,
        "api.openai.com",
    );
    let egress = resolve_egress(
        &f.repo,
        &ConnectionData {
            proxy_pool_id: id,
            ..ConnectionData::default()
        },
        "https://api.openai.com/v1/chat/completions",
    )
    .expect("egress");
    assert_eq!(
        egress.route,
        Route::Direct,
        "a noProxy bypass skips the relay entirely"
    );
}

fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

// go: internal/handlers/chat/relay_connection_test.go::TestRelayClient_MovesTheDialAndNamesTheRealURL
#[test]
fn relay_moves_the_dial_and_names_the_real_url() {
    let mut headers = Vec::new();
    let dialed = apply_relay(
        "http://relay.example",
        "https://api3.qoder.sh/algo/api/v2/service/pro/sse/agent_chat_generation?Encode=1",
        &mut headers,
    );
    assert_eq!(
        dialed, "http://relay.example",
        "the request was dialled at the provider, not the relay"
    );
    assert_eq!(
        header(&headers, "x-relay-target"),
        Some("https://api3.qoder.sh")
    );
    assert_eq!(
        header(&headers, "x-relay-path"),
        Some("/algo/api/v2/service/pro/sse/agent_chat_generation?Encode=1"),
        "the executor's own path and query must survive"
    );
}

// go: internal/handlers/chat/relay_connection_test.go::TestRelayTransport_KeepsAnExecutorChosenTarget
#[test]
fn relay_transport_keeps_an_executor_chosen_target() {
    let mut headers = vec![
        (
            "x-relay-target".to_owned(),
            "https://opencode.ai".to_owned(),
        ),
        ("x-relay-path".to_owned(), "/zen/v1/messages".to_owned()),
    ];
    apply_relay(
        "http://relay.example",
        "https://opencode.ai/zen/v1/chat/completions",
        &mut headers,
    );
    assert_eq!(
        header(&headers, "x-relay-path"),
        Some("/zen/v1/messages"),
        "the lane the executor chose must survive"
    );
    assert_eq!(headers.len(), 2);
}

// go: internal/handlers/chat/relay_generic_test.go::TestRelayAppliesToProvidersWithNoRelayCode
#[tokio::test]
async fn relay_applies_to_providers_with_no_relay_code() {
    for (name, base, want_target, want_path_prefix) in [
        (
            "trae session path",
            "https://api.trae.ai/api/v1/session",
            "https://api.trae.ai",
            "/api/v1/session",
        ),
        (
            "zed completion route",
            "https://cloud.zed.dev/completions",
            "https://cloud.zed.dev",
            "/completions",
        ),
        (
            "a signed request keeps its query",
            "https://api3.qoder.sh/algo/api/v2/service/pro/sse/agent_chat_generation?Encode=1&FetchKeys=llm_model_result",
            "https://api3.qoder.sh",
            "/algo/api/v2/service/pro/sse/agent_chat_generation",
        ),
    ] {
        let relay = spawn_mock(|_, _| Reply::ok("relayed")).await;
        let f = fixture();
        let id = pool(&f, "relay-pool", &relay.url, "vercel", false, "");
        let data = json!({"apiKey": "sk-relay", "baseUrl": base, "providerSpecificData": {"proxyPoolId": id}});
        f.insert_conn("openai-compatible-ok", "conn-relay", 0, &data.to_string());
        let (status, _, body) = call(
            &f.app(),
            "/chat/completions",
            &chat("openai-compatible-ok/gpt-4o"),
        )
        .await;
        assert_eq!(status, 200, "{name}: {body}");
        assert_eq!(relay.hits(), 1, "{name}: the relay was never reached");
        let seen = relay.headers.lock()[0].clone();
        assert_eq!(
            seen.get("x-relay-target").map(String::as_str),
            Some(want_target),
            "{name}"
        );
        assert!(
            seen.get("x-relay-path")
                .is_some_and(|path| path.starts_with(want_path_prefix)),
            "{name}: x-relay-path = {:?}",
            seen.get("x-relay-path")
        );
    }
}

// go: internal/handlers/chat/relay_generic_test.go::TestProviderConfigKeepsTheRealEndpointForEveryProvider
#[test]
fn provider_config_keeps_the_real_endpoint_for_every_provider() {
    let relay = "https://relay-deploy.vercel.app";
    let f = fixture();
    let id = pool(&f, "relay-pool", relay, "vercel", false, "");
    for provider in [
        "openai",
        "anthropic",
        "trae",
        "zed",
        "qoder",
        "opencode",
        "freebuff",
    ] {
        let Some(config) = busbar_providers::registry::get(provider) else {
            continue;
        };
        let target = config.base_url.unwrap_or_default();
        let egress = resolve_egress(
            &f.repo,
            &ConnectionData {
                proxy_pool_id: id.clone(),
                ..ConnectionData::default()
            },
            target,
        )
        .expect("egress");
        assert_ne!(target, relay, "{provider}: BaseURL points at the relay");
        assert_eq!(
            egress.route,
            Route::Relay { url: relay.into() },
            "{provider}"
        );
    }
}
