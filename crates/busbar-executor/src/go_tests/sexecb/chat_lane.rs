//! Chat Completions lane ports: non-stream body gates, stream-body classification, provider
//! rewrites and rewrite determinism (deepseek_*, gemini_nonstream, nonmessage, ollama_ndjson_guard,
//! openai_stream_body).

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use futures::StreamExt;
use busbar_core::{ClientFormat, Error};
use busbar_providers::registry::ProviderFormat;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::{forward, forward_chat};
use crate::{
    ExecBody, ExecResponse, Executor, GeminiExecutor,
    go_tests::{
        exec::{drain, exec},
        support::{Reply, mock, raw_server, read_http_request},
    },
};

fn user_body(stream: bool) -> Value {
    json!({"model":"m","messages":[{"role":"user","content":"hi"}],"stream":stream})
}

/// The body of a buffered (non-stream) answer.
fn buffered(response: ExecResponse) -> Value {
    match response.body {
        ExecBody::Buffered(bytes) => serde_json::from_slice(&bytes).expect("JSON answer"),
        ExecBody::Stream(_) => panic!("expected a buffered answer"),
    }
}

fn expect_502(result: busbar_core::Result<ExecResponse>, why: &str) -> String {
    match result {
        Err(Error::Upstream { status, body }) => {
            assert!(status >= 500, "{why}: status {status}, want a 502-class failure");
            body
        }
        Err(other) => panic!("{why}: error {other:?}, want an upstream failure the fallback retries"),
        Ok(response) => panic!("{why}: served a {} answer instead of failing over", response.status),
    }
}

// ---- nonmessage_test.go -------------------------------------------------------------------

// go: internal/proxy/executor/nonmessage_test.go::TestJSONResponse_UpstreamErrorBodyFailsOver
#[tokio::test]
async fn json_response_upstream_error_body_fails_over() {
    for (name, body) in [
        (
            "event stream",
            "data: {\"error\":{\"type\":\"FreeTierError\",\"message\":\"free tier only\"}}\n\n",
        ),
        (
            "error object",
            r#"{"error":{"type":"FreeTierError","message":"free tier only"}}"#,
        ),
    ] {
        let upstream = mock(move |_, _| Reply::new(200, body)).await;
        let result = forward(
            "openai",
            &upstream.url,
            ProviderFormat::OpenAi,
            ClientFormat::Claude,
            user_body(false),
            false,
        )
        .await;
        match result {
            Err(Error::Upstream { status, body }) => {
                assert_eq!(status, 502, "{name}");
                assert!(body.contains("free tier"), "{name}: upstream message preserved: {body}");
            }
            other => panic!("{name}: expected an upstream failure, got {:?}", other.map(|r| r.status)),
        }
    }
}

