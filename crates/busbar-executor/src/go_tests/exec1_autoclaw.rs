//! AutoClaw request signing, wire contract, and non-stream folding ports.

use std::sync::{Arc, Mutex};

use futures::StreamExt;
use md5::Digest;
use busbar_core::ClientFormat;
use busbar_providers::registry::ProviderFormat;
use serde_json::{Value, json};

use super::{
    exec::exec,
    support::{Reply, mock},
};
use crate::{Executor, providers::autoclaw::AutoclawExecutor};

fn autoclaw_request(url: &str, credential: &str, body: Value, stream: bool) -> crate::ExecRequest {
    let mut request = exec(
        "autoclaw",
        "zai_glm-5.3-flash",
        url,
        ProviderFormat::OpenAi,
        ClientFormat::Chat,
        body,
        stream,
    );
    request.credential = credential.into();
    request.conn_data.insert("baseUrl".into(), json!(url));
    request
}

fn response(status: u16, body: &'static str, content_type: &'static str) -> Reply {
    Reply::new(status, body).header("content-type", content_type)
}

// go: internal/proxy/executor/autoclaw_test.go::TestAutoclawExecutorWireShape
#[tokio::test]
async fn autoclaw_request_uses_desktop_wire_shape() {
    let captured = Arc::new(Mutex::new(None));
    let sink = Arc::clone(&captured);
    let upstream = mock(move |_, request| {
        if request.path == "/userapi/v1/refresh" {
            return response(
                200,
                r#"{"code":0,"data":{"access_token":"access"}}"#,
                "application/json",
            );
        }
        *sink.lock().unwrap() = Some((
            request.header("x-request-model").to_owned(),
            request.header("x-authorization").to_owned(),
            request.json(),
        ));
        response(
            200,
            "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n",
            "text/event-stream",
        )
    })
    .await;
    let request = autoclaw_request(
        &upstream.url,
        "refresh|device|key",
        json!({"model":"zai_glm-5.3-flash","messages":[{"role":"user","content":"hi"}]}),
        true,
    );
    let response = AutoclawExecutor.execute(request).await.unwrap();
    let mut stream = match response.body {
        crate::ExecBody::Stream(stream) => stream,
        _ => panic!("expected SSE stream"),
    };
    assert!(stream.next().await.is_some());
    let (model, auth, body) = captured.lock().unwrap().take().unwrap();
    assert_eq!(model, "zai_glm-5.3-flash");
    assert_eq!(auth, "Bearer access");
    assert_eq!(body["stream"], true);
}

// go: internal/proxy/executor/autoclaw_test.go::TestAutoclawExecutor401RetryHitsOverrideBaseURL
#[tokio::test]
async fn autoclaw_retries_chat_401_on_configured_base_url() {
    let chats = Arc::new(Mutex::new(0));
    let chat_count = Arc::clone(&chats);
    let upstream = mock(move |_, request| {
        if request.path == "/userapi/v1/refresh" {
            response(
                200,
                r#"{"code":0,"data":{"access_token":"access"}}"#,
                "application/json",
            )
        } else {
            let mut count = chat_count.lock().unwrap();
            *count += 1;
            if *count == 1 {
                response(
                    401,
                    r#"{"code":401,"message":"token expired"}"#,
                    "application/json",
                )
            } else {
                response(
                    200,
                    "data: {\"choices\":[{\"delta\":{\"content\":\"retry-ok\"}}]}\n\n",
                    "text/event-stream",
                )
            }
        }
    })
    .await;
    let request = autoclaw_request(
        &upstream.url,
        "refresh|device|key",
        json!({"model":"zai_glm-5.3-flash","messages":[]}),
        true,
    );
    let response = AutoclawExecutor.execute(request).await.unwrap();
    let mut stream = match response.body {
        crate::ExecBody::Stream(stream) => stream,
        _ => panic!("expected SSE stream"),
    };
    let mut output = Vec::new();
    while let Some(chunk) = stream.next().await {
        output.extend_from_slice(&chunk.unwrap());
    }
    assert!(String::from_utf8_lossy(&output).contains("retry-ok"));
    assert_eq!(*chats.lock().unwrap(), 2);
}

