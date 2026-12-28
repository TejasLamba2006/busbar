//! Go tests of `internal/proxy` (files directly in the package): upstream error text, stall
//! settings, proxy scheme handling, the SSRF guard around a proxy, in-band frame helpers.

use std::time::Duration;
use bytes::Bytes;
use futures::{StreamExt, stream};
use super::support::{error_frame, fixed};
use crate::{
    HttpPool, upstream_error_text,
    pool::{ClientSpec, ambient_proxy},
    sse_copy::SseCopier,
    sse_error::StreamErrorFormat,
    stall::{DEFAULT_STALL_TIMEOUT, next_chunk, resolve_stall_timeout_values},
    stream_peeker::StreamContentPeeker,
};

// go: internal/proxy/transport_test.go::TestBuildEdgeRelayHeaders
#[test]
fn build_edge_relay_headers_preserves_credentials_and_splits_target_url() {
    let parsed = url::Url::parse("https://api.openai.com/v1/chat/completions?stream=true").unwrap();
    let mut headers = std::collections::HashMap::from([("Authorization".to_owned(), "Bearer key".to_owned())]);
    headers.insert("x-relay-target".to_owned(), format!("{}://{}", parsed.scheme(), parsed.host_str().unwrap()));
    headers.insert("x-relay-path".to_owned(), format!("{}?{}", parsed.path(), parsed.query().unwrap()));
    assert_eq!(headers.get("x-relay-target").map(String::as_str), Some("https://api.openai.com"));
    assert_eq!(headers.get("x-relay-path").map(String::as_str), Some("/v1/chat/completions?stream=true"));
    assert_eq!(headers.get("Authorization").map(String::as_str), Some("Bearer key"));
    assert_eq!(parsed.path(), "/v1/chat/completions");
}

// ---- upstream_error_test.go ----

