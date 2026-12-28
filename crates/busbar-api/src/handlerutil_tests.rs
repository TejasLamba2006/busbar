use axum::{
    body::to_bytes,
    http::{HeaderMap, HeaderValue, StatusCode},
};
use serde_json::{Value, json};

use crate::{
    handlerutil::{
        extract_session_id, rune_prefix, rune_suffix, set_auth_header,
        ssrf::{is_blocked_host, is_blocked_ipv6_groups, normalize_host, parse_ipv6_to_groups},
        update_model_in_body,
    },
    media::guard::assert_public_url,
};

async fn blocked(url: &str) -> bool {
    assert_public_url(url).await.is_err()
}

// go: internal/handlerutil/ssrf_test.go::TestAssertPublicURL_TrailingDot
#[tokio::test]
async fn assert_public_url_trailing_dot() {
    assert!(
        blocked("http://localhost./").await,
        "localhost. with trailing dot should be blocked"
    );
    assert!(
        !blocked("http://example.com./").await,
        "example.com. is public"
    );
    assert!(blocked("http://foo.internal./").await);
    assert!(blocked("http://foo.local./").await);
}

// go: internal/handlerutil/ssrf_test.go::TestAssertPublicURL_BlockedHostnames
#[tokio::test]
async fn assert_public_url_blocked_hostnames() {
    for url in [
        "http://localhost/",
        "http://ip6-localhost/",
        "http://ip6-loopback/",
    ] {
        assert!(blocked(url).await, "{url}");
    }
}

// go: internal/handlerutil/ssrf_test.go::TestAssertPublicURL_BlockedSuffixes
#[tokio::test]
async fn assert_public_url_blocked_suffixes() {
    for url in [
        "http://foo.internal/",
        "http://bar.local/",
        "http://baz.localhost/",
    ] {
        assert!(blocked(url).await, "{url}");
    }
}

// go: internal/handlerutil/ssrf_test.go::TestAssertPublicURL_PrivateIPv4
#[tokio::test]
async fn assert_public_url_private_ipv4() {
    for url in [
        "http://10.0.0.1/",
        "http://192.168.1.1/",
        "http://172.16.0.5/",
        "http://127.0.0.1/",
        "http://0.0.0.0/",
        "http://100.64.0.1/",
        "http://100.64.255.255/",
        "http://169.254.169.254/",
    ] {
        assert!(blocked(url).await, "{url} should be blocked");
    }
    assert!(!blocked("https://8.8.8.8/").await, "8.8.8.8 should pass");
}

// go: internal/handlerutil/ssrf_test.go::TestAssertPublicURL_IPv6
#[tokio::test]
async fn assert_public_url_ipv6() {
    for url in [
        "http://[::1]/",
        "http://[::]/",
        "http://[fe80::1]/",
        "http://[fc00::1]/",
        "http://[fd00::1]/",
        "http://[::ffff:127.0.0.1]/",
        "http://[::ffff:7f00:1]/",
        "http://[64:ff9b::127.0.0.1]/",
        "http://[64:ff9b::7f00:1]/",
        "http://[::192.168.1.1]/",
    ] {
        assert!(blocked(url).await, "{url} should be blocked (IPv6)");
    }
    assert!(
        !blocked("http://[2607:f8b0:4004:800::200e]/").await,
        "public IPv6 should pass"
    );
}

// go: internal/handlerutil/ssrf_test.go::TestParseIPv6ToGroups
#[test]
fn parse_ipv6_to_groups_validity() {
    for (input, valid) in [
        ("::1", true),
        ("::ffff:127.0.0.1", true),
        ("::ffff:7f00:1", true),
        ("64:ff9b::127.0.0.1", true),
        ("fe80::1", true),
        ("2001:db8::1", true),
        ("invalid:::", false),
        ("::ffff:999.999.999.999", false),
    ] {
        assert_eq!(parse_ipv6_to_groups(input).is_some(), valid, "{input}");
    }
    assert_eq!(
        parse_ipv6_to_groups("::ffff:127.0.0.1"),
        Some([0, 0, 0, 0, 0, 0xffff, 0x7f00, 1])
    );
}

// go: internal/handlerutil/ssrf_test.go::TestIsBlockedIpv6Groups
#[test]
fn is_blocked_ipv6_groups_cases() {
    let blocked = |text: &str| is_blocked_ipv6_groups(&parse_ipv6_to_groups(text).expect(text));
    assert!(blocked("::1"));
    assert!(!blocked("2001:db8::1"));
    assert!(blocked("::ffff:127.0.0.1"));
    assert!(blocked("::ffff:7f00:1"), "hex form");
    assert!(!blocked("2607:f8b0:4004:800::200e"));
}

