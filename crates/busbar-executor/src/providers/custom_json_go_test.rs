use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use http::{HeaderMap, header};
use serde_json::{Value, json};

use super::CustomJsonExecutor;
use crate::{ExecBody, Executor, Upstream, providers::test_support::{MockReq, MockResp, spawn_mock}};

fn request(url: &str, config: Value, stream: bool) -> crate::ExecRequest {
    let mut conn_data = serde_json::Map::new();
    conn_data.insert("allowPrivateNetworking".into(), Value::Bool(true));
    conn_data.insert("apiType".into(), json!("custom-json"));
    conn_data.insert("baseUrl".into(), json!(format!("{url}/api/run?version=2")));
    conn_data.insert("customJson".into(), config);
    crate::ExecRequest {
        stream_recovery_enabled: false,
        stream_length_continuation_enabled: false,
        provider: "openai-compatible-custom-json-test".into(),
        model: "custom-model".into(),
        upstream: Upstream {
            url: format!("{url}/api/run?version=2"),
            format: busbar_providers::registry::ProviderFormat::OpenAi,
            auth_header: None,
            auth_scheme: busbar_providers::registry::AuthScheme::Bearer,
            headers: Vec::new(),
        },
        credential: "test-secret".into(),
        body: json!({"model":"custom-model","messages":[{"role":"user","content":"hello"}],"stream":false}),
        stream,
        client_format: busbar_core::ClientFormat::Chat,
        connection_id: String::new(),
        auth_type: String::new(),
        api_key_id: String::new(),
        session_id: String::new(),
        conn_data,
        proxy_url: None,
        started: std::time::Instant::now(),
    }
}