// go: internal/proxy/executor/autoclaw_test.go::TestAutoclawExecutorNonStreamFoldsSSEIntoJSON
#[tokio::test]
async fn autoclaw_nonstream_folds_sse_and_usage() {
    let upstream = mock(|_, request| {
        if request.path == "/userapi/v1/refresh" { return response(200, r#"{"code":0,"data":{"access_token":"access"}}"#, "application/json"); }
        response(200, concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"hello \"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"world\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":7,\"completion_tokens\":2,\"total_tokens\":9}}\n\n",
            "data: [DONE]\n\n"
        ), "text/event-stream")
    }).await;
    let request = autoclaw_request(
        &upstream.url,
        "refresh|device|key",
        json!({"model":"zai_glm-5.3-flash","messages":[]}),
        false,
    );
    let response = AutoclawExecutor.execute(request).await.unwrap();
    let body = match response.body {
        crate::ExecBody::Buffered(body) => body,
        _ => panic!("expected JSON response"),
    };
    let result: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        result
            .pointer("/choices/0/message/content")
            .and_then(Value::as_str),
        Some("hello world")
    );
    assert_eq!(
        result
            .pointer("/usage/total_tokens")
            .and_then(Value::as_u64),
        Some(9)
    );
}

// go: internal/proxy/executor/autoclaw_test.go::TestAutoclawExecutorHonoursConnectionBaseURL
#[tokio::test]
async fn autoclaw_uses_connection_base_url_for_refresh_and_chat() {
    let upstream = mock(|_, request| {
        if request.path == "/userapi/v1/refresh" {
            response(
                200,
                r#"{"code":0,"data":{"access_token":"access"}}"#,
                "application/json",
            )
        } else {
            response(
                200,
                "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\n",
                "text/event-stream",
            )
        }
    })
    .await;
    let request = autoclaw_request(
        &upstream.url,
        "refresh|device|key",
        json!({"model":"zai_auto","messages":[]}),
        true,
    );
    AutoclawExecutor.execute(request).await.unwrap();
    assert_eq!(upstream.hits(), 2);
    let paths: Vec<_> = upstream
        .requests()
        .into_iter()
        .map(|request| request.path)
        .collect();
    assert!(paths.iter().any(|path| path == "/userapi/v1/refresh"));
    assert!(
        paths
            .iter()
            .any(|path| path == "/autoclaw-proxy/proxy/autoclaw/chat/completions")
    );
}

// go: internal/proxy/executor/autoclaw_appkey_test.go::TestAutoclawExecutorSignsWithOperatorSuppliedAppKey
#[tokio::test]
async fn autoclaw_app_key_signs_chat_request() {
    let captured = Arc::new(Mutex::new(None));
    let sink = Arc::clone(&captured);
    let upstream = mock(move |_, request| {
        if request.path == "/userapi/v1/refresh" {
            return response(
                200,
                r#"{"code":0,"data":{"access_token":"access"}}"#,
                "application/json",
            );
        }
        *sink.lock().unwrap() = Some((
            request.header("x-auth-appid").to_owned(),
            request.header("x-auth-timestamp").to_owned(),
            request.header("x-auth-sign").to_owned(),
        ));
        response(
            200,
            "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\n",
            "text/event-stream",
        )
    })
    .await;
    let request = autoclaw_request(
        &upstream.url,
        "refresh|device|operator-key",
        json!({"model":"zai_auto","messages":[]}),
        true,
    );
    AutoclawExecutor.execute(request).await.unwrap();
    let (id, timestamp, signature) = captured.lock().unwrap().take().unwrap();
    assert_eq!(id, "100003");
    let message = format!("100003&{timestamp}&operator-key");
    assert_eq!(
        signature,
        format!("{:x}", md5::Md5::digest(message.as_bytes()))
    );
}