// go: internal/handlerutil/ssrf_test.go::TestNormalizeHost
#[test]
fn normalize_host_lowercases_and_trims_dots() {
    assert_eq!(normalize_host("LocalHost."), "localhost");
    assert_eq!(normalize_host("EXAMPLE.COM..."), "example.com");
}

// go: internal/handlerutil/ssrf_test.go::TestIsBlockedHost
#[test]
fn is_blocked_host_cases() {
    assert!(is_blocked_host("localhost"));
    assert!(is_blocked_host("foo.internal"));
    assert!(!is_blocked_host("example.com"));
    assert!(is_blocked_host("10.0.0.1"));
    assert!(!is_blocked_host("8.8.8.8"));
}

// go: internal/handlerutil/utf8mask_test.go::TestRunePrefixSuffixRejectsShortInput
#[test]
fn rune_prefix_suffix_cut_on_characters_and_tolerate_short_input() {
    assert_eq!(rune_prefix("abc", 10), "abc");
    assert_eq!(rune_suffix("abc", 10), "abc");
    assert_eq!(rune_prefix("日本語", 2), "日本");
    assert_eq!(rune_suffix("日本語", 2), "本語");
}

// go: internal/handlerutil/handlerutil_test.go::TestWriteJSONError
#[tokio::test]
async fn write_json_error_maps_status_to_type_and_code() {
    for (status, message, want_type, want_code) in [
        (400, "invalid model", "invalid_request_error", "bad_request"),
        (401, "bad key", "authentication_error", "invalid_api_key"),
        (
            404,
            "resource not found",
            "invalid_request_error",
            "model_not_found",
        ),
        (500, "server error", "server_error", "internal_server_error"),
        (429, "slow down", "rate_limit_error", "rate_limit_exceeded"),
        (400, "", "invalid_request_error", "bad_request"),
        (999, "weird", "invalid_request_error", "999"),
    ] {
        let response = busbar_auth::errors::json_error(StatusCode::from_u16(status).unwrap(), message);
        assert_eq!(response.status().as_u16(), status);
        assert_eq!(response.headers()["content-type"], "application/json");
        let body: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        assert_eq!(
            body,
            json!({"error": {"message": message, "type": want_type, "code": want_code}})
        );
    }
}

// go: internal/handlerutil/handlerutil_test.go::TestWriteJSONError_marshalFallback
#[tokio::test]
async fn write_json_error_keeps_the_error_shape() {
    let response = busbar_auth::errors::json_error(StatusCode::BAD_REQUEST, "test");
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert!(body.get("error").is_some());
}

// go: internal/handlerutil/handlerutil_test.go::TestWriteJSON_deterministicMapKeyOrder
#[tokio::test]
async fn write_json_map_keys_are_sorted() {
    use axum::response::IntoResponse;
    let keys = [
        "oa-chat-df0bcbbc|glm-5.3|llm",
        "oa-chat-df0bcbbc|gpt-5.2|llm",
        "oa-chat-df0bcbbc|claude-sonnet-4.5|llm",
        "oa-chat-df0bcbbc|deepseek-v4-flash|llm",
        "oa-chat-df0bcbbc|gemini-3.7-flash|llm",
        "oa-chat-df0bcbbc|qwen3-32b|llm",
        "oa-chat-df0bcbbc|kimi-k3|llm",
        "oa-chat-df0bcbbc|mistral-large|llm",
        "oa-chat-df0bcbbc|llama-4-70b|llm",
        "oa-chat-df0bcbbc|grok-5|llm",
        "oa-chat-df0bcbbc|o4-mini|llm",
        "oa-chat-df0bcbbc|command-a|llm",
    ];
    let mut sorted = keys.to_vec();
    sorted.sort_unstable();
    let want = format!(
        "{{{}}}",
        sorted
            .iter()
            .map(|k| format!("{k:?}:{{\"id\":{k:?},\"type\":\"llm\"}}"))
            .collect::<Vec<_>>()
            .join(",")
    );
    let data = keys
        .iter()
        .map(|k| ((*k).to_owned(), json!({"id": k, "type": "llm"})))
        .collect::<serde_json::Map<_, _>>();
    for _ in 0..25 {
        let response = axum::Json(Value::Object(data.clone())).into_response();
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        assert_eq!(String::from_utf8_lossy(&body), want);
    }
}