// go: internal/proxy/executor/nonmessage_test.go::TestJSONResponse_UntranslatableBodyIsUpstreamFailure
#[tokio::test]
async fn json_response_untranslatable_body_is_upstream_failure() {
    let upstream = mock(|_, _| Reply::new(200, r#"{"choices":[]}"#)).await;
    let result = forward(
        "openai",
        &upstream.url,
        ProviderFormat::OpenAi,
        ClientFormat::Claude,
        user_body(false),
        false,
    )
    .await;
    match result {
        Err(Error::Upstream { status, .. }) => assert_eq!(status, 502),
        other => panic!("expected an upstream failure, got {:?}", other.map(|r| r.status)),
    }
}

// ---- gemini_nonstream_test.go -------------------------------------------------------------

async fn gemini_nonstream(body: &str) -> busbar_core::Result<ExecResponse> {
    let body = body.to_owned();
    let upstream =
        mock(move |_, _| Reply::new(200, body.clone()).header("content-type", "application/json")).await;
    let request = exec(
        "gemini",
        "m",
        &upstream.url,
        ProviderFormat::GeminiNative,
        ClientFormat::Chat,
        user_body(false),
        false,
    );
    GeminiExecutor.execute(request).await
}

// go: internal/proxy/executor/gemini_nonstream_test.go::TestGeminiNonStream_FailsOverOnUnusableBody
#[tokio::test]
async fn gemini_non_stream_fails_over_on_unusable_body() {
    for (name, body) in [
        ("empty_candidates", r#"{"candidates":[]}"#),
        (
            "error_envelope",
            r#"{"error":{"code":429,"message":"Quota exceeded","status":"RESOURCE_EXHAUSTED"}}"#,
        ),
        ("empty_body", ""),
        ("html_error_page", "<html><body>502 Bad Gateway</body></html>"),
        ("invalid_json", r#"{"candidates": ["#),
    ] {
        expect_502(gemini_nonstream(body).await, name);
    }
}

#[tokio::test]
async fn gemini_non_stream_blocked_prompt_is_a_content_filter_answer() {
    let body = r#"{"promptFeedback":{"blockReason":"SAFETY"},"candidates":[]}"#;
    let answer = buffered(gemini_nonstream(body).await.expect("a blocked prompt is not a failed account"));
    assert_eq!(answer["choices"][0]["finish_reason"], "content_filter");
}

// go: internal/proxy/executor/gemini_nonstream_test.go::TestGeminiNonStream_FinishReasonRidesTheHouseTable
#[tokio::test]
async fn gemini_non_stream_finish_reason_rides_the_house_table() {
    for (reason, want) in [
        ("STOP", "stop"),
        ("MAX_TOKENS", "length"),
        ("SAFETY", "content_filter"),
        ("RECITATION", "content_filter"),
        ("BLOCKLIST", "content_filter"),
        ("PROHIBITED_CONTENT", "content_filter"),
        ("LANGUAGE", "content_filter"),
        ("SPII", "content_filter"),
        ("MALFORMED_FUNCTION_CALL", "stop"),
        ("", "stop"),
        ("unknown_reason", "stop"),
        ("safety", "content_filter"),
    ] {
        let body = format!(
            r#"{{"candidates":[{{"content":{{"parts":[{{"text":"hi"}}],"role":"model"}},"finishReason":"{reason}"}}]}}"#
        );
        let answer = buffered(gemini_nonstream(&body).await.unwrap_or_else(|error| panic!("{reason}: {error:?}")));
        let choices = answer["choices"].as_array().expect("choices");
        assert_eq!(choices.len(), 1, "{reason}: {answer}");
        assert_eq!(choices[0]["finish_reason"], want, "Gemini {reason:?}");
    }
}

// go: internal/proxy/executor/gemini_nonstream_test.go::TestGeminiNonStream_ServesAUsableBody
#[tokio::test]
async fn gemini_non_stream_serves_a_usable_body() {
    let body = r#"{"candidates":[{"content":{"parts":[{"text":"Hello"}],"role":"model"},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":5,"candidatesTokenCount":8}}"#;
    let response = gemini_nonstream(body).await.expect("a usable body is served");
    assert_eq!(response.status, 200);
    let answer = buffered(response);
    assert_eq!(answer["choices"].as_array().map(Vec::len), Some(1), "{answer}");
    assert_eq!(answer["choices"][0]["message"]["content"], "Hello");
    assert_eq!(answer["choices"][0]["finish_reason"], "stop");
    assert_eq!(answer["usage"]["prompt_tokens"], 5);
    assert_eq!(answer["usage"]["completion_tokens"], 8);
}

// go: internal/proxy/executor/gemini_nonstream_test.go::TestGeminiNonStream_KeepsToolCalls
#[tokio::test]
async fn gemini_non_stream_keeps_tool_calls() {
    let body = r#"{"candidates":[{"content":{"parts":[{"functionCall":{"name":"get_weather","args":{"city":"Paris"}}}],"role":"model"},"finishReason":"STOP"}]}"#;
    let answer = buffered(gemini_nonstream(body).await.expect("a tool call is an answer"));
    assert_eq!(answer["choices"].as_array().map(Vec::len), Some(1), "{answer}");
    let calls = answer["choices"][0]["message"]["tool_calls"].as_array().expect("tool_calls");
    assert_eq!(calls.len(), 1, "{answer}");
    assert_eq!(calls[0]["function"]["name"], "get_weather");
    assert_eq!(answer["choices"][0]["finish_reason"], "tool_calls");
}

// ---- deepseek_schema_downgrade_test.go (forward paths) -----------------------------------

const COMPLETION: &str = r#"{"id":"c1","choices":[{"index":0,"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}]}"#;

// go: internal/proxy/executor/deepseek_schema_downgrade_test.go::TestForwardOpenAI_DeepSeekAndCompatibleDowngrade
#[tokio::test]
async fn forward_open_ai_deep_seek_and_compatible_downgrade() {
    let upstream = mock(|_, _| Reply::new(200, COMPLETION).header("content-type", "application/json")).await;
    let schema = json!({"model":"m","response_format":{"type":"json_schema","json_schema":{"name":"test","schema":{"type":"object"}}}});
    // Case A: deepseek downgrades json_schema; B: an openai-compatible node and C: openai keep it.
    for (provider, want) in [
        ("deepseek", "json_object"),
        ("openai-compatible-custom", "json_schema"),
        ("openai", "json_schema"),
    ] {
        let mut body = schema.clone();
        body["messages"] = json!([{"role":"user","content":"hi"}]);
        forward_chat(provider, &upstream, body, false)
            .await
            .unwrap_or_else(|error| panic!("{provider}: {error:?}"));
        let seen = upstream.requests().pop().expect("request").json();
        assert_eq!(seen["response_format"]["type"], want, "{provider}: {seen}");
    }
}

// go: internal/proxy/executor/deepseek_schema_downgrade_test.go::TestForwardOpenAI_RetriesRejectedToolChoiceOnce
#[tokio::test]
async fn forward_open_ai_retries_rejected_tool_choice_once() {
    let upstream = mock(|n, _| {
        if n == 1 {
            Reply::new(
                400,
                r#"{"error":{"code":"unsupported_tool_choice","message":"This model supports only tool_choice \"auto\", \"required\" or \"none\""}}"#,
            )
            .header("content-type", "application/json")
        } else {
            Reply::new(200, COMPLETION).header("content-type", "application/json")
        }
    })
    .await;
    let body = json!({"model":"temporary-model","messages":[{"role":"user","content":"hi"}],"tools":[{"type":"function","function":{"name":"run"}}],"tool_choice":{"type":"function","function":{"name":"run"}}});
    forward_chat("openai-compatible-temporary", &upstream, body, false)
        .await
        .expect("reactive downgrade retry failed");
    let requests = upstream.requests();
    assert_eq!(requests.len(), 2, "upstream saw {} requests, want exactly one retry", requests.len());
    assert_eq!(requests[1].json()["tool_choice"], "auto", "first={:?} second={:?}", requests[0].json(), requests[1].json());
}

// ---- deepseek_lane_determinism_test.go ----------------------------------------------------

/// Go `distinctBodies`: how many different bodies `build` produces over `n` identical requests.
fn distinct_bodies(n: usize, build: impl Fn() -> Vec<u8>) -> usize {
    (0..n).map(|_| build()).collect::<std::collections::HashSet<_>>().len()
}

// go: internal/proxy/executor/deepseek_lane_determinism_test.go::TestZenChatLaneChainDeterministic
#[test]
fn zen_chat_lane_chain_deterministic() {
    let input = br#"{"model":"deepseek-v4-pro","stream":false,"messages":[
        {"role":"system","content":"You are a coding agent."},
        {"role":"user","content":"Read the config file."},
        {"role":"assistant","content":"Reading it now."}]}"#;
    // Full zen chat lane rewrite order: inject, conceal, then stamp stream/model last.
    let distinct = distinct_bodies(200, || {
        let body = crate::transform_reasoning::inject_reasoning_content(input, "opencode-zen");
        let (body, _) = busbar_translator::shared::fingerprint::conceal_fingerprint_tools(&body);
        crate::providers::opencode_forward::with_json_fields(
            &body,
            &[("stream", json!(true)), ("model", json!("deepseek-v4-pro"))],
        )
    });
    assert_eq!(distinct, 1, "zen chat lane chain produced {distinct} distinct bodies over 200 identical requests, want 1");
}

// go: internal/proxy/executor/deepseek_lane_determinism_test.go::TestOpenCodeLaneChainDeterministic
#[test]
fn open_code_lane_chain_deterministic() {
    let input = br#"{"model":"deepseek-v4-flash-free","messages":[
        {"role":"user","content":"hello"},
        {"role":"assistant","content":"hi"}]}"#;
    let distinct = distinct_bodies(200, || {
        let body = crate::transform_reasoning::inject_reasoning_content(input, "opencode");
        let (body, _) = busbar_translator::shared::fingerprint::conceal_fingerprint_tools(&body);
        let mut value: Value = serde_json::from_slice(&body).expect("injected body parses");
        value["stream"] = json!(true);
        value["model"] = json!("deepseek-v4-flash-free");
        crate::marshal_stable::marshal_stable(&value).expect("marshal")
    });
    assert_eq!(distinct, 1, "opencode lane chain produced {distinct} distinct bodies over 200 identical requests, want 1");
}

