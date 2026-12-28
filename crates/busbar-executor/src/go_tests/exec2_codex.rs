//! Ports of Codex stream bootstrap, failure and incomplete-turn behavior.

use busbar_core::{ClientFormat, Error};
use busbar_providers::registry::ProviderFormat;
use busbar_translator::StreamTranslator;
use serde_json::{Value, json};

use super::{
    exec::{drain, exec},
    support::{Reply, mock, mock_fixed},
};
use crate::Executor;

mod bootstrap {
    use super::*;
    use crate::codex_bootstrap;
    use bytes::Bytes;
    use futures::{StreamExt, stream};
    use std::time::Instant;

    type RawStream =
        std::pin::Pin<Box<dyn futures::Stream<Item = std::result::Result<Bytes, String>> + Send>>;

    fn source(raw: &'static str) -> RawStream {
        Box::pin(stream::iter(vec![Ok(Bytes::from_static(raw.as_bytes()))]))
    }

    // go: internal/proxy/executor/codex_bootstrap_test.go::TestHandleCodexStream_StartupOverloadFailsOverBeforeCommit
    #[tokio::test]
    async fn startup_overload_fails_before_commit() {
        let raw = "event: response.created\ndata: {\"type\":\"response.created\",\"response\":{\"id\":\"r1\",\"status\":\"in_progress\"}}\n\nevent: response.in_progress\ndata: {\"type\":\"response.in_progress\",\"response\":{\"id\":\"r1\"}}\n\nevent: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"service_unavailable_error\",\"code\":\"server_is_overloaded\",\"message\":\"The inference service is overloaded\"}}\n\n";
        assert!(
            matches!(codex_bootstrap::peek(source(raw), Instant::now()).await, Err(Error::Upstream { status: 503, body }) if body.contains("overloaded"))
        );
    }

    // go: internal/proxy/executor/codex_bootstrap_test.go::TestHandleCodexStream_ModelAtCapacityFailsOverBeforeCommit
    #[tokio::test]
    async fn model_capacity_fails_before_commit() {
        let raw = "data: {\"type\":\"response.created\",\"response\":{\"id\":\"r1\"}}\n\ndata: {\"type\":\"response.failed\",\"response\":{\"id\":\"r1\",\"status\":\"failed\",\"error\":{\"code\":\"model_at_capacity\",\"message\":\"selected model is at capacity\"}}}\n\n";
        assert!(matches!(
            codex_bootstrap::peek(source(raw), Instant::now()).await,
            Err(Error::Upstream { status: 503, .. })
        ));
    }

    // go: internal/proxy/executor/codex_bootstrap_test.go::TestHandleCodexStream_NonOverloadErrorDuringHandshakeStaysInBand
    #[tokio::test]
    async fn non_overload_error_stays_in_stream() {
        let raw = "data: {\"type\":\"response.created\",\"response\":{\"id\":\"r1\"}}\n\ndata: {\"type\":\"error\",\"error\":{\"type\":\"invalid_request_error\",\"message\":\"bad schema\"}}\n\n";
        let output = codex_bootstrap::peek(source(raw), Instant::now())
            .await
            .unwrap()
            .collect::<Vec<_>>()
            .await;
        let bytes: Vec<_> = output
            .into_iter()
            .flatten()
            .flat_map(|chunk| chunk.to_vec())
            .collect();
        assert_eq!(bytes, raw.as_bytes());
    }

    // go: internal/proxy/executor/codex_bootstrap_test.go::TestHandleCodexStream_HandshakeWindowIsBounded
    #[tokio::test]
    async fn handshake_window_is_bounded() {
        let mut raw = String::new();
        for _ in 0..=16 {
            raw.push_str(
                "data: {\"type\":\"response.in_progress\",\"response\":{\"id\":\"r1\"}}\n\n",
            );
        }
        raw.push_str("data: {\"type\":\"response.output_text.delta\",\"delta\":\"hi\"}\n\n");
        let output = codex_bootstrap::peek(
            Box::pin(stream::iter(vec![Ok(Bytes::from(raw.clone()))])),
            Instant::now(),
        )
        .await
        .unwrap()
        .collect::<Vec<_>>()
        .await;
        let bytes: Vec<_> = output
            .into_iter()
            .flatten()
            .flat_map(|chunk| chunk.to_vec())
            .collect();
        assert!(bytes.windows(2).any(|window| window == b"hi"));
    }

