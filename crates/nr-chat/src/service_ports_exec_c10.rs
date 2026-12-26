//! Go `upstream_headers_test.go`: which upstream response headers reach the client.

use axum::http::HeaderMap;

use super::*;

/// The headers a client sees for an upstream answer carrying `upstream`.
fn forwarded(upstream: &[(&str, &str)]) -> HeaderMap {
    let mut headers = HeaderMap::new();
    for (name, value) in upstream {
        headers.append(
            axum::http::HeaderName::from_bytes(name.as_bytes()).unwrap(),
            value.parse().expect("header value"),
        );
    }
    response_to_http(ExecResponse {
        status: 429,
        headers,
        body: ExecBody::Buffered(bytes::Bytes::from_static(b"{}")),
        metrics: Default::default(),
    })
    .headers()
    .clone()
}

fn value<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
    headers.get(name).and_then(|value| value.to_str().ok()).unwrap_or("")
}

// go: internal/proxy/executor/upstream_headers_test.go::TestForwardUpstreamResponseHeaders
#[test]
fn retry_and_rate_limit_headers_reach_the_client_and_secrets_stay_behind() {
    let headers = forwarded(&[
        ("retry-after", "30"),
        ("x-should-retry", "true"),
        ("anthropic-ratelimit-requests-remaining", "17"),
        ("anthropic-ratelimit-unified-status", "allowed"),
        ("anthropic-ratelimit-unified-reset", "2026-01-01T00:00:00Z"),
        // Not ours to forward: hop-by-hop, auth and content headers stay internal.
        ("set-cookie", "secret=1"),
        ("x-request-id", "upstream-id"),
        ("content-length", "42"),
    ]);
    for (name, want) in [
        ("retry-after", "30"),
        ("x-should-retry", "true"),
        ("anthropic-ratelimit-requests-remaining", "17"),
        ("anthropic-ratelimit-unified-status", "allowed"),
        ("anthropic-ratelimit-unified-reset", "2026-01-01T00:00:00Z"),
    ] {
        assert_eq!(value(&headers, name), want, "{name}");
    }
    for name in ["set-cookie", "x-request-id", "content-length"] {
        assert_eq!(value(&headers, name), "", "{name} should not have been forwarded");
    }
}

// go: internal/proxy/executor/upstream_headers_test.go::TestForwardUpstreamResponseHeaders_NilSafe
#[test]
fn an_upstream_without_headers_forwards_nothing() {
    // Go's nil writer/header cannot be expressed: the empty header set is the Rust equivalent.
    let headers = forwarded(&[]);
    assert_eq!(value(&headers, "retry-after"), "", "an empty upstream should forward nothing");
}

// go: internal/proxy/executor/upstream_headers_test.go::TestForwardUpstreamResponseHeaders_SlowMode
#[test]
fn claude_slow_mode_headers_are_forwarded() {
    let headers = forwarded(&[
        ("anthropic-usage-limit", "slow"),
        ("anthropic-ratelimit-unified-slow-status", "active"),
        ("anthropic-ratelimit-unified-reset", "1700000000"),
        ("retry-after", "30"),
        ("x-unrelated", "ignore"),
    ]);
    assert_eq!(value(&headers, "anthropic-usage-limit"), "slow");
    assert_eq!(value(&headers, "anthropic-ratelimit-unified-slow-status"), "active");
    assert_eq!(value(&headers, "retry-after"), "30");
    assert_eq!(value(&headers, "x-unrelated"), "", "unexpected header forwarded");
}