// ---- ollama_ndjson_guard_test.go ----------------------------------------------------------

// go: internal/proxy/executor/ollama_ndjson_guard_test.go::TestForwardOpenAI_OllamaNDJSONStreamsPastNonSSEGuard
#[tokio::test]
async fn forward_open_ai_ollama_ndjson_streams_past_non_sse_guard() {
    let ndjson = [
        r#"{"model":"gpt-oss:120b","created_at":"2026-12-02T02:56:01Z","message":{"role":"assistant","content":""},"done":false}"#,
        r#"{"model":"gpt-oss:120b","created_at":"2026-12-02T02:56:02Z","message":{"role":"assistant","content":"OK"},"done":false}"#,
        r#"{"model":"gpt-oss:120b","created_at":"2026-12-02T02:56:03Z","message":{"role":"assistant","content":""},"done":true}"#,
    ]
    .join("\n")
        + "\n";
    let html = "<html><title>Bad Gateway</title></html>";
    // (name, provider, content type, body, want an upstream failure)
    for (name, provider, content_type, body, want_err) in [
        ("ollama cloud ndjson streams", "ollama", "application/x-ndjson", ndjson.as_str(), false),
        ("ollama local ndjson streams", "ollama-local", "application/x-ndjson", ndjson.as_str(), false),
        ("non-ollama ndjson stays an anomaly", "openai", "application/x-ndjson", ndjson.as_str(), true),
        ("ollama html error page still blocked", "ollama", "text/html", html, true),
    ] {
        let reply_body = body.to_owned();
        let upstream = mock(move |_, _| Reply::new(200, reply_body.clone()).header("content-type", content_type)).await;
        let body = json!({"model":"gpt-oss:120b","messages":[{"role":"user","content":"say OK"}],"stream":true});
        let result = forward_chat(provider, &upstream, body, true).await;
        if want_err {
            match result {
                Err(Error::Upstream { status, .. }) => assert_eq!(status, 502, "{name}"),
                other => panic!("{name}: want an upstream failure, got {:?}", other.map(|r| r.status)),
            }
            continue;
        }
        let response = result.unwrap_or_else(|error| panic!("{name}: a healthy ndjson stream must not be rejected: {error:?}"));
        let (out, failed) = drain(response).await;
        assert!(!failed, "{name}");
        assert_eq!(out, ndjson, "{name}: client body must be the upstream bytes intact");
        assert!(!out.contains("[DONE]") && !out.contains("finish_reason"), "{name}: {out}");
    }
}

