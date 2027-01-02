use std::{net::SocketAddr, time::Instant};

use axum::{
    Router,
    body::Body,
    http::{Response, StatusCode, header},
    routing::any,
};
use bytes::Bytes;
use busbar_core::{ClientFormat, sse::SseEvent};
use busbar_providers::registry::{AuthScheme, ProviderFormat};
use serde_json::{Value, json};
use tokio::{net::TcpListener, task::JoinHandle};

use crate::{
    ClaudeExecutor, ExecBody, ExecRequest, Executor, GeminiExecutor, OpenAiExecutor,
    ResponsesExecutor, Upstream,
};

async fn serve(response: Response<Bytes>) -> (String, JoinHandle<()>) {
    serve_body(response.map(Body::from)).await
}

async fn serve_body(response: Response<Body>) -> (String, JoinHandle<()>) {
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = std::sync::Arc::new(tokio::sync::Mutex::new(Some(response.into_body())));
    let headers = std::sync::Arc::new(headers);
    let app = Router::new().fallback(any(move || {
        let headers = headers.clone();
        let bytes = bytes.clone();
        async move {
            let mut response = Response::builder().status(status);
            for (name, value) in headers.iter() {
                response = response.header(name, value);
            }
            let body = bytes.lock().await.take().unwrap_or_else(Body::empty);
            response.body(body).expect("mock response")
        }
    }));
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock upstream");
    let address: SocketAddr = listener.local_addr().expect("mock address");
    let task = tokio::spawn(async move {
        axum::serve(listener, app)
            .await
            .expect("serve mock upstream");
    });
    (format!("http://{address}/"), task)
}

fn request(
    url: String,
    format: ProviderFormat,
    client_format: ClientFormat,
    stream: bool,
) -> ExecRequest {
    ExecRequest {
        stream_recovery_enabled: false,
        stream_length_continuation_enabled: false,
        provider: "test".into(),
        model: "test-model".into(),
        upstream: Upstream {
            url,
            format,
            auth_header: None,
            auth_scheme: AuthScheme::Bearer,
            headers: vec![],
        },
        credential: String::new(),
        body: json!({"model":"test-model","messages":[{"role":"user","content":"hi"}],"stream":stream}),
        stream,
        client_format,
        connection_id: String::new(),
        auth_type: String::new(),
        api_key_id: String::new(),
        session_id: String::new(),
        conn_data: Default::default(),
        proxy_url: None,
        started: Instant::now(),
    }
}

async fn collect(body: ExecBody) -> Vec<u8> {
    match body {
        ExecBody::Buffered(bytes) => bytes.to_vec(),
        ExecBody::Stream(mut stream) => {
            let mut output = Vec::new();
            while let Some(chunk) = futures::StreamExt::next(&mut stream).await {
                output.extend_from_slice(&chunk.expect("stream chunk"));
            }
            output
        }
    }
}