    // go: internal/proxy/executor/codex_bootstrap_test.go::TestHandleCodexStream_HealthyStreamSurvivesPeek
    #[tokio::test]
    async fn healthy_stream_is_replayed() {
        let raw = "data: {\"type\":\"response.created\",\"response\":{\"id\":\"r1\"}}\n\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"hello\"}\n\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"r1\",\"status\":\"completed\",\"output\":[]}}\n\n";
        let output = codex_bootstrap::peek(source(raw), Instant::now())
            .await
            .unwrap()
            .collect::<Vec<_>>()
            .await;
        let bytes: Vec<_> = output
            .into_iter()
            .flatten()
            .flat_map(|chunk| chunk.to_vec())
            .collect();
        assert!(bytes.windows(5).any(|window| window == b"hello"));
    }

    // go: internal/proxy/executor/codex_bootstrap_test.go::TestHandleCodexStream_QueuedKeepalivesBeforeOverloadFailOver
    #[tokio::test]
    async fn queued_keepalives_still_allow_failover() {
        let raw = "event: response.created\ndata: {\"type\":\"response.created\",\"response\":{\"id\":\"r1\"}}\n\nevent: response.in_progress\ndata: {\"type\":\"response.in_progress\",\"response\":{\"id\":\"r1\"}}\n\n: keep-alive\n\n: keep-alive\n\n: keep-alive\n\n: keep-alive\n\n: keep-alive\n\n";
        let raw = format!(
            "{raw}event: keepalive\ndata: {{\"type\":\"keepalive\",\"sequence_number\":2}}\n\nevent: response.metadata\ndata: {{\"type\":\"response.metadata\",\"response_id\":\"r1\",\"metadata\":{{}}}}\n\nevent: error\ndata: {{\"type\":\"error\",\"error\":{{\"type\":\"service_unavailable_error\",\"code\":\"server_is_overloaded\"}}}}\n\n"
        );
        assert!(matches!(
            codex_bootstrap::peek(
                Box::pin(stream::iter(vec![Ok(Bytes::from(raw))])),
                Instant::now()
            )
            .await,
            Err(Error::Upstream { status: 503, .. })
        ));
    }

    // go: internal/proxy/executor/codex_bootstrap_test.go::TestHandleCodexStream_LongQueueHeartbeatsDoNotExhaustFrameBound
    #[tokio::test]
    async fn long_queue_heartbeats_do_not_spend_frame_bound() {
        let mut raw = String::from(
            "data: {\"type\":\"response.created\"}\n\ndata: {\"type\":\"response.in_progress\"}\n\n",
        );
        for index in 0..25 {
            raw.push_str(": keep-alive\n\n");
            if index % 5 == 4 {
                raw.push_str("data: {\"type\":\"keepalive\",\"sequence_number\":3}\n\n");
            }
        }
        raw.push_str("data: {\"type\":\"response.metadata\",\"response_id\":\"r1\",\"metadata\":{}}\n\ndata: {\"type\":\"error\",\"error\":{\"code\":\"server_is_overloaded\"}}\n\n");
        assert!(matches!(
            codex_bootstrap::peek(
                Box::pin(stream::iter(vec![Ok(Bytes::from(raw))])),
                Instant::now()
            )
            .await,
            Err(Error::Upstream { status: 503, .. })
        ));
    }