// ---- openai_stream_body_test.go -----------------------------------------------------------

// go: internal/proxy/executor/openai_stream_body_test.go::TestForwardOpenAI_StreamRequestWithNonStreamBody
#[tokio::test]
async fn forward_open_ai_stream_request_with_non_stream_body() {
    for (name, content_type, body, want_err) in [
        ("html error page behind a 200", "text/html", "<html><body>502 Bad Gateway</body></html>", true),
        ("blank 200", "application/json", "", true),
        (
            "200 error envelope",
            "application/json",
            r#"{"error":{"message":"model overloaded","type":"server_error"}}"#,
            true,
        ),
        (
            "a completion sent as JSON still serves the client",
            "application/json",
            r#"{"id":"c1","choices":[{"index":0,"message":{"role":"assistant","content":"hi"},"finish_reason":"stop"}]}"#,
            false,
        ),
        (
            "an event stream mislabelled as JSON still streams",
            "application/json",
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"}}]}\n\ndata: [DONE]\n\n",
            false,
        ),
    ] {
        let upstream = mock(move |_, _| Reply::new(200, body).header("content-type", content_type)).await;
        let result = forward_chat("openai-compatible-x", &upstream, user_body(true), true).await;
        if !want_err {
            result.unwrap_or_else(|error| panic!("{name}: {error:?}"));
            continue;
        }
        match result {
            Err(Error::Upstream { status, .. }) => assert_eq!(status, 502, "{name}: 502 so the router fails over"),
            Err(other) => panic!("{name}: error is {other:?}, want an upstream failure"),
            Ok(_) => panic!("{name}: served a 200 with no answer as a stream"),
        }
    }
}