#[tokio::test]
async fn connection_can_opt_in_to_private_target_validation() {
    let pool = crate::HttpPool::new();
    assert!(
        pool.validate_target_with_private_access("http://127.0.0.1:80/", false)
            .await
            .is_err()
    );
    assert!(
        pool.validate_target_with_private_access("http://127.0.0.1:80/", true)
            .await
            .is_ok()
    );
    assert!(
        pool.validate_target_with_private_access("ftp://127.0.0.1:80/", true)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn network_guard_rejects_private_destinations() {
    let error = crate::HttpPool::new()
        .validate_target_with_private_access("http://127.0.0.1:80/", false)
        .await
        .expect_err("private target");
    assert!(error.to_string().contains("private"));
}
#[tokio::test]
async fn http_pool_reuses_clients_by_proxy_and_tls_profile() {
    let pool = crate::HttpPool::new();
    let first = pool
        .client(None, "rustls-default", "http://127.0.0.1:1234/", false)
        .await
        .unwrap();
    let second = pool
        .client(None, "rustls-default", "http://127.0.0.1:1234/", false)
        .await
        .unwrap();
    let other_profile = pool
        .client(None, "rustls-other", "http://127.0.0.1:1234/", false)
        .await
        .unwrap();
    assert!(std::sync::Arc::ptr_eq(&first, &second));
    assert!(!std::sync::Arc::ptr_eq(&first, &other_profile));
}
#[tokio::test]
async fn openai_rejects_200_error_and_empty_completion() {
    for body in [
        r#"{"error":{"message":"upstream quota","status":429}}"#,
        r#"{"choices":[]}"#,
    ] {
        let (url, server) = serve(Response::new(Bytes::from(body))).await;
        let error = OpenAiExecutor
            .execute(request(
                url,
                ProviderFormat::OpenAi,
                ClientFormat::Chat,
                false,
            ))
            .await
            .err()
            .expect("invalid success response");
        assert!(matches!(
            error,
            busbar_core::Error::Upstream { status: 429, .. }
                | busbar_core::Error::Upstream { status: 502, .. }
        ));
        server.abort();
    }
}
#[tokio::test]
async fn nonstream_openai_chat_passes_json_and_error_status() {
    let (url, server) = serve(Response::new(Bytes::from(r#"{"choices":[{"message":{"role":"assistant","content":"hello"}}],"usage":{"prompt_tokens":2,"completion_tokens":1}}"#))).await;
    let response = OpenAiExecutor
        .execute(request(
            url,
            ProviderFormat::OpenAi,
            ClientFormat::Chat,
            false,
        ))
        .await
        .expect("execute");
    assert_eq!(response.status, 200);
    assert_eq!(
        serde_json::from_slice::<Value>(&collect(response.body).await).unwrap()["choices"][0]["message"]
            ["content"],
        "hello"
    );
    server.abort();

    let (url, server) = serve(
        Response::builder()
            .status(StatusCode::TOO_MANY_REQUESTS)
            .body(Bytes::from("quota"))
            .unwrap(),
    )
    .await;
    let response = OpenAiExecutor
        .execute(request(
            url,
            ProviderFormat::OpenAi,
            ClientFormat::Chat,
            false,
        ))
        .await
        .expect("status passthrough");
    assert_eq!(response.status, 429);
    assert_eq!(collect(response.body).await, b"quota");
    server.abort();
}

#[tokio::test]
async fn openai_stream_inband_errors_fail_stream() {
    let payload = "data: {\"error\":{\"message\":\"quota\",\"status\":429}}\n\n";
    let (url, server) = serve(
        Response::builder()
            .header(header::CONTENT_TYPE, "text/event-stream")
            .body(Bytes::from(payload))
            .unwrap(),
    )
    .await;
    let result = OpenAiExecutor
        .execute(request(
            url,
            ProviderFormat::OpenAi,
            ClientFormat::Chat,
            true,
        ))
        .await;
    assert!(matches!(
        result,
        Err(busbar_core::Error::Upstream { status: 429, .. })
    ));
    server.abort();
}
#[tokio::test]
async fn openai_stream_frames_and_terminal_sentinel() {
    let (url, server) = serve(
        Response::builder()
            .header(header::CONTENT_TYPE, "text/event-stream")
            .body(Bytes::from(
                "data: {\"choices\":[{\"delta\":{\"content\":\"hello\"},\"finish_reason\":\"stop\"}]}\n\n",
            ))
            .unwrap(),
    )
    .await;
    let response = OpenAiExecutor
        .execute(request(
            url,
            ProviderFormat::OpenAi,
            ClientFormat::Chat,
            true,
        ))
        .await
        .expect("execute");
    let body = collect(response.body).await;
    assert!(String::from_utf8_lossy(&body).contains("hello"));
    assert!(String::from_utf8_lossy(&body).contains("[DONE]"));
    server.abort();
}

#[tokio::test]
async fn openai_executor_translates_client_formats_in_both_directions() {
    for client_format in [
        ClientFormat::Chat,
        ClientFormat::Responses,
        ClientFormat::Claude,
    ] {
        let (url, server) = serve(Response::new(Bytes::from(r#"{"choices":[{"message":{"role":"assistant","content":"translated"}}],"usage":{"prompt_tokens":1,"completion_tokens":1}}"#))).await;
        let response = OpenAiExecutor
            .execute(request(url, ProviderFormat::OpenAi, client_format, false))
            .await
            .expect("translated response");
        assert_eq!(response.status, 200);
        let value: Value =
            serde_json::from_slice(&collect(response.body).await).expect("client JSON");
        match client_format {
            ClientFormat::Chat => {
                assert_eq!(value["choices"][0]["message"]["content"], "translated")
            }
            ClientFormat::Responses => assert_eq!(value["object"], "response"),
            ClientFormat::Claude => assert_eq!(value["type"], "message"),
        }
        server.abort();
    }
}
#[test]
fn claude_request_rewrites_invalid_tool_ids_without_breaking_pairs() {
    let input = json!({
        "model": "m",
        "messages": [
            {"role":"user","content":"run it"},
            {"role":"assistant","tool_calls":[
                {"id":"call_bad.id/with chars","type":"function","function":{"name":"run","arguments":"{}"}},
                {"id":"call_ok-123","type":"function","function":{"name":"check","arguments":"{}"}}
            ]},
            {"role":"tool","tool_call_id":"call_bad.id/with chars","content":"result-1"},
            {"role":"tool","tool_call_id":"call_ok-123","content":"result-2"}
        ]
    });
    let translated = busbar_translator::claude::translate_openai_to_claude_request(&input);
    let output =
        busbar_translator::claude::sanitize_request_for_model(&translated, false, "claude-opus-5");
    let messages = output["messages"].as_array().unwrap();
    let use_ids = messages
        .iter()
        .flat_map(|message| message["content"].as_array().into_iter().flatten())
        .filter(|block| block["type"] == "tool_use")
        .map(|block| block["id"].as_str().unwrap())
        .collect::<Vec<_>>();
    let result_ids = messages
        .iter()
        .flat_map(|message| message["content"].as_array().into_iter().flatten())
        .filter(|block| block["type"] == "tool_result")
        .map(|block| block["tool_use_id"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(use_ids.len(), 2);
    assert_eq!(result_ids.len(), 2);
    assert_eq!(use_ids, result_ids);
    assert!(use_ids.iter().all(|id| {
        id.bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    }));
    assert_eq!(use_ids[1], "call_ok-123");
}

#[test]
fn claude_developer_role_moves_into_system_prompt() {
    let output = busbar_translator::claude::translate_openai_to_claude_request(&json!({
        "messages":[{"role":"developer","content":"be terse"},{"role":"user","content":"hi"}]
    }));
    assert_eq!(output["system"], "be terse");
    assert!(
        output["messages"]
            .as_array()
            .unwrap()
            .iter()
            .all(|message| message["role"] != "developer")
    );
}

#[test]
fn claude_thinking_sampling_forces_temperature_and_drops_top_p() {
    let output = busbar_translator::claude::translate_openai_to_claude_request(&json!({
        "model":"claude-sonnet-5-5", "temperature":0.3, "top_p":0.8,
        "thinking":{"type":"adaptive"}, "messages":[{"role":"user","content":"hi"}]
    }));
    assert_eq!(output["temperature"], 1.0);
    assert!(output.get("top_p").is_none());
}

#[tokio::test]
async fn compatible_responses_preserves_upstream_error_status_and_body() {
    let body = Bytes::from_static(br#"{"error":{"message":"rate limited"}}"#);
    let (url, server) = serve(
        Response::builder()
            .status(StatusCode::TOO_MANY_REQUESTS)
            .body(body.clone())
            .unwrap(),
    )
    .await;
    let response = ResponsesExecutor
        .execute(request(
            url,
            ProviderFormat::OpenAiResponses,
            ClientFormat::Responses,
            false,
        ))
        .await
        .expect("upstream status is returned as a response");
    assert_eq!(response.status, StatusCode::TOO_MANY_REQUESTS.as_u16());
    assert_eq!(collect(response.body).await, body);
    server.abort();
}

#[tokio::test]
async fn all_protocol_executors_preserve_direct_wire_client_responses() {
    let test_cases = [
        (ProviderFormat::Claude, ClientFormat::Chat, 0),
        (ProviderFormat::Claude, ClientFormat::Responses, 0),
        (ProviderFormat::Claude, ClientFormat::Claude, 0),
        (ProviderFormat::GeminiNative, ClientFormat::Chat, 1),
        (ProviderFormat::GeminiNative, ClientFormat::Responses, 1),
        (ProviderFormat::GeminiNative, ClientFormat::Claude, 1),
        (ProviderFormat::OpenAiResponses, ClientFormat::Chat, 2),
        (ProviderFormat::OpenAiResponses, ClientFormat::Responses, 2),
        (ProviderFormat::OpenAiResponses, ClientFormat::Claude, 2),
    ];
    for (format, client_format, lane) in test_cases {
        let payload = match lane {
            0 => {
                r#"{"type":"message","role":"assistant","model":"claude","content":[{"type":"text","text":"ok"}],"usage":{"input_tokens":1,"output_tokens":2}}"#
            }
            1 => {
                r#"{"candidates":[{"content":{"parts":[{"text":"ok"}]}}],"usageMetadata":{"promptTokenCount":1,"candidatesTokenCount":2}}"#
            }
            _ => {
                r#"{"id":"resp_1","object":"response","model":"test-model","status":"completed","output":[{"type":"message","content":[{"type":"output_text","text":"ok"}]}]}"#
            }
        };
        let (mut url, server) = serve(Response::new(Bytes::from(payload))).await;
        if lane == 1 {
            url.push_str("v1/models/test-model:generateContent");
        }
        let executor: &dyn Executor = match lane {
            0 => &ClaudeExecutor,
            1 => &GeminiExecutor,
            _ => &ResponsesExecutor,
        };
        let result = executor
            .execute(request(url, format, client_format, false))
            .await;
        let response = result.expect("execute");
        assert_eq!(response.status, 200);
        let _ = collect(response.body).await;
        server.abort();
    }
}

#[tokio::test]
async fn stall_timeout_fails_slow_stream() {
    use futures::stream;
    let stream = stream::unfold(0, |index| async move {
        if index == 0 {
            Some((
                Ok::<Bytes, std::io::Error>(Bytes::from_static(b"data: first\n\n")),
                1,
            ))
        } else {
            tokio::time::sleep(std::time::Duration::from_secs(7)).await;
            Some((Ok(Bytes::from_static(b"data: next\n\n")), index + 1))
        }
    });
    let response = Response::builder()
        .header(header::CONTENT_TYPE, "text/event-stream")
        .body(Body::from_stream(stream))
        .unwrap();
    let (url, server) = serve_body(response).await;
    let response = crate::executors::execute_with_stall_timeout(
        request(url, ProviderFormat::OpenAi, ClientFormat::Chat, true),
        crate::executors::ExecutorMode::OpenAi,
        std::time::Duration::from_millis(20),
    )
    .await
    .expect("stream response");
    let ExecBody::Stream(mut body) = response.body else {
        panic!("expected stream");
    };
    assert!(
        futures::StreamExt::next(&mut body)
            .await
            .expect("first frame")
            .is_ok()
    );
    // Go `SSECopy.abort`: the dead stream is announced in-band before the failure ends it.
    let frame = futures::StreamExt::next(&mut body)
        .await
        .expect("abort frame")
        .expect("abort frame bytes");
    let frame = String::from_utf8_lossy(&frame);
    assert!(frame.contains("stream stall timeout") && !frame.contains("finish_reason"), "{frame}");
    let error = futures::StreamExt::next(&mut body)
        .await
        .expect("stall error")
        .unwrap_err();
    assert!(error.to_string().contains("stream stall timeout"));
    server.abort();
}

// Go geminiNonStream: a 200 error envelope keeps the provider's reason.
#[tokio::test]
async fn gemini_nonstream_200_error_envelope_is_the_upstream_failure() {
    let (url, server) = serve(
        Response::builder()
            .header(header::CONTENT_TYPE, "application/json")
            .body(Bytes::from_static(
                br#"{"error":{"code":429,"message":"quota spent","status":"RESOURCE_EXHAUSTED"}}"#,
            ))
            .unwrap(),
    )
    .await;
    let error = GeminiExecutor
        .execute(request(url, ProviderFormat::GeminiNative, ClientFormat::Chat, false))
        .await
        .err()
        .expect("failure");
    match error {
        busbar_core::Error::Upstream { body, .. } => assert!(body.contains("quota spent"), "{body}"),
        other => panic!("{other:?}"),
    }
    server.abort();
}

/// Reads a whole stream response: the body text and the failure that ended it, if any.
async fn drain(body: ExecBody) -> (String, Option<busbar_core::Error>) {
    let ExecBody::Stream(mut stream) = body else {
        panic!("expected stream");
    };
    let mut text = Vec::new();
    while let Some(item) = futures::StreamExt::next(&mut stream).await {
        match item {
            Ok(chunk) => text.extend_from_slice(&chunk),
            Err(error) => return (String::from_utf8_lossy(&text).into_owned(), Some(error)),
        }
    }
    (String::from_utf8_lossy(&text).into_owned(), None)
}

// Go SSECopy: a bare [DONE] gains its finish_reason frame first.
#[tokio::test]
async fn chat_relay_gives_a_bare_done_its_finish_reason() {
    let (url, server) = serve(
        Response::builder()
            .header(header::CONTENT_TYPE, "text/event-stream")
            .body(Bytes::from_static(
                b"data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"}}]}\n\ndata: [DONE]\n\n",
            ))
            .unwrap(),
    )
    .await;
    let response = OpenAiExecutor
        .execute(request(url, ProviderFormat::OpenAi, ClientFormat::Chat, true))
        .await
        .expect("stream");
    let (text, failure) = drain(response.body).await;
    assert!(failure.is_none(), "{failure:?}");
    let terminal = text.find("\"finish_reason\":\"stop\"").expect(&text);
    assert!(terminal < text.rfind("[DONE]").unwrap(), "{text}");
    assert_eq!(text.matches("[DONE]").count(), 1, "{text}");
    server.abort();
}

// Go SSECopy: a provider-injected error is swallowed and fails the turn.
#[tokio::test]
async fn chat_relay_swallows_a_late_inband_error_and_fails_the_turn() {
    let (url, server) = serve(
        Response::builder()
            .header(header::CONTENT_TYPE, "text/event-stream")
            .body(Bytes::from_static(
                b"data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"}}]}\n\ndata: {\"choices\":[],\"error\":{\"message\":\"downstream died\",\"code\":502}}\n\ndata: [DONE]\n\n",
            ))
            .unwrap(),
    )
    .await;
    let response = OpenAiExecutor
        .execute(request(url, ProviderFormat::OpenAi, ClientFormat::Chat, true))
        .await
        .expect("stream");
    let (text, failure) = drain(response.body).await;
    assert!(matches!(failure, Some(busbar_core::Error::Upstream { .. })), "{failure:?} {text}");
    assert!(text.contains("downstream died"), "{text}");
    assert!(!text.contains("\"finish_reason\":\"stop\""), "{text}");
    server.abort();
}

// Go PendingCompletionFlushTimeout: the deferred response.completed is flushed.
#[tokio::test]
async fn responses_client_gets_completed_when_the_usage_trailer_never_comes() {
    use futures::stream;
    let stream = stream::unfold(0, |index| async move {
        match index {
            0 => Some((
                Ok::<Bytes, std::io::Error>(Bytes::from_static(
                    b"data: {\"id\":\"c\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"}}]}\n\ndata: {\"id\":\"c\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                )),
                1,
            )),
            _ => {
                tokio::time::sleep(std::time::Duration::from_secs(120)).await;
                None
            }
        }
    });
    let (url, server) = serve_body(
        Response::builder()
            .header(header::CONTENT_TYPE, "text/event-stream")
            .body(Body::from_stream(stream))
            .unwrap(),
    )
    .await;
    let response = tokio::time::timeout(
        std::time::Duration::from_secs(20),
        crate::executors::execute_with_stall_timeout(
            request(url, ProviderFormat::OpenAi, ClientFormat::Responses, true),
            crate::executors::ExecutorMode::OpenAi,
            std::time::Duration::from_secs(60),
        ),
    )
    .await
    .expect("executor answers")
    .expect("stream");
    let (text, failure) = tokio::time::timeout(std::time::Duration::from_secs(20), drain(response.body))
        .await
        .expect("the relay must release the held-open upstream");
    assert!(failure.is_none(), "{failure:?}");
    assert!(text.contains("response.completed"), "{text}");
    server.abort();
}
#[tokio::test]
async fn gzip_response_is_decompressed() {
    use std::io::Write;
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder
        .write_all(br#"{"choices":[{"message":{"role":"assistant","content":"compressed"}}]}"#)
        .unwrap();
    let compressed = encoder.finish().unwrap();
    let (url, server) = serve(
        Response::builder()
            .header(header::CONTENT_ENCODING, "gzip")
            .body(Bytes::from(compressed))
            .unwrap(),
    )
    .await;
    let response = OpenAiExecutor
        .execute(request(
            url,
            ProviderFormat::OpenAi,
            ClientFormat::Chat,
            false,
        ))
        .await
        .expect("gzip response");
    assert_eq!(
        serde_json::from_slice::<Value>(&collect(response.body).await).unwrap()["choices"][0]["message"]
            ["content"],
        "compressed"
    );
    server.abort();
}
#[tokio::test]
async fn sse_parser_preserves_frame_boundaries() {
    let events = busbar_core::sse::SseParser::new().push(b"data: one\n\ndata: [DONE]\n\n");
    assert_eq!(events.len(), 2);
    assert!(events[1].is_done());
    assert_eq!(
        SseEvent::data("x").encode(),
        Bytes::from_static(b"data: x\n\n")
    );
}