    // go: internal/proxy/executor/codex_bootstrap_test.go::TestPeekCodexBootstrap_ReplayIsByteExact
    #[tokio::test]
    async fn replay_is_byte_exact() {
        let raw = b"event: response.created\r\ndata: {\"type\":\"response.created\",\"response\":{\"id\":\"r1\"}}\r\n\r\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"hi\"}\n\n";
        let chunks = raw
            .iter()
            .map(|byte| Ok(Bytes::copy_from_slice(std::slice::from_ref(byte))));
        let output = codex_bootstrap::peek(Box::pin(stream::iter(chunks)), Instant::now())
            .await
            .unwrap()
            .collect::<Vec<_>>()
            .await;
        let bytes: Vec<_> = output
            .into_iter()
            .flatten()
            .flat_map(|chunk| chunk.to_vec())
            .collect();
        assert_eq!(bytes, raw);
    }

    // go: internal/proxy/executor/codex_bootstrap_test.go::TestPeekCodexBootstrap_TimeBoundReleasesHeldStream
    #[tokio::test]
    async fn elapsed_wait_releases_stream() {
        let raw = "data: {\"type\":\"response.created\"}\n\n: keep-alive\n\ndata: {\"type\":\"error\",\"error\":{\"code\":\"server_is_overloaded\"}}\n\n";
        let output = codex_bootstrap::peek(
            source(raw),
            Instant::now() - std::time::Duration::from_secs(301),
        )
        .await
        .unwrap()
        .collect::<Vec<_>>()
        .await;
        let bytes: Vec<_> = output
            .into_iter()
            .flatten()
            .flat_map(|chunk| chunk.to_vec())
            .collect();
        assert_eq!(bytes, raw.as_bytes());
    }
}

fn codex_request(url: &str, client_format: ClientFormat, stream: bool) -> crate::ExecRequest {
    exec(
        "codex",
        "gpt-5",
        url,
        ProviderFormat::OpenAiResponses,
        client_format,
        json!({"model":"gpt-5","input":"hi"}),
        stream,
    )
}

// go: internal/proxy/executor/codex_cached_tokens_test.go::TestCaptureUsageFromSSEChunk_ResponsesSSE
#[tokio::test]
async fn codex_responses_terminal_records_cached_and_reasoning_usage() {
    let upstream = mock_fixed(200, "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\",\"usage\":{\"input_tokens\":5200,\"output_tokens\":180,\"total_tokens\":5380,\"input_tokens_details\":{\"cached_tokens\":4096},\"output_tokens_details\":{\"reasoning_tokens\":64}}}}\n\n").await;
    let response = crate::providers::codex::CodexExecutor
        .execute(codex_request(&upstream.url, ClientFormat::Chat, true))
        .await
        .unwrap();
    let metrics = response.metrics.clone();
    let (_, failed) = drain(response).await;
    assert!(!failed);
    let usage = metrics.usage().expect("Responses usage captured");
    assert_eq!(usage.prompt_tokens, 5200);
    assert_eq!(usage.completion_tokens, 180);
    assert_eq!(usage.cached_tokens, 4096);
    assert_eq!(usage.reasoning_tokens, 64);
}

// go: internal/proxy/executor/codex_cached_tokens_test.go::TestCaptureUsageFromSSEChunk_ClaudeEvents
#[tokio::test]
async fn claude_stream_accumulates_cache_and_completion_usage() {
    let upstream = mock_fixed(200, "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"usage\":{\"input_tokens\":100,\"cache_creation_input_tokens\":20,\"cache_read_input_tokens\":500}}}\n\nevent: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":25}}\n\n").await;
    let request = exec(
        "claude",
        "claude-3",
        &upstream.url,
        ProviderFormat::Claude,
        ClientFormat::Claude,
        json!({"model":"claude-3","messages":[]}),
        true,
    );
    let response = crate::ClaudeExecutor.execute(request).await.unwrap();
    let metrics = response.metrics.clone();
    let (_, failed) = drain(response).await;
    assert!(!failed);
    let usage = metrics.usage().expect("Claude usage captured");
    assert_eq!(usage.prompt_tokens, 620);
    assert_eq!(usage.cached_tokens, 500);
    assert_eq!(usage.cache_creation_tokens, 20);
    assert_eq!(usage.completion_tokens, 25);
}