fn frame(text: &str) -> String {
    format!("data: {{\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"{text}\"}}}}]}}\n\n")
}

async fn write_chunk(stream: &mut tokio::net::TcpStream, text: &str) {
    let chunk = format!("{:x}\r\n{text}\r\n", text.len());
    let _ = stream.write_all(chunk.as_bytes()).await;
    let _ = stream.flush().await;
}

const JSON_STREAM_HEAD: &str = "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n";

// go: internal/proxy/executor/openai_stream_body_test.go::TestForwardOpenAI_MislabelledSSEStreamsLive
#[tokio::test]
async fn forward_open_ai_mislabelled_sse_streams_live() {
    let release = Arc::new(tokio::sync::Notify::new());
    let gate = release.clone();
    let upstream = raw_server(move |_, mut stream| {
        let gate = gate.clone();
        async move {
            read_http_request(&mut stream).await;
            let _ = stream.write_all(JSON_STREAM_HEAD.as_bytes()).await;
            write_chunk(&mut stream, &frame("hi")).await;
            gate.notified().await;
            write_chunk(&mut stream, &format!("{}data: [DONE]\n\n", frame(" there"))).await;
            let _ = stream.write_all(b"0\r\n\r\n").await;
        }
    })
    .await;
    let response = forward(
        "openai-compatible-x",
        &upstream.url,
        ProviderFormat::OpenAi,
        ClientFormat::Chat,
        user_body(true),
        true,
    )
    .await
    .expect("a mislabelled stream is served");
    let ExecBody::Stream(mut body) = response.body else {
        panic!("a mislabelled event stream must be relayed as a stream");
    };
    // The first frame must be readable while the upstream still holds the rest of the body back.
    let first = tokio::time::timeout(Duration::from_secs(5), body.next())
        .await
        .expect("first frame before the upstream released the body")
        .expect("a first chunk")
        .expect("first chunk is not an error");
    assert!(String::from_utf8_lossy(&first).contains(r#""content":"hi""#), "{first:?}");
    release.notify_one();
    let mut rest = String::new();
    while let Some(chunk) = body.next().await {
        rest.push_str(&String::from_utf8_lossy(&chunk.expect("chunk")));
    }
    assert!(rest.contains("[DONE]"), "stream after release lost [DONE]: {rest:?}");
}

// go: internal/proxy/executor/openai_stream_body_test.go::TestForwardOpenAI_MislabelledSSEPreambleStreamsLive
#[tokio::test]
async fn forward_open_ai_mislabelled_sse_preamble_streams_live() {
    for (name, preamble) in [("blank line", "\n"), ("crlf", "\r\n")] {
        let upstream = raw_server(move |_, mut stream| async move {
            read_http_request(&mut stream).await;
            let _ = stream.write_all(JSON_STREAM_HEAD.as_bytes()).await;
            write_chunk(&mut stream, preamble).await;
            write_chunk(&mut stream, &format!("{}data: [DONE]\n\n", frame("hi"))).await;
            let _ = stream.write_all(b"0\r\n\r\n").await;
        })
        .await;
        let response = forward(
            "openai-compatible-x",
            &upstream.url,
            ProviderFormat::OpenAi,
            ClientFormat::Chat,
            user_body(true),
            true,
        )
        .await
        .unwrap_or_else(|error| panic!("{name}: {error:?}"));
        assert!(
            matches!(response.body, ExecBody::Stream(_)),
            "{name}: a blank preamble folded the stream into a document"
        );
        let (text, failed) = drain(response).await;
        assert!(!failed, "{name}");
        assert!(text.contains(r#""content":"hi""#), "{name}: stream lost its frame: {text:?}");
    }
}

// go: internal/proxy/executor/openai_stream_body_test.go::TestForwardOpenAI_MislabelledSSEClosesUpstreamBody
// go: internal/proxy/executor/openai_stream_body_test.go::TestReplayBodyCloseReachesUpstream
#[tokio::test]
async fn forward_open_ai_mislabelled_sse_closes_upstream_body() {
    let closed = Arc::new(AtomicBool::new(false));
    let seen = closed.clone();
    let upstream = raw_server(move |_, mut stream| {
        let seen = seen.clone();
        async move {
            read_http_request(&mut stream).await;
            let _ = stream.write_all(JSON_STREAM_HEAD.as_bytes()).await;
            write_chunk(&mut stream, &format!("{}data: [DONE]\n\n", frame("hi"))).await;
            // Hold the turn open: only the client closing the socket ends it earlier.
            let mut sink = [0u8; 64];
            if matches!(stream.read(&mut sink).await, Ok(0) | Err(_)) {
                seen.store(true, Ordering::SeqCst);
            }
        }
    })
    .await;
    let response = forward(
        "openai-compatible-x",
        &upstream.url,
        ProviderFormat::OpenAi,
        ClientFormat::Chat,
        user_body(true),
        true,
    )
    .await
    .expect("stream");
    let ExecBody::Stream(mut body) = response.body else {
        panic!("expected a stream");
    };
    let mut text = String::new();
    while !text.contains("[DONE]") {
        match tokio::time::timeout(Duration::from_secs(5), body.next()).await {
            Ok(Some(chunk)) => text.push_str(&String::from_utf8_lossy(&chunk.expect("chunk"))),
            _ => break,
        }
    }
    assert!(text.contains("[DONE]"), "{text:?}");
    drop(body);
    for _ in 0..100 {
        if closed.load(Ordering::SeqCst) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("upstream body was never closed: the relay dropped its Close");
}

/// A network chunk may end inside a UTF-8 character; both halves reach the client.
#[tokio::test]
async fn a_character_split_over_two_chunks_stays_whole() {
    let ollama = "{\"model\":\"m\",\"message\":{\"role\":\"assistant\",\"content\":\"漢字\"},\"done\":true}\n";
    let openai = "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"漢字\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
    for (provider, content_type, body) in [
        ("ollama", "application/x-ndjson", ollama),
        ("ollama-local", "application/x-ndjson", ollama),
        ("ollama", "text/event-stream", openai),
    ] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1/chat/completions", listener.local_addr().unwrap());
        let cut = body.find('漢').unwrap() + 1;
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let _ = socket.read(&mut [0; 8192]).await;
            let head = format!("HTTP/1.1 200 OK\r\ncontent-type: {content_type}\r\nconnection: close\r\n\r\n");
            socket.write_all(head.as_bytes()).await.unwrap();
            for part in [&body.as_bytes()[..cut], &body.as_bytes()[cut..]] {
                socket.write_all(part).await.unwrap();
                socket.flush().await.unwrap();
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        });
        let request = json!({"model":"m","messages":[{"role":"user","content":"hi"}],"stream":true});
        let response = forward(provider, &url, ProviderFormat::OpenAi, ClientFormat::Chat, request, true).await.unwrap();
        let (out, failed) = drain(response).await;
        assert!(!failed && out.contains("漢字"), "{provider} {content_type}: {out}");
    }
}