// go: internal/handlerutil/handlerutil_test.go::TestUpdateModelInBody
#[test]
fn update_model_in_body_sets_the_model() {
    for (body, model) in [
        (
            r#"{"model":"gpt-3.5-turbo","messages":[{"role":"user","content":"hi"}]}"#,
            "gpt-4",
        ),
        (
            r#"{"messages":[{"role":"user","content":"hi"}]}"#,
            "claude-3",
        ),
        ("{}", "gpt-4"),
    ] {
        let out: Value =
            serde_json::from_slice(&update_model_in_body(body.as_bytes(), model)).unwrap();
        assert_eq!(out["model"], model);
    }
}

// go: internal/handlerutil/handlerutil_test.go::TestUpdateModelInBody_returnsOriginalOnError
#[test]
fn update_model_in_body_returns_original_on_error() {
    for body in ["", "{invalid}", r#"{"model":"#, "not json at all", "null"] {
        assert_eq!(
            update_model_in_body(body.as_bytes(), "gpt-4"),
            body.as_bytes(),
            "{body:?}"
        );
    }
}

// go: internal/handlerutil/handlerutil_test.go::TestSetAuthHeader
#[test]
fn set_auth_header_applies_scheme_and_header_name() {
    for (scheme, key, header, want_name, want) in [
        (
            "bearer",
            "sk-abc123",
            "Authorization",
            "authorization",
            "Bearer sk-abc123",
        ),
        (
            "raw",
            "tgpv1_xyz",
            "Authorization",
            "authorization",
            "tgpv1_xyz",
        ),
        (
            "bearer",
            "sk-abc123",
            "X-API-Key",
            "x-api-key",
            "Bearer sk-abc123",
        ),
        ("raw", "tgpv1_xyz", "X-API-Key", "x-api-key", "tgpv1_xyz"),
        (
            "bearer",
            "sk-abc123",
            "",
            "authorization",
            "Bearer sk-abc123",
        ),
        ("raw", "tgpv1_xyz", "", "authorization", "tgpv1_xyz"),
    ] {
        let mut headers = HeaderMap::new();
        set_auth_header(&mut headers, key, header, scheme);
        assert_eq!(headers[want_name], want, "{scheme}/{header}");
    }
}

// go: internal/handlerutil/handlerutil_test.go::TestSetAuthHeader_defaultScheme
#[test]
fn set_auth_header_unknown_scheme_defaults_to_bearer() {
    let mut headers = HeaderMap::new();
    set_auth_header(&mut headers, "sk-abc123", "Authorization", "unknown");
    assert_eq!(headers["authorization"], "Bearer sk-abc123");
}

// go: internal/handlerutil/handlerutil_test.go::TestExtractSessionID
#[test]
fn extract_session_id_honours_header_priority() {
    let with = |pairs: &[(&'static str, &'static str)]| {
        let mut headers = HeaderMap::new();
        for (name, value) in pairs {
            headers.insert(*name, HeaderValue::from_static(value));
        }
        extract_session_id(&headers)
    };
    assert_eq!(
        with(&[
            ("x-claude-code-session-id", "cc-session-123"),
            ("x-session-id", "generic-session-456")
        ]),
        "cc-session-123"
    );
    assert_eq!(
        with(&[("x-session-id", "generic-session-456")]),
        "generic-session-456"
    );
    assert_eq!(with(&[]), "");
    assert_eq!(
        with(&[("x-opencode-session", "ses_opencode_12345")]),
        "ses_opencode_12345"
    );
    assert_eq!(with(&[("x-session-affinity", "aff_9988")]), "aff_9988");
    assert_eq!(
        with(&[
            ("x-claude-code-session-id", "  "),
            ("x-session-id", " padded ")
        ]),
        "padded"
    );
}

// go: internal/handlerutil/handlerutil_test.go::TestGetString
#[test]
fn get_string_reads_only_strings() {
    let map = json!({"str": "bar", "num": 42});
    let map = map.as_object();
    assert_eq!(busbar_auth::token::get_string(None, "foo"), "");
    assert_eq!(busbar_auth::token::get_string(map, "str"), "bar");
    assert_eq!(busbar_auth::token::get_string(map, "num"), "");
    assert_eq!(busbar_auth::token::get_string(map, "absent"), "");
}
