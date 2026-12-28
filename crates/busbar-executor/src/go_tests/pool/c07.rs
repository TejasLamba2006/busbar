//! Batch of ported Go tests.

use super::super::{
    exec::{drain, exec},
    support::{Reply, mock},
};
use crate::{Executor, providers::opencode::OpenCodeExecutor, transform_reasoning::inject_reasoning_content};
use busbar_core::ClientFormat;
use busbar_providers::registry::ProviderFormat;
use serde_json::{Value, json};

fn deepseek_body(turns: usize) -> Vec<u8> {
    let mut body = String::from(r#"{"model":"deepseek-v4-pro","messages":[{"role":"user","content":"sys"}"#);
    for index in 0..turns {
        body.push_str(&format!(r#",{{"role":"assistant","content":"a{index}"}},{{"role":"user","content":"u{index}"}}"#));
    }
    body.push_str("]}");
    body.into_bytes()
}

// go: internal/proxy/executor/opencode_prefix_cache_test.go::TestInjectReasoningContent_DeepSeekInjectsEveryAssistant
#[test]
fn opencode_injects_reasoning_for_every_assistant_turn() {
    let output = inject_reasoning_content(&deepseek_body(3), "opencode");
    let body: Value = serde_json::from_slice(&output).expect("valid JSON");
    for (index, message) in body["messages"].as_array().unwrap().iter().enumerate() {
        if message["role"] == "assistant" {
            assert_eq!(message["reasoning_content"], " ", "assistant at index {index}");
        }
    }
}

// go: internal/proxy/executor/opencode_prefix_cache_test.go::TestInjectReasoningContent_StablePrefixAcrossTurns
#[test]
fn opencode_reasoning_injection_keeps_prefix_stable_across_turns() {
    let turn1 = String::from_utf8(inject_reasoning_content(&deepseek_body(2), "opencode")).unwrap();
    let turn2 = String::from_utf8(inject_reasoning_content(&deepseek_body(3), "opencode")).unwrap();
    let shared = r#"{"messages":[{"content":"sys","role":"user"},{"content":"a0","reasoning_content":" ","role":"assistant"},{"content":"u0","role":"user"},{"content":"a1","reasoning_content":" ","role":"assistant"},{"content":"u1","role":"user"}"#;
    assert!(turn1.starts_with(shared), "turn 1 body not canonical: {turn1}");
    assert!(turn2.starts_with(shared), "turn 2 broke shared prefix: {turn2}");
}

// go: internal/proxy/executor/opencode_prefix_cache_test.go::TestInjectReasoningContent_KimiInjectsToolCallMessages
#[test]
fn opencode_injects_reasoning_for_kimi_tool_calls() {
    let input = br#"{"model":"kimi-k2.5","messages":[{"role":"assistant","content":"old","tool_calls":[{"id":"t1","type":"function","function":{"name":"read","arguments":"{}"}}]},{"role":"user","content":"hi"}]}"#;
    let output = inject_reasoning_content(input, "opencode");
    let body: Value = serde_json::from_slice(&output).expect("valid JSON");
    assert_eq!(body["messages"][0]["reasoning_content"], " ");
}

const MIMO_FREE: &str = "mimo-v2.6-flash-free";
const MIMO_SSE: &str = "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"}}]}\n\ndata: [DONE]\n\n";

// go: internal/proxy/executor/opencode_mimo_reasoning_test.go::TestForwardOpencode_DropsAdaptiveReasoningEffort
#[tokio::test]
async fn opencode_drops_adaptive_effort_and_keeps_explicit_effort() {
    let upstream = mock(|_, _| Reply::new(200, MIMO_SSE).header("content-type", "text/event-stream")).await;
    for (effort, want) in [("auto", None), ("high", Some("high"))] {
        let request = exec(
            "opencode",
            MIMO_FREE,
            &upstream.url,
            ProviderFormat::OpenAi,
            ClientFormat::Chat,
            json!({"model":format!("oc/{MIMO_FREE}"),"reasoning_effort":effort,"messages":[{"role":"user","content":"hi"}]}),
            false,
        );
        let response = OpenCodeExecutor.execute(request).await.expect("ForwardOpencode");
        assert_eq!(response.status, 200);
        drain(response).await;
        let sent = upstream.requests().last().expect("upstream request").json();
        assert_eq!(sent.get("reasoning_effort").and_then(Value::as_str), want, "effort {effort}");
    }
}

// go: internal/proxy/executor/opencode_mimo_reasoning_test.go::TestSSEToOpenAIJSON_KeepsAliasReasoning
#[test]
fn opencode_sse_aggregation_keeps_reasoning_aliases() {
    let raw = concat!(
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"reasoning\":\"think\"}}]}\n\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"reasoning_details\":[{\"text\":\" hard\"}]}}]}\n\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"answer\"},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n",
    );
    let output = crate::providers::codebuddy::sse_to_openai_json(raw.as_bytes()).expect("SSE aggregation");
    assert_eq!(output["choices"][0]["message"]["reasoning_content"], "think hard");
    assert_eq!(output["choices"][0]["message"]["content"], "answer");
}