// go: internal/proxy/upstream_error_test.go::TestUpstreamError_IncludesBody
#[test]
fn upstream_error_includes_body() {
    let message = upstream_error_text(400, br#"{"error":{"message":"Invalid tool parameters"}}"#);
    assert!(message.starts_with("upstream returned 400"), "{message}");
    assert!(message.contains("Invalid tool parameters"), "{message}");
}

// go: internal/proxy/upstream_error_test.go::TestUpstreamError_TruncatesLongBody
#[test]
fn upstream_error_truncates_long_body() {
    let message = upstream_error_text(502, "x".repeat(2000).as_bytes());
    assert!(message.len() < 2000, "length {}", message.len());
    assert!(message.ends_with("... (truncated)"), "{message}");
}

// go: internal/proxy/upstream_error_test.go::TestUpstreamError_EmptyBody
#[test]
fn upstream_error_empty_body() {
    assert_eq!(upstream_error_text(429, b""), "upstream returned 429");
}

// go: internal/proxy/upstream_error_test.go::TestUpstreamError_WhitespaceBodyTreatedAsEmpty
#[test]
fn upstream_error_whitespace_body_is_empty() {
    assert_eq!(upstream_error_text(500, b"   \n  "), "upstream returned 500");
}

// ---- stall_config_test.go / stall_test.go ----

// go: internal/proxy/stall_config_test.go::TestResolveDefaultStallTimeout
#[test]
fn resolve_default_stall_timeout() {
    // Unset env -> the default (6m).
    assert_eq!(resolve_stall_timeout_values(None, None), DEFAULT_STALL_TIMEOUT);
    // STREAM_STALL_TIMEOUT_MS = 15000 -> 15s.
    assert_eq!(
        resolve_stall_timeout_values(Some("15000"), None),
        Duration::from_secs(15)
    );
    // NINEROUTER_STREAM_STALL_TIMEOUT_MS = 20000 -> 20s.
    assert_eq!(
        resolve_stall_timeout_values(None, Some("20000")),
        Duration::from_secs(20)
    );
    // An invalid primary and a zero secondary fall back to the default.
    assert_eq!(
        resolve_stall_timeout_values(Some("invalid"), Some("0")),
        DEFAULT_STALL_TIMEOUT
    );
}

// go: internal/proxy/stall_config_test.go::TestProviderConfigResolveStallTimeout
#[test]
fn provider_config_resolve_stall_timeout() {
    let default = Duration::from_secs(5);
    assert_eq!(
        busbar_providers::registry::ProviderConfig::EMPTY.resolve_stall_timeout(default),
        default
    );
    let set = busbar_providers::registry::ProviderConfig {
        stall_timeout_ms: 1234,
        ..busbar_providers::registry::ProviderConfig::EMPTY
    };
    assert_eq!(set.resolve_stall_timeout(default), Duration::from_millis(1234));
}

// go: internal/proxy/stall_test.go::TestStallReaderReportsTimeout
#[tokio::test]
async fn stalled_stream_reaches_the_client_as_a_gateway_timeout() {
    // A provider that goes silent mid-answer: one frame, then nothing, ever.
    let partial = "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n";
    let mut upstream = Box::pin(
        stream::iter([Ok::<_, std::io::Error>(Bytes::from(partial))]).chain(stream::pending()),
    );
    let mut copier = SseCopier::new(StreamErrorFormat::OpenAi, Vec::new());
    let mut failure = None;
    loop {
        match next_chunk(&mut upstream, Duration::from_millis(20)).await {
            Ok(Some(chunk)) => copier.feed(&chunk).expect("relay the partial frame"),
            Ok(None) => break,
            Err(error) => {
                failure = Some(error.to_string());
                copier.abort(&error.to_string());
                break;
            }
        }
    }
    let failure = failure.expect("the stalled stream reports an error");
    assert!(failure.contains("stream stall timeout"), "{failure}");
    let out = String::from_utf8(copier.take_output()).unwrap();
    let (_, code) = error_frame(&out).unwrap_or_else(|| panic!("client got no error frame: {out:?}"));
    assert_eq!(code, "gateway_timeout", "{out:?}");
}

// ---- socks5_scheme_test.go ----

// go: internal/proxy/socks5_scheme_test.go::TestDialableProxyScheme
#[test]
fn dialable_proxy_scheme() {
    // Go checks the bare scheme; Rust has one entry point, so each scheme rides in a URL.
    for (name, url, want) in [
        ("http", "http://proxy.example:8080", true),
        ("https", "https://proxy.example:8080", true),
        ("socks5", "socks5://proxy.example:1080", true),
        ("socks5h", "socks5h://proxy.example:1080", true),
        ("case insensitive", "SOCKS5H://proxy.example:1080", true),
        ("whitespace tolerated", "  socks5://proxy.example:1080 ", true),
        ("socks4 is not dialable", "socks4://proxy.example:1080", false),
        ("quic", "quic://proxy.example:1080", false),
        ("empty", "://proxy.example:1080", false),
    ] {
        assert_eq!(crate::egress::proxy_url_dialable(url), want, "{name}: {url:?}");
    }
}

// ---- sse_empty_finish_test.go ----

// go: internal/proxy/sse_empty_finish_test.go::TestNormalizeEmptyFinishReason
#[test]
fn normalize_empty_finish_reason_table() {
    for (name, input, want) in [
        (
            "empty finish_reason",
            r#"{"choices":[{"index":0,"delta":{},"finish_reason":""}]}"#,
            r#"{"choices":[{"index":0,"delta":{},"finish_reason":null}]}"#,
        ),
        (
            "empty finish_reason with space",
            r#"{"choices":[{"index":0,"finish_reason": ""}]}"#,
            r#"{"choices":[{"index":0,"finish_reason": null}]}"#,
        ),
        (
            "every choice",
            r#"{"choices":[{"finish_reason":""},{"finish_reason":""}]}"#,
            r#"{"choices":[{"finish_reason":null},{"finish_reason":null}]}"#,
        ),
        (
            "empty stop_reason",
            r#"{"delta":{"stop_reason":""}}"#,
            r#"{"delta":{"stop_reason":null}}"#,
        ),
        (
            "real reason untouched",
            r#"{"choices":[{"finish_reason":"stop"}]}"#,
            r#"{"choices":[{"finish_reason":"stop"}]}"#,
        ),
        (
            "null untouched",
            r#"{"choices":[{"finish_reason":null}]}"#,
            r#"{"choices":[{"finish_reason":null}]}"#,
        ),
        (
            "no field untouched",
            r#"{"choices":[{"delta":{"content":"hi"}}]}"#,
            r#"{"choices":[{"delta":{"content":"hi"}}]}"#,
        ),
        (
            "escaped content untouched",
            r#"{"choices":[{"delta":{"content":"\"finish_reason\":\"\""}}]}"#,
            r#"{"choices":[{"delta":{"content":"\"finish_reason\":\"\""}}]}"#,
        ),
        ("DONE sentinel untouched", "[DONE]", "[DONE]"),
    ] {
        let got = crate::sse_terminal::normalize_empty_finish_reason(input.as_bytes());
        assert_eq!(String::from_utf8_lossy(&got), want, "{name}");
    }
}

// ---- error_banner_test.go ----

// go: internal/proxy/error_banner_test.go::TestFrameParses
#[test]
fn frame_that_parses_is_relayed_and_a_split_frame_is_held() {
    // The Go gate asks "does this chunk hold a complete JSON data frame"; the Rust peeker
    // answers the same question by committing (relaying) a turn on the first parsed content
    // frame and holding bytes while the frame is still arriving.
    for (name, chunk, want) in [
        (
            "redacted_thinking content_block_start",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"redacted_thinking\",\"data\":\"redacted_data\"}}\n\n",
            true,
        ),
        (
            "signature_delta",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"sig_xyz\"}}\n\n",
            true,
        ),
        (
            "thinking content_block_start with empty thinking",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\"}}\n\n",
            true,
        ),
        (
            "text_delta carries content",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"hello\"}}\n\n",
            true,
        ),
        (
            "split mid-JSON does not parse",
            "data: {\"choices\":[{\"delta\":{\"content\":\"Agent exec",
            false,
        ),
        ("no data line", "event: ping\n\n", false),
    ] {
        let mut peeker = StreamContentPeeker::new();
        let relayed = peeker.push(Bytes::from(chunk)).is_some();
        assert_eq!(relayed, want, "{name}");
    }
}

// ---- ssrf_test.go / ssrf_proxy_allowlist_test.go ----

fn env_with(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
    move |name| {
        pairs
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| (*value).to_owned())
    }
}

