//! Go `provider_timeout_test.go` and `provider_retry_policy_test.go`.

use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::Response;
use bytes::Bytes;
use futures::StreamExt;
use busbar_db::repo::{ProviderLimits, RequestMemo};
use serde_json::{Value, json};

use crate::common::{Fixture, Reply, call, chat, fixture, spawn_mock};

/// A scripted streaming upstream: `body` builds the SSE byte stream for every request.
async fn spawn_sse(
    body: impl Fn() -> Body + Clone + Send + Sync + 'static,
) -> String {
    let app = Router::new().fallback(move || {
        let body = body();
        async move {
            let mut response = Response::new(body);
            *response.status_mut() = StatusCode::OK;
            response
                .headers_mut()
                .insert(header::CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));
            response
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    tokio::spawn(async move { axum::serve(listener, app).await.expect("serve") });
    format!("http://{address}")
}

fn chunk(text: &str) -> Bytes {
    Bytes::from(format!(
        "data: {{\"id\":\"c1\",\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"{text}\"}}}}]}}\n\n"
    ))
}

/// One custom node, one active connection under it and the stored `upstreamTimeoutMs`.
fn seed_timed_node(f: &Fixture, node: &str, url: &str, timeout_ms: i64) {
    let data = json!({"prefix": node, "apiType": "openai-compatible", "baseUrl": url});
    f.repo
        .create_provider_node(node, Some("openai-compatible"), Some(node), data.as_object().unwrap())
        .expect("create node");
    f.upstream_conn(node, &format!("conn-{node}"), 1, url);
    if timeout_ms > 0 {
        f.repo
            .set_provider_limits(
                node,
                &ProviderLimits { upstream_timeout_ms: timeout_ms, ..Default::default() },
            )
            .expect("store upstreamTimeoutMs");
    }
}

fn stream_request(model: &str) -> Value {
    json!({"model": model, "stream": true, "messages": [{"role": "user", "content": "hi"}]})
}

// go: internal/handlers/chat/provider_timeout_test.go::TestProviderNodeUpstreamTimeoutBoundsStalledStream
#[tokio::test]
async fn a_stalled_stream_is_cut_by_the_nodes_upstream_timeout() {
    // One frame, then neither more frames nor EOF.
    let url = spawn_sse(|| {
        Body::from_stream(
            futures::stream::once(async { Ok::<_, std::io::Error>(chunk("partial")) })
                .chain(futures::stream::pending()),
        )
    })
    .await;
    let f = fixture();
    seed_timed_node(&f, "node-slow", &url, 250);

    let reply = tokio::time::timeout(
        Duration::from_secs(10),
        call(&f.app(), "/chat/completions", &stream_request("node-slow/fake-model")),
    )
    .await
    .expect("the streamed reply never returned after the node's upstream timeout: the client hangs");
    let (status, _, body) = reply;
    assert_eq!(status.as_u16(), 200, "{body}");
    assert!(!body.contains("[DONE]"), "the stalled stream completed instead of being cut: {body}");
}

// go: internal/handlers/chat/provider_timeout_test.go::TestProviderNodeUpstreamTimeoutKeepsHealthyStreamsAlive
#[tokio::test]
async fn gaps_shorter_than_the_node_timeout_keep_flowing() {
    let url = spawn_sse(|| {
        Body::from_stream(async_stream::stream! {
            for _ in 0..3 {
                yield Ok::<_, std::io::Error>(chunk("x"));
                tokio::time::sleep(Duration::from_millis(80)).await;
            }
            yield Ok(Bytes::from_static(b"data: [DONE]\n\n"));
        })
    })
    .await;
    let f = fixture();
    seed_timed_node(&f, "node-steady", &url, 500);

    let (status, _, body) =
        call(&f.app(), "/chat/completions", &stream_request("node-steady/fake-model")).await;
    assert_eq!(status.as_u16(), 200, "{body}");
    assert!(body.matches("delta").count() >= 3, "healthy stream lost chunks: {body}");
}

// go: internal/handlers/chat/provider_timeout_test.go::TestProviderNodeUpstreamTimeoutBoundsNonStreamCall
#[tokio::test]
async fn a_non_streaming_call_past_the_node_bound_fails_fast() {
    // The upstream never answers.
    let app = Router::new().fallback(|| async {
        std::future::pending::<()>().await;
        Response::new(Body::empty())
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("address"));
    tokio::spawn(async move { axum::serve(listener, app).await.expect("serve") });
    let f = fixture();
    seed_timed_node(&f, "node-late", &url, 250);

    let (status, _, body) = tokio::time::timeout(
        Duration::from_secs(10),
        call(&f.app(), "/chat/completions", &chat("node-late/fake-model")),
    )
    .await
    .expect("the non-streaming reply never returned past the node's upstream timeout");
    assert_ne!(status.as_u16(), 200, "a call past the node's upstream timeout was served: {body}");
}

// go: internal/handlers/chat/provider_timeout_test.go::TestProviderNodeUpstreamTimeoutResolution
#[test]
fn the_node_value_tightens_the_global_bound_and_never_exceeds_it() {
    let f = fixture();
    f.repo
        .create_provider_node(
            "node-nara",
            Some("openai-compatible"),
            Some("Nara"),
            json!({"prefix":"nara","apiType":"openai-compatible","baseUrl":"https://example.test/v1"})
                .as_object()
                .unwrap(),
        )
        .expect("create node");
    let set_global = |ms: i64| {
        f.repo
            .update_settings_raw(&serde_json::Map::from_iter([("totalRequestTimeoutMs".to_owned(), json!(ms))]))
            .expect("global timeout");
    };
    let set_node = |ms: i64| {
        f.repo
            .set_provider_limits("node-nara", &ProviderLimits { upstream_timeout_ms: ms, ..Default::default() })
            .expect("node timeout");
    };
    // Each resolution is its own request: the limits cache is per request.
    let resolve = || f.state.provider_upstream_timeout(&RequestMemo::new(), "node-nara");
    let ms = |value: u64| Some(Duration::from_millis(value));

    set_global(0);
    set_node(0);
    assert_eq!(resolve(), None, "nothing stored inherits the global regime");

    set_global(5_000);
    set_node(0);
    assert_eq!(resolve(), None, "the global governs as before");

    set_global(0);
    set_node(30_000);
    assert_eq!(resolve(), ms(30_000), "node value alone governs");

    set_global(60_000);
    set_node(30_000);
    assert_eq!(resolve(), ms(30_000), "node value tightens the global");

    set_global(60_000);
    set_node(90_000);
    assert_eq!(resolve(), ms(60_000), "a node value may tighten the global, never exceed it");
}

fn retry_policy_settings(f: &Fixture) {
    f.raw_settings(
        r#"{"providerOverrides":{"deepseek":{"retryPolicy":{"attempts":1,"delayMs":10}}}}"#,
    );
}

// go: internal/handlers/chat/provider_retry_policy_test.go::TestComboProviderRetryPolicyCapsMemberRetries
#[tokio::test]
async fn a_combo_members_retry_policy_caps_its_retries() {
    let stalled = spawn_mock(|_, _| {
        Reply::json(503, r#"{"error":{"message":"service unavailable"}}"#)
    })
    .await;
    let healthy = spawn_mock(|_, _| Reply::ok("healthy fallback response")).await;
    let f = fixture();
    f.upstream_conn("deepseek", "conn-ds", 0, &stalled.url);
    f.upstream_conn("groq", "conn-gq", 0, &healthy.url);
    retry_policy_settings(&f);
    f.combo("retry-policy-combo", &["deepseek/deepseek-chat", "groq/qwen3-32b"], "fallback");

    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("retry-policy-combo")).await;
    assert!(
        status.as_u16() == 200 && body.contains("healthy fallback response"),
        "status = {status} body = {body}, want the healthy fallback served"
    );
    // The built-in policy would stall here 1 + 3 times.
    assert_eq!(stalled.hits(), 2, "policy attempts=1 must give 2 stalled calls");
}

// go: internal/handlers/chat/provider_retry_policy_test.go::TestAccountFallbackProviderRetryPolicyCapsRetries
#[tokio::test]
async fn the_account_fallback_path_honours_the_retry_policy() {
    let stalled = spawn_mock(|_, _| {
        Reply::json(503, r#"{"error":{"message":"service unavailable"}}"#)
    })
    .await;
    let f = fixture();
    f.upstream_conn("deepseek", "conn-ds", 0, &stalled.url);
    retry_policy_settings(&f);

    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("deepseek/deepseek-chat")).await;
    assert_ne!(status.as_u16(), 200, "an always-503 upstream must not be served as success: {body}");
    assert_eq!(stalled.hits(), 2, "policy attempts=1 must give 2 stalled calls");
}