// go: internal/proxy/executor/codex_cached_tokens_test.go::TestCodexStream_PreservesCachedTokens
#[test]
fn codex_stream_usage_preserves_cached_tokens() {
    use crate::providers::codex_stream::CodexStream;
    use busbar_core::sse::SseEvent;
    let mut stream = CodexStream::default();
    stream.feed(SseEvent::data(r#"{"type":"response.completed","response":{"usage":{"input_tokens":10240,"output_tokens":300,"total_tokens":10540,"input_tokens_details":{"cached_tokens":8192}}}}"#));
    let usage = stream.usage().expect("Codex stream usage recorded");
    assert_eq!(usage.prompt_tokens, 10240);
    assert_eq!(usage.completion_tokens, 300);
    assert_eq!(usage.cached_tokens, 8192);
}

// go: internal/proxy/executor/codex_cached_tokens_test.go::TestStreamChatToResponses_RecordsUsageInContext
#[tokio::test]
async fn responses_client_metrics_keep_chat_cached_usage() {
    let upstream = mock_fixed(200, "data: {\"id\":\"chatcmpl-1\",\"choices\":[{\"delta\":{\"content\":\"hello\"}}]}\n\ndata: {\"id\":\"chatcmpl-1\",\"choices\":[],\"usage\":{\"prompt_tokens\":1500,\"completion_tokens\":50,\"total_tokens\":1550,\"prompt_tokens_details\":{\"cached_tokens\":1200}}}\n\ndata: [DONE]\n\n").await;
    let request = exec(
        "openai",
        "gpt-4o",
        &upstream.url,
        ProviderFormat::OpenAi,
        ClientFormat::Responses,
        json!({"model":"gpt-4o","input":"hi"}),
        true,
    );
    let response = crate::OpenAiExecutor.execute(request).await.unwrap();
    let metrics = response.metrics.clone();
    let (_, failed) = drain(response).await;
    assert!(!failed);
    let usage = metrics
        .usage()
        .expect("usage transferred to response metrics");
    assert_eq!(usage.prompt_tokens, 1500);
    assert_eq!(usage.completion_tokens, 50);
    assert_eq!(usage.cached_tokens, 1200);
}

// go: internal/proxy/executor/codex_pattern_test.go::TestStripCodexUnsupportedPatterns
// go: internal/proxy/executor/codex_pattern_test.go::TestStripCodexUnsupportedPatterns_Lookaround
#[test]
fn codex_tool_patterns_strip_unicode_and_nested_lookarounds() {
    let mut body = json!({"tools":[{"type":"function","parameters":{"type":"object","properties":{
        "validField":{"type":"string","pattern":"^[a-z][a-z0-9_-]{0,31}$"},
        "invalidField":{"type":"string","pattern":"^(?!__.*__$)[^\\p{Cc}\\p{Cf}\\p{Zl}\\p{Zp}]{1,200}$"},
        "nested":{"type":"object","properties":{"deepInvalid":{"type":"string","pattern":"\\P{Cc}"}}}
    }}}]});
    crate::providers::codex::shape_codex_body(&mut body, false).unwrap();
    let properties = &body["tools"][0]["parameters"]["properties"];
    assert_eq!(
        properties["validField"]["pattern"],
        "^[a-z][a-z0-9_-]{0,31}$"
    );
    assert!(properties["invalidField"].get("pattern").is_none());
    assert!(
        properties["nested"]["properties"]["deepInvalid"]
            .get("pattern")
            .is_none()
    );

    for (pattern, stripped) in [
        (r"^(?=ab)[a-z]+$", true),
        (r"^(?!__)[a-z]+$", true),
        (r"^(?<=a)[a-z]+$", true),
        (r"^(?<!a)[a-z]+$", true),
        (r"^\(?=literal$", false),
        (r"^[(?=!<]+$", false),
        (r"^[a-z][a-z0-9_-]{0,31}$", false),
    ] {
        let mut body = json!({"tools":[{"parameters":{"type":"object","properties":{"f":{"type":"string","pattern":pattern}}}}]});
        crate::providers::codex::shape_codex_body(&mut body, false).unwrap();
        let actual = body["tools"][0]["parameters"]["properties"]["f"]
            .get("pattern")
            .is_none();
        assert_eq!(actual, stripped, "pattern {pattern}");
    }
}

fn codex_stall_request(url: &str, client_format: ClientFormat) -> crate::ExecRequest {
    let mut request = exec(
        "codex",
        "gpt-5.1",
        url,
        ProviderFormat::OpenAiResponses,
        client_format,
        json!({"model":"gpt-5.1","input":"hi","stream":false}),
        false,
    );
    request.conn_data.insert("stallTimeoutMs".into(), json!(80));
    request
}

/// Go `codexStallServer`: sends `frame`, then holds the response open forever.
async fn stalled_sse(frame: &'static str) -> super::support::RawServer {
    use tokio::io::AsyncWriteExt;
    super::support::raw_server(move |_, mut stream| async move {
        super::support::read_http_request(&mut stream).await;
        let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n";
        let chunk = format!("{:x}\r\n{frame}\r\n", frame.len());
        let _ = stream.write_all(head.as_bytes()).await;
        let _ = stream.write_all(chunk.as_bytes()).await;
        let _ = stream.flush().await;
        tokio::time::sleep(std::time::Duration::from_secs(30)).await;
    })
    .await
}

fn assert_stall_502(result: busbar_core::Result<crate::ExecResponse>) {
    match result {
        Err(Error::Upstream { status: 502, body }) => {
            assert!(body.contains("stalled while buffering"), "{body}")
        }
        Err(error) => panic!("expected 502 stall, got {error}"),
        Ok(_) => panic!("expected 502 stall, got a response"),
    }
}

// go: internal/proxy/executor/codex_stall_test.go::TestForwardCodexNonStreamStalledSSEFails502
#[tokio::test]
async fn codex_nonstream_stalled_sse_fails_502() {
    let upstream = stalled_sse("event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"partial\"}\n\n").await;
    let result = crate::providers::codex::CodexExecutor
        .execute(codex_stall_request(&upstream.url, ClientFormat::Chat))
        .await;
    assert_stall_502(result);
}

// go: internal/proxy/executor/codex_stall_test.go::TestForwardCodexNonStreamResponsesStalledSSEFails502
#[tokio::test]
async fn codex_responses_nonstream_stalled_sse_fails_502() {
    let upstream = stalled_sse("event: response.created\ndata: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_1\"}}\n\n").await;
    let result = crate::providers::codex::CodexExecutor
        .execute(codex_stall_request(&upstream.url, ClientFormat::Responses))
        .await;
    assert_stall_502(result);
}

// go: internal/proxy/executor/codex_stall_test.go::TestForwardCodexNonStreamFoldedSSEStillServed
#[tokio::test]
async fn codex_nonstream_folded_sse_is_served() {
    let upstream = mock_fixed(200, "data: {\"type\":\"response.output_text.delta\",\"delta\":\"part\"}\n\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\",\"status\":\"completed\",\"output\":[{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"partial\"}]}],\"usage\":{\"input_tokens\":1,\"output_tokens\":1,\"total_tokens\":2}}}\n\n").await;
    let response = crate::providers::codex::CodexExecutor
        .execute(codex_stall_request(&upstream.url, ClientFormat::Chat))
        .await
        .unwrap();
    let (body, failed) = drain(response).await;
    assert!(!failed);
    assert!(body.contains("partial"));
}

// go: internal/proxy/executor/codex_token_params_test.go::TestForwardCodex_UpstreamNeverSeesTokenParams
#[tokio::test]
async fn codex_executor_never_sends_unsupported_token_params() {
    let upstream = mock(move |_, recorded| {
        let body = recorded.json();
        for key in [
            "max_tokens",
            "max_completion_tokens",
            "max_output_tokens",
            "temperature",
            "top_p",
        ] {
            assert!(
                body.get(key).is_none(),
                "unsupported key {key} forwarded: {body}"
            );
        }
        Reply::new(200, "data: [DONE]\n\n").header("content-type", "text/event-stream")
    })
    .await;
    let mut request = codex_request(&upstream.url, ClientFormat::Chat, true);
    request.body = json!({"model":"cx/gpt-5.6-terra","max_tokens":4096,"max_completion_tokens":2048,"max_output_tokens":1024,"temperature":0.7,"top_p":0.9,"messages":[{"role":"user","content":"hi"}]});
    let response = crate::providers::codex::CodexExecutor
        .execute(request)
        .await
        .unwrap();
    let (_, failed) = drain(response).await;
    assert!(!failed);
}

// go: internal/proxy/executor/codex_token_params_test.go::TestForwardCodex_StripsStoredItemReferences
#[tokio::test]
async fn codex_request_strips_server_item_references() {
    let upstream = mock(move |_, request| {
        let items = request.json()["input"].as_array().unwrap().clone();
        assert!(items.iter().all(|item| item["type"] != "item_reference"));
        assert!(
            items
                .iter()
                .all(|item| item.as_str() != Some("rs_raw_string_id"))
        );
        assert!(
            items
                .iter()
                .filter_map(|item| item.get("id").and_then(Value::as_str))
                .all(|id| !["msg_12345", "fc_789"].contains(&id))
        );
        Reply::new(200, "data: [DONE]\n\n").header("content-type", "text/event-stream")
    })
    .await;
    let mut request = codex_request(&upstream.url, ClientFormat::Responses, true);
    request.body = json!({"model":"gpt-5.6-terra","input":[
        {"type":"message","role":"user","content":[{"type":"input_text","text":"turn 1"}]},
        {"type":"message","role":"assistant","id":"msg_12345","content":[{"type":"output_text","text":"resp 1"}]},
        {"type":"item_reference","id":"rs_abc123"},"rs_raw_string_id",
        {"type":"function_call","id":"fc_789","name":"read","arguments":"{}"}
    ],"store":false});
    let response = crate::providers::codex::CodexExecutor
        .execute(request)
        .await
        .unwrap();
    let (_, failed) = drain(response).await;
    assert!(!failed);
}

// go: internal/proxy/executor/codex_token_params_test.go::TestBuildResponsesBody_PreservesPromptCacheKey
// go: internal/proxy/executor/codex_token_params_test.go::TestForwardCodex_PromptCachingContinuity
#[tokio::test]
async fn codex_prompt_cache_key_and_session_header_are_stable() {
    let upstream = mock(move |_, request| {
        assert_eq!(request.header("session_id"), "session-stable");
        assert_eq!(request.json()["prompt_cache_key"], "session-stable");
        assert!(request.json().get("previous_response_id").is_none());
        assert!(request.json().get("metadata").is_none());
        Reply::new(200, "data: [DONE]\n\n").header("content-type", "text/event-stream")
    })
    .await;
    let mut request = codex_request(&upstream.url, ClientFormat::Chat, true);
    request.session_id = "session-stable".into();
    request.body = json!({"model":"gpt-5","messages":[{"role":"user","content":"hi"}],"previous_response_id":"resp_old","metadata":{"a":1}});
    let result = crate::providers::codex::CodexExecutor
        .execute(request)
        .await;
    assert!(result.is_ok());
}

// go: internal/proxy/executor/codex_upstream_model_test.go::TestRewriteCodexUpstreamModel
// go: internal/proxy/executor/codex_upstream_model_test.go::TestRewriteCodexUpstreamModel_LeavesUnusableBodiesAlone
#[test]
fn codex_upstream_model_rewrites_known_suffixes_and_preserves_unusable_bodies() {
    for (model, expected) in [
        ("gpt-6-sol[1m]", "gpt-6-sol"),
        ("gpt-5.6-sol-review", "gpt-5.6-sol"),
        ("codex-auto-review", "codex-auto-review"),
        ("gpt-5.6-terra", "gpt-5.6-terra"),
    ] {
        let mut body = json!({"model":model,"input":[]});
        crate::providers::codex::rewrite_codex_upstream_model(&mut body);
        assert_eq!(body["model"], expected);
    }
    for mut body in [
        json!({"input":[]}),
        json!({"model":42,"input":[]}),
        json!({"model":"","input":[]}),
    ] {
        let before = body.clone();
        crate::providers::codex::rewrite_codex_upstream_model(&mut body);
        assert_eq!(body, before);
    }
}

// go: internal/proxy/executor/codex_failed_turn_test.go::TestHandleCodexStream_FailedTurnIsNotServedAsEmptySuccess
#[tokio::test]
async fn failed_codex_turn_returns_upstream_error_and_error_frame() {
    for client_format in [ClientFormat::Claude, ClientFormat::Chat] {
        for raw in [
            "data: {\"type\":\"error\",\"error\":{\"type\":\"invalid_request_error\",\"message\":\"Invalid schema for function Artifact: not a regex\"}}\n\ndata: [DONE]\n\n",
            "event: response.failed\ndata: {\"type\":\"response.failed\",\"response\":{\"id\":\"r1\",\"status\":\"failed\",\"error\":{\"code\":\"invalid_request_error\",\"message\":\"Invalid schema for function Artifact: not a regex\"}}}\n\n",
        ] {
            let raw = raw.to_owned();
            let upstream = mock(move |_, _| Reply::new(200, raw.clone())).await;
            let response = crate::providers::codex::CodexExecutor
                .execute(codex_request(&upstream.url, client_format, true))
                .await
                .unwrap();
            let (body, failed) = drain(response).await;
            assert!(failed, "upstream failure must reach account fallback");
            assert!(
                body.contains("Invalid schema"),
                "missing upstream error: {body}"
            );
            assert!(body.contains("error"), "missing client error frame: {body}");
            assert!(!body.contains("end_turn"));
            assert!(!body.contains(r#""finish_reason":"stop""#));
        }
    }
}

// go: internal/proxy/executor/codex_failed_turn_test.go::TestHandleCodexStream_ErrorAfterContentIsNotReplacedByErrorFrame
#[tokio::test]
async fn codex_error_after_content_does_not_replace_answer() {
    let upstream = mock_fixed(200, "data: {\"type\":\"response.output_text.delta\",\"delta\":\"partial answer\"}\n\ndata: {\"type\":\"error\",\"error\":{\"type\":\"server_error\",\"message\":\"connection reset\"}}\n\n").await;
    let response = crate::providers::codex::CodexExecutor
        .execute(codex_request(&upstream.url, ClientFormat::Chat, true))
        .await
        .unwrap();
    let (body, failed) = drain(response).await;
    assert!(!failed);
    assert!(body.contains("partial answer"));
    assert!(!body.contains(r#""type":"error""#));
}

// go: internal/proxy/executor/codex_failed_turn_test.go::TestHandleCodexStream_HealthyTurnStillTerminates
#[tokio::test]
async fn healthy_codex_turn_terminates() {
    let upstream = mock_fixed(200, "data: {\"type\":\"response.output_text.delta\",\"delta\":\"hi\"}\n\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"r1\",\"status\":\"completed\",\"output\":[]}}\n\n").await;
    let response = crate::providers::codex::CodexExecutor
        .execute(codex_request(&upstream.url, ClientFormat::Chat, true))
        .await
        .unwrap();
    let (body, failed) = drain(response).await;
    assert!(!failed);
    assert!(body.contains("hi"));
    assert!(body.contains("[DONE]"));
}

// go: internal/proxy/executor/codex_incomplete_test.go::TestProcessCodexEvent_IncompleteTerminalKeepsItsFinishReason
#[test]
fn codex_incomplete_terminal_finish_reasons() {
    use crate::providers::codex_stream::CodexStream;
    use busbar_core::sse::SseEvent;
    use busbar_translator::StreamTranslator;
    for (event, tool_count, want) in [
        (
            r#"{"type":"response.incomplete","response":{"id":"r1","status":"incomplete","incomplete_details":{"reason":"max_output_tokens"},"output":[]}}"#,
            0,
            "length",
        ),
        (
            r#"{"type":"response.incomplete","response":{"id":"r1","status":"incomplete","incomplete_details":{"reason":"content_filter"},"output":[]}}"#,
            0,
            "content_filter",
        ),
        (
            r#"{"type":"response.incomplete","response":{"id":"r1","status":"incomplete","incomplete_details":{"reason":"tool_call_arguments_incomplete"},"output":[]}}"#,
            1,
            "tool_calls",
        ),
        (
            r#"{"type":"response.done","response":{"id":"r1","status":"completed","output":[]}}"#,
            0,
            "stop",
        ),
    ] {
        let mut stream = CodexStream::default();
        for _ in 0..tool_count {
            stream.feed(SseEvent::data(r#"{"type":"response.output_item.added","item":{"type":"function_call","id":"tool","call_id":"call","name":"run"}}"#));
        }
        let terminal = stream.feed(SseEvent::data(event));
        let value: Value = serde_json::from_str(&terminal[0].data).unwrap();
        assert_eq!(value["choices"][0]["finish_reason"], want);
    }
}

// go: internal/proxy/executor/codex_incomplete_test.go::TestHandleCodexStream_MultiTurnNeverReportsTruncationAsStop
#[test]
fn codex_turn_terminals_preserve_truncation_reason() {
    let text = "data: {\"type\":\"response.output_text.delta\",\"delta\":\"part\"}\n\n";
    for (terminal, want) in [
        (
            "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"r\",\"status\":\"completed\",\"output\":[]}}\n\n",
            "stop",
        ),
        (
            "data: {\"type\":\"response.incomplete\",\"response\":{\"id\":\"r\",\"status\":\"incomplete\",\"incomplete_details\":{\"reason\":\"max_output_tokens\"},\"output\":[]}}\n\n",
            "length",
        ),
        (
            "data: {\"type\":\"response.incomplete\",\"response\":{\"id\":\"r\",\"status\":\"incomplete\",\"incomplete_details\":{\"reason\":\"content_filter\"},\"output\":[]}}\n\n",
            "content_filter",
        ),
        (
            "data: {\"type\":\"response.incomplete\",\"response\":{\"id\":\"r\",\"status\":\"incomplete\",\"output\":[]}}\n\n",
            "length",
        ),
    ] {
        let raw = format!("{text}{terminal}");
        let mut stream = busbar_core::sse::SseParser::new();
        let mut translator = crate::providers::codex_stream::CodexStream::default();
        let mut reasons = Vec::new();
        for event in stream.push(raw.as_bytes()) {
            reasons.extend(translator.feed(event).into_iter().filter_map(|event| {
                serde_json::from_str::<Value>(&event.data)
                    .ok()?
                    .pointer("/choices/0/finish_reason")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            }));
        }
        assert_eq!(reasons.last().map(String::as_str), Some(want));
        assert!(!reasons.iter().any(|reason| reason == "stop") || want == "stop");
    }
}

// go: internal/proxy/executor/codex_incomplete_test.go::TestHandleCodexStream_IncompleteTerminalIsNotRewrittenAsStop
#[test]
fn codex_incomplete_terminal_is_not_rewritten_as_stop() {
    let raw = "data: {\"type\":\"response.output_text.delta\",\"delta\":\"half an answer\"}\n\ndata: {\"type\":\"response.incomplete\",\"response\":{\"id\":\"r1\",\"status\":\"incomplete\",\"incomplete_details\":{\"reason\":\"max_output_tokens\"},\"output\":[]}}\n\ndata: [DONE]\n\n";
    let mut parser = busbar_core::sse::SseParser::new();
    let mut translator = crate::providers::codex_stream::CodexStream::default();
    let mut body = String::new();
    for event in parser.push(raw.as_bytes()) {
        for result in translator.feed(event) {
            body.push_str(&String::from_utf8_lossy(&result.encode()));
        }
    }
    assert!(body.contains(r#""finish_reason":"length""#));
    assert!(!body.contains(r#""finish_reason":"stop""#));
    assert!(
        !translator
            .finish()
            .iter()
            .any(|event| event.data.contains("finish_reason"))
    );
}