// go: internal/proxy/executor/custom_json_test.go::TestForwardCustomJSON_SendsConfiguredRequestAndNormalizesReply
#[tokio::test]
async fn sends_templated_request_and_normalizes_reply() {
    let captured = Arc::new(std::sync::Mutex::new(None::<MockReq>));
    let store = Arc::clone(&captured);
    let base = spawn_mock(move |request| {
        *store.lock().unwrap() = Some(request);
        MockResp::json(200, r#"{"data":{"answers":[{"text":"示例回复"}]}}"#)
    }).await;
    let config = json!({"method":"PATCH","authType":"api-key","authHeader":"X-Service-Key","headers":{"X-App":"busbar"},"requestTemplate":{"question":"{{prompt}}","model":"{{model}}"},"responsePath":"data.answers[0].text"});
    let response = CustomJsonExecutor.execute(request(&base, config, false)).await.unwrap();
    let request = captured.lock().unwrap().take().unwrap();
    assert_eq!(request.method, "PATCH");
    assert_eq!(request.headers.get("x-service-key").unwrap(), "test-secret");
    assert_eq!(request.headers.get("x-app").unwrap(), "busbar");
    assert!(!request.headers.contains_key(header::AUTHORIZATION), "an api-key auth type must not also send Authorization");
    let body: Value = serde_json::from_slice(&request.body).unwrap();
    assert_eq!(body, json!({"question":"hello","model":"custom-model"}));
    let ExecBody::Buffered(body) = response.body else { panic!("expected buffered completion") };
    let completion: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(completion["object"], "chat.completion");
    assert_eq!(completion["choices"][0]["message"]["content"], "示例回复");
    assert_eq!(completion["choices"][0]["finish_reason"], "stop");
}

// go: internal/proxy/executor/custom_json_test.go::TestForwardCustomJSON_StreamsCompleteSSEFraming
#[tokio::test]
async fn streams_complete_sse_and_does_not_forward_stream_flag() {
    let captured = Arc::new(std::sync::Mutex::new(None::<Value>));
    let store = Arc::clone(&captured);
    let base = spawn_mock(move |request| {
        *store.lock().unwrap() = serde_json::from_slice(&request.body).ok();
        MockResp::json(200, r#"{"answer":"hello\nworld"}"#)
    }).await;
    let response = CustomJsonExecutor.execute(request(&base, json!({"responsePath":"answer"}), true)).await.unwrap();
    assert_eq!(response.headers.get(header::CONTENT_TYPE).unwrap(), "text/event-stream");
    let ExecBody::Stream(mut stream) = response.body else { panic!("expected SSE stream") };
    use futures::StreamExt;
    let mut output = Vec::new();
    while let Some(chunk) = stream.next().await { output.extend_from_slice(&chunk.unwrap()); }
    let output = String::from_utf8(output).unwrap();
    assert!(output.contains(r#""content":"hello\nworld""#));
    assert!(output.contains(r#""finish_reason":"stop""#));
    assert!(output.contains("data: [DONE]"));
    assert!(captured.lock().unwrap().as_ref().unwrap().get("stream").is_none());
}

// go: internal/proxy/executor/custom_json_test.go::TestForwardCustomJSON_NoAuthSendsNoCredential
#[tokio::test]
async fn no_auth_sends_no_credential() {
    let headers = Arc::new(std::sync::Mutex::new(HeaderMap::new()));
    let store = Arc::clone(&headers);
    let base = spawn_mock(move |request| {
        *store.lock().unwrap() = request.headers;
        MockResp::json(200, r#"{"answer":"OK"}"#)
    }).await;
    let mut request = request(&base, json!({"authType":"none","responsePath":"answer"}), false);
    request.credential.clear();
    CustomJsonExecutor.execute(request).await.unwrap();
    assert!(!headers.lock().unwrap().contains_key(header::AUTHORIZATION));
}

// go: internal/proxy/executor/custom_json_test.go::TestForwardCustomJSON_ErrorsAreNotReplayed
#[tokio::test]
async fn errors_are_not_replayed_and_keep_upstream_status() {
    for status in [429, 502, 503, 504, 403] {
        let calls = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&calls);
        let base = spawn_mock(move |_| {
            count.fetch_add(1, Ordering::SeqCst);
            MockResp::json(status, r#"{"error":"business error"}"#)
        }).await;
        let result = CustomJsonExecutor.execute(request(&base, json!({}), false)).await;
        assert!(matches!(result, Ok(crate::ExecResponse { status: actual, .. }) if actual == status));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}

// go: internal/proxy/executor/custom_json_test.go::TestForwardCustomJSON_UnmappableResponseIs502
#[tokio::test]
async fn unmappable_response_is_502() {
    for reply in ["<html>not JSON</html>", r#"{"unexpected":true}"#] {
        let body = reply.to_owned();
        let base = spawn_mock(move |_| MockResp::json(200, &body)).await;
        assert!(matches!(CustomJsonExecutor.execute(request(&base, json!({}), false)).await, Err(busbar_core::Error::Upstream { status: 502, body }) if body.contains("Custom JSON response:")));
    }
}

// A text/plain 403 is what a shared transport could read as a failed proxy and replay; from the
// business endpoint itself a replay would run its operation twice.
// go: internal/proxy/executor/custom_json_test.go::TestForwardCustomJSON_PlainText403IsNotReplayed
#[tokio::test]
async fn plain_text_403_is_not_replayed() {
    let calls = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&calls);
    let base = spawn_mock(move |_| {
        count.fetch_add(1, Ordering::SeqCst);
        MockResp::bytes(403, "text/plain; charset=utf-8", b"forbidden by business rule".to_vec())
    })
    .await;
    let response = CustomJsonExecutor.execute(request(&base, json!({}), false)).await.unwrap();
    assert_eq!(response.status, 403);
    let ExecBody::Buffered(body) = response.body else { panic!("expected the upstream body") };
    assert_eq!(&body[..], b"forbidden by business rule");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

// go: internal/proxy/executor/custom_json_test.go::TestForwardCustomJSON_EmptyReplyIsServed
// go: internal/proxy/executor/custom_json_test.go::TestForwardCustomJSON_Non200SuccessIsServed
#[tokio::test]
async fn empty_reply_is_served_and_non_200_success_is_accepted() {
    for (status, reply) in [(200, r#"{"answer":""}"#), (201, r#"{"answer":"created"}"#), (202, r#"{"answer":"created"}"#)] {
        let reply = reply.to_owned();
        let base = spawn_mock(move |_| MockResp::json(status, &reply)).await;
        let response = CustomJsonExecutor.execute(request(&base, json!({"responsePath":"answer"}), false)).await.unwrap();
        assert_eq!(response.status, 200);
        let ExecBody::Buffered(body) = response.body else { panic!("expected buffered completion") };
        let completion: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(completion["choices"][0]["message"]["content"], if status == 200 { "" } else { "created" });
    }
}