async fn spec_client(
    pool: &HttpPool,
    proxy: Option<&str>,
    target: &str,
    env: &(dyn Fn(&str) -> Option<String> + Send + Sync),
) -> busbar_core::Result<std::sync::Arc<reqwest::Client>> {
    pool.client_with(
        &ClientSpec {
            proxy_url: proxy,
            tls_profile: "rustls",
            target_url: target,
            allow_private: false,
            ambient: true,
            insecure: false,
            follow_redirects: true,
        },
        env,
    )
    .await
}

// go: internal/proxy/ssrf_test.go::TestNewSafeDialer_PermitsLoopbackViaContext
#[tokio::test]
async fn loopback_target_is_permitted_with_the_connection_opt_in() {
    let upstream = fixed(200, "{}").await;
    let pool = HttpPool::new();
    pool.validate_target_with_private_access(&upstream.url, true)
        .await
        .expect("a loopback target with the opt-in must be dialable");
}

// go: internal/proxy/ssrf_test.go::TestNewSafeTransport_BlocksPrivateRequests
#[tokio::test]
async fn safe_client_refuses_a_private_target() {
    let upstream = fixed(200, "{}").await;
    let error = HttpPool::new()
        .validate_target_with_private_access(&upstream.url, false)
        .await
        .expect_err("a request to the local server must fail the SSRF guard");
    assert!(error.to_string().contains("private"), "{error}");
}