// go: internal/proxy/executor/opencode_stealth_test.go::TestForwardOpencodeRequest_PlainHTTPForMockServer
#[tokio::test]
async fn opencode_forwards_loopback_plain_http_requests() {
    let upstream = mock(|_, _| Reply::new(200, r#"{"choices":[{"message":{"content":"hello from mock"}}]}"#).header("content-type", "application/json")).await;
    let mut request = exec(
        "opencode",
        MIMO_FREE,
        &upstream.url,
        ProviderFormat::OpenAi,
        ClientFormat::Chat,
        json!({"model":MIMO_FREE,"messages":[{"role":"user","content":"hi"}]}),
        false,
    );
    request.upstream.headers.push(("Authorization".into(), "Bearer public".into()));
    let response = OpenCodeExecutor.execute(request).await.expect("loopback forward");
    assert_eq!(response.status, 200);
    let recorded = upstream.requests().remove(0);
    assert_eq!(recorded.header("authorization"), "Bearer public");
}

// go: internal/proxy/executor/opencode_stealth_test.go::TestForwardOpencode_EndToEndStream
#[tokio::test]
async fn opencode_forwards_stream_end_to_end() {
    let upstream = mock(|_, _| {
        Reply::new(200, "data: {\"choices\":[{\"delta\":{\"content\":\"test chunk\"}}]}\n\ndata: [DONE]\n\n")
            .header("content-type", "text/event-stream")
    }).await;
    let request = exec(
        "opencode",
        MIMO_FREE,
        &upstream.url,
        ProviderFormat::OpenAi,
        ClientFormat::Chat,
        json!({"model":MIMO_FREE,"messages":[{"role":"user","content":"hi"}],"stream":true}),
        true,
    );
    let response = OpenCodeExecutor.execute(request).await.expect("ForwardOpencode stream");
    let (body, failed) = drain(response).await;
    assert!(!failed, "stream returned an error: {body}");
    assert!(body.contains("test chunk"), "stream body: {body}");
}


// ---- MiMo free lane: retry with a fresh JWT, and the body caps ----

use super::super::support::{raw_server, read_http_request};
use crate::{ExecBody, providers::mimo_free::MimoFreeExecutor};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tokio::io::AsyncWriteExt;

fn mimo_request(base: &str) -> crate::ExecRequest {
    let mut request = exec(
        "mimo-free",
        "mimo-v2.5-free",
        &format!("{}/api/free-ai/openai/chat", base.trim_end_matches('/')),
        ProviderFormat::OpenAi,
        ClientFormat::Chat,
        json!({"model":"mimo-v2.5-free","messages":[{"role":"user","content":"hi"}]}),
        false,
    );
    // The registry's auth scheme for the lane: the bootstrap JWT travels as the bearer.
    request.upstream.auth_header = Some("Authorization".into());
    request
}

/// Streams `fill` as one endless chunked body until the client stops reading (or 64 MiB), counting
/// what it managed to write.
async fn endless(stream: &mut tokio::net::TcpStream, status: &str, fill: u8, written: &AtomicUsize) {
    let head = format!("HTTP/1.1 {status}\r\ncontent-type: application/json\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n");
    let _ = stream.write_all(head.as_bytes()).await;
    let chunk = vec![fill; 64 * 1024];
    for _ in 0..1024 {
        let frame = [format!("{:x}\r\n", chunk.len()).as_bytes(), &chunk, b"\r\n"].concat();
        if stream.write_all(&frame).await.is_err() {
            return;
        }
        written.fetch_add(chunk.len(), Ordering::SeqCst);
    }
}

// go: internal/handlers/chat/mimofree_test.go::TestMimoFreeChat_ClientRetryAndCaps
#[tokio::test]
async fn mimo_free_retries_a_401_with_a_fresh_jwt_and_caps_oversized_bodies() {
    // A 401 re-bootstraps once and replays the whole body, marker included, with the new JWT.
    let bootstraps = Arc::new(AtomicUsize::new(0));
    let counter = bootstraps.clone();
    let upstream = mock(move |_, request| {
        if request.path == "/api/free-ai/bootstrap" {
            let n = counter.fetch_add(1, Ordering::SeqCst) + 1;
            return Reply::new(200, format!(r#"{{"jwt":"jwt-{n}"}}"#)).header("content-type", "application/json");
        }
        if request.header("authorization") == "Bearer jwt-1" {
            return Reply::new(401, r#"{"error":"expired"}"#).header("content-type", "application/json");
        }
        Reply::new(200, r#"{"id":"chatcmpl-1","choices":[{"message":{"role":"assistant","content":"ok"}}]}"#).header("content-type", "application/json")
    })
    .await;
    let response = MimoFreeExecutor.execute(mimo_request(&upstream.url)).await.expect("mimo turn");
    assert_eq!(response.status, 200);
    let chats: Vec<_> = upstream.requests().into_iter().filter(|seen| seen.path.ends_with("/openai/chat")).collect();
    assert_eq!((chats.len(), bootstraps.load(Ordering::SeqCst)), (2, 2), "want two chat attempts and two bootstraps");
    assert_eq!(chats[1].header("authorization"), "Bearer jwt-2");
    assert!(!chats[1].body.is_empty() && chats[1].body == chats[0].body, "the replay did not carry the same body");
    assert!(chats[1].json()["messages"][0]["content"].as_str().unwrap().contains("You are MiMoCode"), "system marker missing");

    // An oversized bootstrap document is read no further than its cap.
    let written = Arc::new(AtomicUsize::new(0));
    let counter = written.clone();
    let bootstrap = raw_server(move |_, mut stream| {
        let counter = counter.clone();
        async move {
            read_http_request(&mut stream).await;
            endless(&mut stream, "200 OK", b'a', &counter).await;
        }
    })
    .await;
    let result = MimoFreeExecutor.execute(mimo_request(&bootstrap.url)).await;
    assert!(result.is_err(), "a 64 MiB bootstrap document was accepted");
    let read = written.load(Ordering::SeqCst);
    assert!(read < 32 << 20, "the bootstrap body was read to {read} bytes");

    // So is an oversized upstream error body.
    let written = Arc::new(AtomicUsize::new(0));
    let counter = written.clone();
    let failing = raw_server(move |_, mut stream| {
        let counter = counter.clone();
        async move {
            let request = read_http_request(&mut stream).await;
            if request.starts_with(b"POST /api/free-ai/bootstrap") {
                let body = r#"{"jwt":"valid-jwt"}"#;
                let reply = format!("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
                let _ = stream.write_all(reply.as_bytes()).await;
            } else {
                endless(&mut stream, "500 Internal Server Error", b'e', &counter).await;
            }
        }
    })
    .await;
    let response = MimoFreeExecutor.execute(mimo_request(&failing.url)).await.expect("the 500 is handed back");
    assert_eq!(response.status, 500);
    let ExecBody::Buffered(body) = response.body else { panic!("an error page must be buffered") };
    assert!(!body.is_empty() && body.len() <= busbar_policy::constants::UPSTREAM_ERR_LIMIT, "error body of {} bytes", body.len());
    let read = written.load(Ordering::SeqCst);
    assert!(read < 32 << 20, "the error body was read to {read} bytes");
}

// go: internal/proxy/executor/opencode_mimo_reasoning_test.go::TestOpencodeMimoThinkingLevels
#[test]
fn opencode_mimo_thinking_levels() {
    use busbar_providers::caps::get_thinking_levels;
    assert_eq!(
        get_thinking_levels("opencode", "mimo-v2.6-flash-free"),
        ["none", "minimal", "low", "medium", "high", "xhigh", "max"],
        "opencode mimo levels are the full OpenAI enum"
    );
    // The unqualified *mimo*v2.6* row still describes Xiaomi's own API: thinking can never be
    // disabled there, so "none" is stripped.
    assert_eq!(get_thinking_levels("xiaomi", "mimo-v2.6-flash"), ["low", "medium", "high", "xhigh"], "xiaomi mimo levels are the generic set");
}

// go: internal/proxy/executor/opencode_mimo_reasoning_test.go::TestOpencodeMimoCapabilities
#[test]
fn opencode_mimo_capabilities() {
    use busbar_providers::caps::get_capabilities_for_model;
    let caps = get_capabilities_for_model("opencode", "mimo-v2.6-flash-free");
    assert!(caps.vision && caps.audio_input && caps.video_input && caps.reasoning, "multimodal reasoning caps missing: {caps:?}");
    assert_eq!(caps.thinking_format, "openai");
    assert_eq!(caps.thinking_can_disable, Some(true));
    assert_eq!((caps.context_window, caps.max_output), (1_048_576, 131_072));
    // The lane override must not leak into Xiaomi's own API shape.
    assert_eq!(get_capabilities_for_model("xiaomi", "mimo-v2.6-flash").thinking_format, "deepseek");
}

// go: internal/proxy/executor/opencode_stealth_test.go::TestOpencodeStealthDialer_RefusesIPv6
#[tokio::test]
async fn opencode_stealth_egress_refuses_ipv6() {
    // The gate accounts free quota per egress IP and the CLI leaves over IPv4: the stealth profile
    // must never dial an IPv6 address.
    let pool = crate::pool::shared_http_pool();
    let refused = pool.client(None, crate::pool::IPV4_ONLY_PROFILE, "http://[::1]:9/v1/chat/completions", true).await;
    assert!(refused.is_err(), "an IPv6 target was dialable by the stealth profile");
    pool.client(None, crate::pool::IPV4_ONLY_PROFILE, "http://127.0.0.1:9/v1/chat/completions", true)
        .await
        .expect("an IPv4 target must stay dialable");
}
