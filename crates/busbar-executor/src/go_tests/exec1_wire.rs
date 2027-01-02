//! Ports of the Go request-wire tests: gzip request bodies, identity pinning, canonical chat
//! bodies and quota header capture (`internal/proxy/*_test.go`).

use std::{
    io::{Read, Write},
    sync::PoisonError,
};

use busbar_core::ClientFormat;
use busbar_providers::registry::ProviderFormat;
use serde_json::{Value, json};

use super::{
    exec::{drain, exec},
    support::{Mock, Reply, mock},
};
use crate::{
    Executor,
    gzip_request::{TEST_TARGET_HOST, TEST_TARGET_LOCK, reset_latches_for_test},
};

// ---- gzip_identity_test.go ----

const SSE_PAYLOAD: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"},\"finish_reason\":\"stop\"}]}\n\n";

fn gzip_bytes(payload: &str) -> Vec<u8> {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(payload.as_bytes()).unwrap();
    encoder.finish().unwrap()
}

// go: internal/proxy/gzip_identity_test.go::TestDoRequest_UnwrapsGzipDespiteIdentity
#[tokio::test]
async fn do_request_unwraps_gzip_despite_identity() {
    // (name, operator Accept-Encoding, stream, compressed): the stream lanes pin identity themselves.
    for (name, encoding, stream, compressed, payload) in [
        (
            "identity request, gzip response is unwrapped",
            Some("identity"),
            true,
            true,
            SSE_PAYLOAD,
        ),
        (
            "identity request, plain response untouched",
            Some("identity"),
            true,
            false,
            SSE_PAYLOAD,
        ),
        (
            "stream pinned identity, gzip response is unwrapped",
            None,
            true,
            true,
            SSE_PAYLOAD,
        ),
        (
            "transport-negotiated gzip is unwrapped by the client itself",
            None,
            false,
            true,
            r#"{"choices":[{"message":{"role":"assistant","content":"hi"}}]}"#,
        ),
        (
            "explicit identity, non-stream gzip response is unwrapped",
            Some("identity"),
            false,
            true,
            r#"{"choices":[{"message":{"role":"assistant","content":"hi"}}]}"#,
        ),
    ] {
        let upstream = mock(move |_, _| {
            if compressed {
                Reply::new(200, gzip_bytes(payload))
                    .header("content-encoding", "gzip")
                    .header(
                        "content-type",
                        if stream {
                            "text/event-stream"
                        } else {
                            "application/json"
                        },
                    )
            } else {
                Reply::new(200, payload).header("content-type", "text/event-stream")
            }
        })
        .await;
        let mut request = exec(
            "openai",
            "gpt-4o",
            &upstream.url,
            ProviderFormat::OpenAi,
            ClientFormat::Chat,
            json!({"model":"gpt-4o","messages":[{"role":"user","content":"hi"}]}),
            stream,
        );
        if let Some(encoding) = encoding {
            request
                .upstream
                .headers
                .push(("Accept-Encoding".into(), encoding.into()));
        }
        let response = crate::OpenAiExecutor
            .execute(request)
            .await
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        assert!(
            response.headers.get("content-encoding").is_none(),
            "{name}: Content-Encoding must be gone"
        );
        let (body, failed) = drain(response).await;
        assert!(!failed, "{name}: stream failed");
        assert!(
            body.contains(r#""content":"hi""#),
            "{name}: body = {body:?}"
        );
    }
}

// go: internal/proxy/gzip_identity_test.go::TestNewJSONRequest_PinsIdentityForStreams
#[tokio::test]
async fn json_request_pins_identity_for_streams() {
    for (name, stream, operator, want) in [
        ("event stream gets identity", true, None, Some("identity")),
        ("explicit encoding wins", true, Some("br"), Some("br")),
        ("json keeps the transport default", false, None, None),
    ] {
        let upstream = mock(|_, _| {
            Reply::new(200, format!("{SSE_PAYLOAD}data: [DONE]\n\n"))
                .header("content-type", "text/event-stream")
        })
        .await;
        let mut request = exec(
            "openai",
            "gpt-4o-mini",
            &upstream.url,
            ProviderFormat::OpenAi,
            ClientFormat::Chat,
            json!({"model":"gpt-4o-mini","messages":[{"role":"user","content":"hi"}]}),
            stream,
        );
        if let Some(encoding) = operator {
            request.upstream.headers.push(("Accept-Encoding".into(), encoding.into()));
        }
        let _ = crate::OpenAiExecutor.execute(request).await;
        let sent = upstream.requests()[0].headers.get("accept-encoding").and_then(|value| value.to_str().ok()).map(str::to_owned);
        match want {
            Some(want) => assert_eq!(sent.as_deref(), Some(want), "{name}"),
            None => assert_ne!(sent.as_deref(), Some("identity"), "{name}"),
        }
    }
}

// ---- gzip_request_test.go ----

/// Holds the process-wide gzip seam: the loopback host counts as the official origin.
struct GzipTarget(#[allow(dead_code)] std::sync::MutexGuard<'static, ()>);

impl GzipTarget {
    fn new(host: &str) -> Self {
        let target = Self::official();
        *TEST_TARGET_HOST
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(host.to_owned());
        target
    }

    /// No test host: only the real `api.anthropic.com` origin is eligible.
    fn official() -> Self {
        let guard = TEST_TARGET_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *TEST_TARGET_HOST
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;
        reset_latches_for_test();
        Self(guard)
    }
}

impl Drop for GzipTarget {
    fn drop(&mut self) {
        *TEST_TARGET_HOST
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;
    }
}

const MESSAGE: &str = r#"{"id":"msg_1","type":"message","role":"assistant","model":"claude-sonnet-4-5","content":[{"type":"text","text":"ok"}],"stop_reason":"end_turn","usage":{"input_tokens":1,"output_tokens":1}}"#;

fn claude_request(url: &str, padding: usize, system: &str) -> crate::ExecRequest {
    exec(
        "claude",
        "claude-sonnet-4-5",
        url,
        ProviderFormat::Claude,
        ClientFormat::Claude,
        json!({"model":"claude-sonnet-4-5","max_tokens":16,"system":system,"messages":[{"role":"user","content":"x".repeat(padding)}]}),
        false,
    )
}

async fn send(request: crate::ExecRequest) -> crate::ExecResponse {
    crate::ClaudeExecutor
        .execute(request)
        .await
        .expect("executor response")
}

fn gunzip(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    flate2::read::GzDecoder::new(bytes)
        .read_to_end(&mut out)
        .expect("gunzip");
    out
}

#[expect(dead_code, reason = "shared mock helper retained for upcoming wire parity cases")]
fn last_body(upstream: &Mock) -> Vec<u8> {
    upstream.requests().last().expect("a request").body.clone()
}

fn ok_server() -> impl Fn(usize, &super::support::Recorded) -> Reply {
    |_, _| Reply::new(200, MESSAGE).header("content-type", "application/json")
}

// go: internal/proxy/gzip_request_test.go::TestDoRequestWithGzip_compressesLargeAnthropicBody
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn gzip_compresses_large_anthropic_body() {
    let upstream = mock(ok_server()).await;
    let _target = GzipTarget::new("127.0.0.1");
    send(claude_request(&upstream.url, 8192, "sys")).await;

    let seen = upstream.requests().pop().expect("request");
    assert_eq!(seen.header("content-encoding"), "gzip");
    let got = gunzip(&seen.body);
    let trimmed = got.trim_ascii_end();
    let parsed: Value = serde_json::from_slice(trimmed)
        .expect("gunzipped body is JSON once the padding is trimmed");
    assert_eq!(
        parsed["messages"][0]["content"].as_str().map(str::len),
        Some(8192)
    );
    assert_eq!(
        seen.header("content-length"),
        seen.body.len().to_string(),
        "Content-Length must match the compressed bytes"
    );
}

// go: internal/proxy/gzip_request_test.go::TestDoRequestWithGzip_skipsSmallAndForeignHosts
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn gzip_skips_small_and_foreign_hosts() {
    let small = mock(ok_server()).await;
    let _target = GzipTarget::new("127.0.0.1");
    send(claude_request(&small.url, 100, "sys")).await;
    assert_eq!(
        small.requests()[0].header("content-encoding"),
        "",
        "a small body stays identity"
    );

    *TEST_TARGET_HOST
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = Some("api.anthropic.com".into());
    let other = mock(ok_server()).await;
    send(claude_request(&other.url, 8192, "sys")).await;
    assert_eq!(
        other.requests()[0].header("content-encoding"),
        "",
        "a foreign host stays identity"
    );
}

// go: internal/proxy/gzip_request_test.go::TestDoRequestWithGzip_signedBodyHasNoPadding
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn gzip_signed_body_has_no_padding() {
    let upstream = mock(ok_server()).await;
    let _target = GzipTarget::new("127.0.0.1");
    send(claude_request(&upstream.url, 8192, "cch=abcde;")).await;
    let seen = upstream.requests().pop().expect("request");
    assert_eq!(seen.header("content-encoding"), "gzip");
    let got = gunzip(&seen.body);
    assert_eq!(
        got.last(),
        Some(&b'}'),
        "a signed body must not carry padding"
    );

    let reject = mock(|_, _| Reply::new(415, "{}")).await;
    for want_calls in [2, 3] {
        // First rejection retries identity; the next call skips gzip.
        send(claude_request(&reject.url, 8192, "cch=abcde;")).await;
        let last = reject.requests().pop().expect("request");
        assert_eq!(
            (reject.hits(), last.header("content-encoding")),
            (want_calls, ""),
            "signed identity replay"
        );
        assert_eq!(
            last.body, got,
            "signed identity replay must carry the signed bytes unchanged"
        );
    }
}

// go: internal/proxy/gzip_request_test.go::TestDoRequestWithGzip_proxiedClientStaysIdentity
#[test]
#[allow(clippy::await_holding_lock)]
fn gzip_proxied_client_stays_identity() {
    let _target = GzipTarget::new("127.0.0.1");
    let headers = http::HeaderMap::new();
    let url = "http://127.0.0.1:1234/v1/messages";
    assert!(
        crate::gzip_request::eligible(url, None, &headers, 8192),
        "a direct client gzips"
    );
    assert!(
        !crate::gzip_request::eligible(url, Some("http://127.0.0.1:1"), &headers, 8192),
        "a proxied client must not gzip its request body"
    );
}

// go: internal/proxy/gzip_request_test.go::TestDoRequestWithGzip_resendsUncompressedOnceAndLatches
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn gzip_resends_uncompressed_once_and_latches() {
    for (name, status, headers, body) in [
        ("415 unsupported media type", 415u16, vec![], ""),
        (
            "403 from a non-Anthropic origin",
            403,
            vec![("content-type", "application/json")],
            r#"{"error":{"message":"blocked"}}"#,
        ),
        (
            "400 from Anthropic naming a JSON parse failure",
            400,
            vec![("request-id", "req_123")],
            r#"{"error":{"message":"The request body is not valid JSON"}}"#,
        ),
    ] {
        let upstream = mock(move |_, _| {
            headers
                .iter()
                .fold(Reply::new(status, body), |reply, (key, value)| {
                    reply.header(key, value)
                })
        })
        .await;
        let _target = GzipTarget::new("127.0.0.1");

        let first = send(claude_request(&upstream.url, 8192, "sys")).await;
        assert_eq!(first.status, status, "{name}");
        let requests = upstream.requests();
        assert_eq!(requests.len(), 2, "{name}: gzip then identity");
        assert_eq!(requests[0].header("content-encoding"), "gzip", "{name}");
        let resent = &requests[1];
        assert_eq!(
            resent.header("content-encoding"),
            "",
            "{name}: resent Content-Encoding"
        );
        assert_eq!(
            gunzip(&requests[0].body).trim_ascii_end(),
            resent.body.as_slice(),
            "{name}: resent body is the original uncompressed bytes"
        );

        let second = send(claude_request(&upstream.url, 8192, "sys")).await;
        assert_eq!(second.status, status, "{name}");
        let requests = upstream.requests();
        assert_eq!(requests.len(), 3, "{name}: after the latch");
        assert_eq!(
            requests[2].header("content-encoding"),
            "",
            "{name}: latched Content-Encoding"
        );
        assert_eq!(
            requests[2].body, resent.body,
            "{name}: latched body is the original uncompressed bytes"
        );
    }
}

// go: internal/proxy/gzip_request_test.go::TestDoRequestWithGzip_realAnthropicValidationErrorIsNotResent
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn gzip_real_anthropic_validation_error_is_not_resent() {
    let upstream = mock(|_, _| {
        Reply::new(400, r#"{"error":{"message":"model: field required"}}"#)
            .header("request-id", "req_456")
            .header("content-type", "application/json")
    })
    .await;
    let _target = GzipTarget::new("127.0.0.1");
    let response = send(claude_request(&upstream.url, 8192, "sys")).await;
    assert_eq!(response.status, 400);
    assert_eq!(upstream.hits(), 1, "no resend for a validation error");
}

// go: internal/proxy/gzip_request_test.go::TestDoRequestWithGzip_envOptOutDisables
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn gzip_env_opt_out_disables() {
    let upstream = mock(ok_server()).await;
    let _target = GzipTarget::new("127.0.0.1");
    // The lock above serialises every reader of this variable.
    unsafe { std::env::set_var("OMNIROUTE_GZIP_REQUEST_BODIES", "0") };
    send(claude_request(&upstream.url, 8192, "sys")).await;
    unsafe { std::env::remove_var("OMNIROUTE_GZIP_REQUEST_BODIES") };
    assert_eq!(
        upstream.requests()[0].header("content-encoding"),
        "",
        "the env off switch must disable gzip"
    );
}

// go: internal/proxy/gzip_request_test.go::TestIsGzipEligibleHost
#[test]
#[allow(clippy::await_holding_lock)]
fn gzip_eligible_host() {
    let _target = GzipTarget::official();
    let headers = http::HeaderMap::new();
    for (url, want) in [
        ("https://api.anthropic.com/v1/messages", true),
        ("https://API.ANTHROPIC.COM:443/v1/messages", true),
        ("https://api.anthropic.com:8443/v1/messages", false),
        ("https://evil.api.anthropic.com/v1/messages", false),
        ("https://api.anthropic.com.evil.test/v1/messages", false),
        ("https://example.com/v1/messages", false),
    ] {
        assert_eq!(
            crate::gzip_request::eligible(url, None, &headers, 8192),
            want,
            "{url}"
        );
    }
}

// ---- deterministic_body_test.go ----

// go: internal/proxy/deterministic_body_test.go::TestCanonicalChatBody_SortsMapKeys
#[test]
fn canonical_chat_body_sorts_map_keys() {
    let body = json!({"model":"deepseek-chat","messages":[{"role":"user","content":"hi"}],"stream":true,"zz_last":1,"aa_first":2});
    let out = crate::deterministic_body::canonical_chat_body(body).to_string();
    assert!(
        out.find(r#""aa_first""#).expect("aa_first missing")
            < out.find(r#""model""#).expect("model missing"),
        "expected aa_first before model, got: {out}"
    );
    assert!(out.contains(r#""stream""#), "stream missing: {out}");
}

// go: internal/proxy/deterministic_body_test.go::TestCanonicalChatBody_DeterministicAcrossCalls
#[test]
fn canonical_chat_body_deterministic_across_calls() {
    let body: Value = serde_json::from_str(r#"{"model":"gpt-4o","messages":[{"role":"user","content":"x"}],"tools":[{"type":"function"}],"temperature":0.7}"#).unwrap();
    let first = crate::deterministic_body::canonical_chat_body(body.clone()).to_string();
    for iteration in 0..50 {
        assert_eq!(
            crate::deterministic_body::canonical_chat_body(body.clone()).to_string(),
            first,
            "iteration {iteration}"
        );
    }
}

// go: internal/proxy/deterministic_body_test.go::TestCanonicalChatBody_NonChatBypassed
#[test]
fn canonical_chat_body_non_chat_bypassed() {
    for (name, body) in [
        (
            "oauth token post",
            r#"{"refreshToken":"x","grant_type":"refresh_token"}"#,
        ),
        (
            "gemini payload",
            r#"{"contents":[{"parts":[{"text":"hi"}]}]}"#,
        ),
        ("model only", r#"{"model":"gpt-4o"}"#),
        ("messages only", r#"{"messages":[{"role":"user"}]}"#),
    ] {
        let value: Value = serde_json::from_str(body).unwrap();
        assert_eq!(
            crate::deterministic_body::canonical_chat_body(value.clone()),
            value,
            "{name}"
        );
        assert_eq!(
            crate::deterministic_body::canonical_chat_body(value).to_string(),
            serde_json::to_string(&serde_json::from_str::<Value>(body).unwrap()).unwrap(),
            "{name}"
        );
    }
}

// go: internal/proxy/deterministic_body_test.go::TestCanonicalChatBody_SemanticEquivalence
#[test]
fn canonical_chat_body_semantic_equivalence() {
    let body =
        json!({"stream":true,"model":"deepseek-chat","messages":[{"role":"user","content":"hi"}]});
    let out = crate::deterministic_body::canonical_chat_body(body.clone()).to_string();
    assert!(
        out.contains(r#""model":"deepseek-chat""#) && out.contains(r#""stream":true"#),
        "semantic content lost: {out}"
    );
    assert!(out.contains(r#""messages""#), "messages missing: {out}");
    assert_eq!(serde_json::from_str::<Value>(&out).unwrap(), body);
}

// ---- header_quota_capture_test.go ----

// `megaseek` is the registry provider configured with the same x-quota-* header names as the Go test.
fn quota_request(url: &str, provider: &str, connection_id: &str) -> crate::ExecRequest {
    let mut request = exec(
        provider,
        "gpt-4o",
        url,
        ProviderFormat::OpenAi,
        ClientFormat::Chat,
        json!({"model":"gpt-4o","messages":[{"role":"user","content":"hi"}]}),
        false,
    );
    request.connection_id = connection_id.into();
    request
}

// go: internal/proxy/header_quota_capture_test.go::TestForwardOpenAI_CapturesQuotaHeadersOnSuccess
#[tokio::test]
async fn forward_openai_captures_quota_headers_on_success() {
    let upstream = mock(|_, _| {
        Reply::new(
            200,
            r#"{"choices":[{"message":{"role":"assistant","content":"ok"}}]}"#,
        )
        .header("x-quota-limit", "1000")
        .header("x-quota-used", "250")
        .header("x-quota-reset", "1795910400")
        .header("content-type", "application/json")
    })
    .await;
    let response = crate::OpenAiExecutor
        .execute(quota_request(
            &upstream.url,
            "megaseek",
            "exec1-conn-success",
        ))
        .await
        .expect("response");
    assert_eq!(response.status, 200);
    let snapshot =
        busbar_resilience::headerquota::snapshot_for("exec1-conn-success").expect("quota snapshot");
    assert_eq!((snapshot.total, snapshot.used), (1000.0, 250.0));
    busbar_resilience::headerquota::clear("exec1-conn-success");
}

// go: internal/proxy/header_quota_capture_test.go::TestForwardOpenAI_CapturesQuotaHeadersOnError
#[tokio::test]
async fn forward_openai_captures_quota_headers_on_error() {
    let upstream = mock(|_, _| {
        Reply::new(429, r#"{"error":{"type":"insufficient_quota"}}"#)
            .header("x-quota-limit", "1000")
            .header("x-quota-used", "1000")
            .header("x-quota-remaining", "0")
            .header("x-quota-reset", "1795910400")
    })
    .await;
    let response = crate::OpenAiExecutor
        .execute(quota_request(&upstream.url, "megaseek", "exec1-conn-429"))
        .await
        .expect("a 429 is an answer");
    assert_eq!(response.status, 429, "a 429 must still be reported");
    let snapshot =
        busbar_resilience::headerquota::snapshot_for("exec1-conn-429").expect("the 429 reading");
    assert_eq!((snapshot.total, snapshot.used), (1000.0, 1000.0));
    busbar_resilience::headerquota::clear("exec1-conn-429");
}

// go: internal/proxy/header_quota_capture_test.go::TestForwardOpenAI_NoCaptureWithoutOptIn
#[tokio::test]
async fn forward_openai_no_capture_without_opt_in() {
    let upstream = mock(|_, _| {
        Reply::new(
            200,
            r#"{"choices":[{"message":{"role":"assistant","content":"ok"}}]}"#,
        )
        .header("x-quota-limit", "1000")
        .header("content-type", "application/json")
    })
    .await;
    // No stamped connection: nothing to key the reading under.
    crate::OpenAiExecutor
        .execute(quota_request(&upstream.url, "megaseek", ""))
        .await
        .expect("response");
    assert!(
        busbar_resilience::headerquota::snapshot_for("").is_none(),
        "capture happened without a stamped connection"
    );
    // A provider without configured header names never captures.
    crate::OpenAiExecutor
        .execute(quota_request(&upstream.url, "openai", "exec1-conn-nooptin"))
        .await
        .expect("response");
    assert!(
        busbar_resilience::headerquota::snapshot_for("exec1-conn-nooptin").is_none(),
        "capture happened without configured header names"
    );
}

// ---- codex_headers_test.go ----

fn codex_request(url: &str, session_id: &str, psd: Value) -> crate::ExecRequest {
    let mut request = exec(
        "codex",
        "gpt-5",
        url,
        ProviderFormat::OpenAiResponses,
        ClientFormat::Responses,
        json!({"model":"gpt-5","input":"hi"}),
        false,
    );
    request.session_id = session_id.into();
    for (key, value) in psd.as_object().into_iter().flatten() {
        request.conn_data.insert(key.clone(), value.clone());
    }
    request
}

// go: internal/proxy/codex_headers_test.go::TestForwardCodex_sendsChatGPTAccountHeader
#[tokio::test]
async fn forward_codex_sends_chatgpt_account_header() {
    for (name, psd, want) in [
        (
            "account id from providerSpecificData",
            json!({"chatgptAccountId":"acct-1"}),
            Some("acct-1"),
        ),
        (
            "account id from workspaceId fallback",
            json!({"workspaceId":"ws-1"}),
            Some("ws-1"),
        ),
        (
            "account id from accountId fallback",
            json!({"accountId":"acc-1"}),
            Some("acc-1"),
        ),
        (
            "workspaceId preferred over chatgptAccountId",
            json!({"workspaceId":"ws-primary","chatgptAccountId":"acct-secondary"}),
            Some("ws-primary"),
        ),
        (
            "present alongside the plan type",
            json!({"chatgptAccountId":"acct-2","chatgptPlanType":"pro"}),
            Some("acct-2"),
        ),
        (
            "empty account id is omitted",
            json!({"chatgptAccountId":""}),
            None,
        ),
        (
            "non-string account id is omitted",
            json!({"chatgptAccountId":42}),
            None,
        ),
        ("no providerSpecificData", json!({}), None),
    ] {
        let upstream = mock(|_, _| Reply::new(200, "")).await;
        let _ = crate::providers::codex::CodexExecutor
            .execute(codex_request(&upstream.url, "", psd))
            .await;
        let seen = upstream
            .requests()
            .pop()
            .expect("the upstream saw a request");
        let values: Vec<&str> = seen
            .headers
            .get_all("chatgpt-account-id")
            .iter()
            .filter_map(|value| value.to_str().ok())
            .collect();
        assert_eq!(values.first().copied(), want, "{name}: {values:?}");
        assert!(
            values.len() <= 1,
            "{name}: the header must not repeat: {values:?}"
        );
    }
}

// go: internal/proxy/codex_headers_test.go::TestForwardCodex_sendsSessionIDHeader
#[tokio::test]
async fn forward_codex_sends_session_id_header() {
    for (name, session, psd, want) in [
        (
            "explicit session ID is forwarded",
            "sess-alpha",
            json!({}),
            "sess-alpha",
        ),
        (
            "connectionId fallback when session ID is empty",
            "",
            json!({"connectionId":"cx-conn-99"}),
            "cx-conn-99",
        ),
        (
            "default fallback when both are empty",
            "",
            json!({}),
            "default",
        ),
    ] {
        let upstream = mock(|_, _| Reply::new(200, "")).await;
        let _ = crate::providers::codex::CodexExecutor
            .execute(codex_request(&upstream.url, session, psd))
            .await;
        let seen = upstream
            .requests()
            .pop()
            .expect("the upstream saw a request");
        assert_eq!(seen.header("session_id"), want, "{name}");
    }
}

// ---- openai_default_headers_test.go / header_overrides_coverage_test.go ----

// go: internal/proxy/openai_default_headers_test.go::TestForwardOpenAI_defaultHeadersMatchNode
#[tokio::test]
async fn forward_openai_default_headers_match_node() {
    // The registry's static headers and the operator's Custom Headers reach the executor as one
    // list, so the Go "static" and "overrides" cases are the same input here.
    let encoding = |name: &'static str, value: &'static str| vec![(name, value)];
    for (name, extra, stream, want_agent, want_accept, want_encoding) in [
        ("defaults when unset", vec![], false, "node", "*/*", "gzip"),
        (
            "operator values win",
            vec![("User-Agent", "custom-ua"), ("Accept", "application/json")],
            false,
            "custom-ua",
            "application/json",
            "gzip",
        ),
        (
            "lowercase operator values win",
            vec![("user-agent", "custom-ua"), ("accept", "application/json")],
            false,
            "custom-ua",
            "application/json",
            "gzip",
        ),
        (
            "streaming asks for event-stream",
            vec![],
            true,
            "node",
            "text/event-stream",
            "identity",
        ),
        (
            "streaming keeps an operator encoding",
            encoding("Accept-Encoding", "gzip"),
            true,
            "node",
            "text/event-stream",
            "gzip",
        ),
        (
            "streaming keeps a lowercase operator encoding",
            encoding("accept-encoding", "br"),
            true,
            "node",
            "text/event-stream",
            "br",
        ),
    ] {
        let upstream = mock(|_, _| Reply::new(200, "")).await;
        let mut request = exec(
            "openai",
            "gpt-4o",
            &upstream.url,
            ProviderFormat::OpenAi,
            ClientFormat::Chat,
            json!({"model":"gpt-4o","messages":[{"role":"user","content":"hi"}]}),
            stream,
        );
        request.upstream.headers = extra
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value.to_owned()))
            .collect();
        let _ = crate::OpenAiExecutor.execute(request).await;
        let seen = upstream.requests().pop().expect("request");
        assert_eq!(seen.header("user-agent"), want_agent, "{name}: User-Agent");
        assert_eq!(seen.header("accept"), want_accept, "{name}: Accept");
        // The HTTP client advertises its own codec list ("gzip, br"); the Go transport sent bare "gzip".
        assert!(
            seen.header("accept-encoding")
                .split(',')
                .any(|token| token.trim() == want_encoding),
            "{name}: Accept-Encoding = {:?}",
            seen.header("accept-encoding")
        );
    }
}

// go: internal/proxy/header_overrides_coverage_test.go::TestHeaderOverridesReachEveryForwarder
#[tokio::test]
async fn header_overrides_reach_every_forwarder() {
    let body = json!({"model":"gemini-2.5-pro","messages":[{"role":"user","content":"hi"}]});
    for (name, provider, format, run_gemini) in [
        ("ForwardOpenAI", "openai", ProviderFormat::OpenAi, false),
        (
            "ForwardGemini",
            "gemini",
            ProviderFormat::GeminiNative,
            true,
        ),
    ] {
        let upstream = mock(|_, _| Reply::new(200, "")).await;
        let mut request = exec(
            provider,
            "gemini-2.5-pro",
            &upstream.url,
            format,
            ClientFormat::Chat,
            body.clone(),
            false,
        );
        request.upstream.headers = vec![("X-Operator-Trace".into(), "abc123".into())];
        let _ = if run_gemini {
            crate::GeminiExecutor.execute(request).await
        } else {
            crate::OpenAiExecutor.execute(request).await
        };
        let seen = upstream
            .requests()
            .pop()
            .unwrap_or_else(|| panic!("{name}: upstream received no request"));
        assert_eq!(seen.header("x-operator-trace"), "abc123", "{name}");
    }
}

// go: internal/proxy/header_overrides_coverage_test.go::TestHeaderOverridesCaseVariantWinsOnGeminiLane
#[tokio::test]
async fn header_overrides_case_variant_wins_on_gemini_lane() {
    let upstream = mock(|_, _| Reply::new(200, "")).await;
    let mut request = exec(
        "gemini",
        "gemini-2.5-pro",
        &upstream.url,
        ProviderFormat::GeminiNative,
        ClientFormat::Chat,
        json!({"model":"gemini-2.5-pro","messages":[{"role":"user","content":"hi"}]}),
        false,
    );
    request.upstream.headers = vec![("user-agent".into(), "operator-ua/1.0".into())];
    let _ = crate::GeminiExecutor.execute(request).await;
    let seen = upstream
        .requests()
        .pop()
        .expect("upstream received no request");
    assert_eq!(
        seen.header("user-agent"),
        "operator-ua/1.0",
        "the operator override must beat the lane default"
    );
}