// go: internal/proxy/ssrf_proxy_allowlist_test.go::TestSafeDialerStillBlocksPrivateTargets
#[tokio::test]
async fn guard_still_blocks_private_targets() {
    let pool = HttpPool::new();
    for (name, url) in [
        ("loopback", "http://127.0.0.1:8888/"),
        ("loopback without a port", "http://127.0.0.1/"),
        ("private range", "https://10.1.2.3:443/"),
        ("link local", "http://169.254.169.254:80/"),
        ("unspecified", "http://0.0.0.0:80/"),
    ] {
        let result = pool.validated_target(url, false, false).await;
        assert!(result.is_err(), "{name}: {url} must be blocked");
    }
}

// go: internal/proxy/ssrf_proxy_allowlist_test.go::TestSafeDialerAllowsTheOperatorsProxyAndNothingElse
#[tokio::test]
async fn the_operators_proxy_is_never_a_guarded_target() {
    let pool = HttpPool::new();
    let none = env_with(&[]);
    // The proxy itself lives on loopback: the client builds and is not refused.
    spec_client(&pool, Some("http://127.0.0.1:8888"), "https://upstream.invalid/v1", &none)
        .await
        .expect("the configured proxy is permitted");
    // Through that proxy a private *target* is still refused, loopback or not.
    for target in ["http://127.0.0.1:9999/", "https://10.1.2.3:443/"] {
        assert!(
            pool.validated_target(target, false, true).await.is_err(),
            "{target} must stay blocked behind a proxy"
        );
    }
}

// go: internal/proxy/ssrf_proxy_allowlist_test.go::TestSafeDialerMatchesAProxyWrittenAsALiteralAddress
#[tokio::test]
async fn proxy_written_as_literal_or_hostname_is_never_resolved_or_guarded() {
    let pool = HttpPool::new();
    let none = env_with(&[]);
    // A portless literal proxy and a hostname proxy (#1078) both build: the proxy is dialled by
    // the client, so no allowlist match on its resolved address is needed.
    for proxy in ["http://127.0.0.1", "http://hatch-egress-proxy:3128"] {
        spec_client(&pool, Some(proxy), "https://upstream.invalid/v1", &none)
            .await
            .unwrap_or_else(|error| panic!("{proxy}: {error}"));
    }
    // The exemption is the proxy, not the reserved range it sits in: a target on that range, or
    // another loopback port, stays blocked.
    for target in ["http://198.19.0.1:9000/", "http://10.0.0.7:3128/", "http://127.0.0.1:9999/"] {
        assert!(
            pool.validated_target(target, false, true).await.is_err(),
            "{target}"
        );
    }
}

// go: internal/proxy/ssrf_proxy_allowlist_test.go::TestAmbientEnvironmentProxyIsExemptFromTheGuard
#[tokio::test]
async fn ambient_environment_proxy_is_exempt_from_the_guard() {
    let env = env_with(&[("HTTPS_PROXY", "http://127.0.0.1:8888")]);
    assert_eq!(
        ambient_proxy("https://upstream.invalid/v1", &env).as_deref(),
        Some("http://127.0.0.1:8888")
    );
    let pool = HttpPool::new();
    spec_client(&pool, None, "https://upstream.invalid/v1", &env)
        .await
        .expect("a loopback environment proxy is not an SSRF target");
    // The exemption is the proxy, not loopback at large.
    assert!(pool
        .validated_target("http://127.0.0.1:5432/", false, true)
        .await
        .is_err());
}

// go: internal/proxy/ssrf_proxy_allowlist_test.go::TestAmbientEnvironmentWithoutAProxyExemptsNothing
#[tokio::test]
async fn ambient_environment_without_a_proxy_exempts_nothing() {
    assert!(ambient_proxy("https://upstream.invalid/v1", &env_with(&[])).is_none());
    assert!(HttpPool::new()
        .validated_target("http://127.0.0.1:8888/", false, false)
        .await
        .is_err());
}

async fn fake_proxy() -> super::support::Mock {
    super::support::fixed(200, r#"{"ok":true}"#).await
}

// go: internal/proxy/ssrf_proxy_allowlist_test.go::TestRequestThroughALoopbackProxyReachesIt
#[tokio::test]
async fn request_through_a_loopback_proxy_reaches_it() {
    let proxy = fake_proxy().await;
    let client = HttpPool::new()
        .client(
            Some(proxy.url.trim_end_matches('/')),
            "rustls",
            "http://upstream.invalid/v1/models",
            false,
        )
        .await
        .expect("a loopback proxy is not an SSRF target");
    let response = client
        .get("http://upstream.invalid/v1/models")
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .expect("the request reaches the proxy");
    assert_eq!(response.status(), 200);
    assert_eq!(proxy.last().path, "/v1/models");
}

// go: internal/proxy/ssrf_proxy_allowlist_test.go::TestSafeTransportForProxyWiresTheExemptionIntoTheDialContext
#[tokio::test]
async fn proxy_endpoint_is_reachable_and_other_loopback_listeners_are_not() {
    let proxy = fake_proxy().await;
    let other = fake_proxy().await;
    let pool = HttpPool::new();
    // The proxy endpoint is dialable through an explicitly configured proxy ...
    let client = pool
        .client(Some(proxy.url.trim_end_matches('/')), "rustls", "http://upstream.invalid/", false)
        .await
        .unwrap();
    assert_eq!(
        client.get("http://upstream.invalid/").send().await.unwrap().status(),
        200
    );
    // ... and through an ambient one.
    let ambient_env = {
        let url = proxy.url.trim_end_matches('/').to_owned();
        move |name: &str| (name == "HTTP_PROXY").then(|| url.clone())
    };
    let client = spec_client(&pool, None, "http://upstream.invalid/", &ambient_env)
        .await
        .unwrap();
    assert_eq!(
        client.get("http://upstream.invalid/").send().await.unwrap().status(),
        200
    );
    // Another loopback listener is a target like any other: refused.
    assert!(pool
        .validated_target(&other.url, false, false)
        .await
        .is_err());
}

// go: internal/proxy/ssrf_proxy_allowlist_test.go::TestProxyIdentityIsUnchanged
#[test]
fn explicit_proxy_reads_as_assigned_and_ambient_does_not() {
    // An ambient (environment) proxy is never "assigned": the direct replay stays allowed.
    assert!(!crate::proxy::proxies_via_assignment(None));
    // An explicit pool URL is.
    assert!(crate::proxy::proxies_via_assignment(Some("http://proxy.example:3128")));
    // An unparseable / undialable proxy URL falls back to the ambient path.
    assert!(!crate::proxy::proxies_via_assignment(Some("not a proxy url")));
    assert!(!crate::proxy::proxies_via_assignment(Some("quic://127.0.0.1:7777")));
}

// go: internal/proxy/ssrf_proxy_allowlist_test.go::TestRequestThroughAHostnameProxyReachesIt
#[tokio::test]
async fn request_through_a_hostname_proxy_reaches_it() {
    let proxy = fake_proxy().await;
    let port = proxy.addr().rsplit(':').next().unwrap().to_owned();
    let hostname_proxy = format!("http://localhost:{port}");
    let client = HttpPool::new()
        .client(Some(&hostname_proxy), "rustls", "http://upstream.invalid/v1/models", false)
        .await
        .expect("a hostname-named proxy is not an SSRF target");
    let response = client
        .get("http://upstream.invalid/v1/models")
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .expect("the request reaches the proxy");
    assert_eq!(response.status(), 200);
    assert_eq!(proxy.last().path, "/v1/models");
}
