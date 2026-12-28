//! Batch of ported Go tests.

use super::super::{exec::exec, support::{mock, Reply}};
use crate::{ExecBody, Executor, providers::grok_web::GrokWebExecutor};
use futures::StreamExt;
use busbar_core::ClientFormat;
use busbar_providers::registry::ProviderFormat;
use serde_json::{Value, json};

fn grok_request(url: &str, body: Value, stream: bool) -> crate::ExecRequest {
    let mut request = exec("grok-web", "grok-4", url, ProviderFormat::OpenAi, ClientFormat::Chat, body, stream);
    request.credential = "sso=abc; sso-rw=rw".into();
    request
}

async fn grok_body(response: crate::ExecResponse) -> (Value, String) {
    match response.body {
        ExecBody::Buffered(body) => (serde_json::from_slice(&body).unwrap(), String::new()),
        ExecBody::Stream(mut stream) => {
            let mut output = Vec::new();
            while let Some(chunk) = stream.next().await { output.extend_from_slice(&chunk.unwrap()); }
            (Value::Null, String::from_utf8(output).unwrap())
        }
    }
}

// go: internal/proxy/executor/grok_web_test.go::TestForwardGrokWebStream
#[tokio::test]
async fn grok_forward_stream_relays_tokens_and_done() {
    let upstream = mock(|_, request| {
        assert_eq!(request.header("cookie"), "sso=abc; sso-rw=rw");
        assert!(!request.header("x-statsig-id").is_empty());
        assert!(request.header("traceparent").starts_with("00-"));
        Reply::new(200, r#"{"result":{"response":{"token":"Hello"}}}
{"result":{"response":{"token":" world"}}}
{"result":{"response":{"modelResponse":{"message":"Hello world"}}}}
{"result":{"response":{"token":"!"}}}"#)
            .header("content-type", "application/json")
    }).await;
    let response = GrokWebExecutor.execute(grok_request(&upstream.url, json!({"model":"grok-4.1-fast","messages":[{"role":"user","content":"hi"}]}), true)).await.unwrap();
    let (body, stream) = grok_body(response).await;
    assert!(body.is_null());
    for expected in ["\"role\":\"assistant\"", "\"content\":\"Hello\"", "\"content\":\" world\"", "\"content\":\"Hello world\"", "\"content\":\"!\"", "\"finish_reason\":\"stop\"", "data: [DONE]"] {
        assert!(stream.contains(expected), "missing {expected:?}: {stream}");
    }
}

// go: internal/proxy/executor/grok_web_test.go::TestForwardGrokWebNonStream
#[tokio::test]
async fn grok_forward_nonstream_folds_token_content() {
    let upstream = mock(|_, _| Reply::new(200, r#"{"result":{"response":{"token":"Hel"}}}
{"result":{"response":{"token":"lo"}}}"#)).await;
    let response = GrokWebExecutor.execute(grok_request(&upstream.url, json!({"model":"grok-4","messages":[{"role":"user","content":"hi"}]}), false)).await.unwrap();
    let (body, _) = grok_body(response).await;
    assert_eq!(body["choices"].as_array().unwrap().len(), 1);
    assert_eq!(body["choices"][0]["message"]["content"], "Hello");
    assert_eq!(body["choices"][0]["finish_reason"], "stop");
}

// go: internal/proxy/executor/grok_web_test.go::TestForwardGrokWebRefusals
#[tokio::test]
async fn grok_forward_refuses_cloudflare_missing_cookie_and_empty_messages() {
    let blocked = mock(|_, _| Reply::new(403, "<html><title>Just a moment...</title></html>")).await;
    let error = match GrokWebExecutor.execute(grok_request(&blocked.url, json!({"model":"grok-4","messages":[{"role":"user","content":"hi"}]}), false)).await {
        Err(error) => error,
        Ok(_) => panic!("Cloudflare challenge must be refused"),
    };
    assert!(error.to_string().contains("Cloudflare challenge"), "{error}");
    let mut no_cookie = grok_request(&blocked.url, json!({"model":"grok-4","messages":[{"role":"user","content":"hi"}]}), false);
    no_cookie.credential.clear();
    let error = match GrokWebExecutor.execute(no_cookie).await {
        Err(error) => error,
        Ok(_) => panic!("missing cookie must be refused"),
    };
    assert!(error.to_string().contains("Cookie header"), "{error}");
    let error = match GrokWebExecutor.execute(grok_request(&blocked.url, json!({"model":"grok-4","messages":[]}), false)).await {
        Err(error) => error,
        Ok(_) => panic!("empty messages must be refused"),
    };
    assert!(error.to_string().contains("messages"), "{error}");
}

// go: internal/proxy/executor/grok_web_test.go::TestForwardGrokWebToolMarkup
#[tokio::test]
async fn grok_forward_markup_emits_tool_calls_and_injects_manifest() {
    let upstream = mock(|_, request| {
        let payload = request.json();
        assert!(payload["message"].as_str().unwrap().contains("CLIENT_TOOLS:"));
        assert!(payload["message"].as_str().unwrap().contains("1. name: web_search"));
        Reply::new(200, r#"{"result":{"response":{"token":"Let me search: <tool_call>{\"name\":\"web_search\",\"arguments\":{\"query\":\"go gopher\"}}"}}}
{"result":{"response":{"token":"</tool_call>"}}}"#)
    }).await;
    let body = json!({"model":"grok-4","messages":[{"role":"user","content":"search go gopher"}],"tools":[{"type":"function","function":{"name":"web_search","description":"web search","parameters":{"type":"object","properties":{"query":{"type":"string"}},"required":["query"]}}}]});
    let (_, stream) = grok_body(GrokWebExecutor.execute(grok_request(&upstream.url, body, true)).await.unwrap()).await;
    assert!(stream.contains("\"tool_calls\"") && stream.contains("\"name\":\"web_search\""), "{stream}");
    assert!(stream.contains("\"finish_reason\":\"tool_calls\""), "{stream}");
    assert!(!stream.contains("<tool_call>"), "{stream}");
}

// go: internal/proxy/executor/grok_web_test.go::TestForwardGrokWebNativeCard
#[tokio::test]
async fn grok_forward_native_card_maps_to_declared_bash_tool() {
    let upstream = mock(|_, _| Reply::new(200, r#"{"result":{"response":{"toolUsageCardId":"card-1","toolUsageCard":{"bash":{"args":{"command":"ls -la"}}}}}}
{"result":{"response":{"token":"done"}}}"#)).await;
    let body = json!({"model":"grok-4","messages":[{"role":"user","content":"list files"}],"tools":[{"type":"function","function":{"name":"bash","description":"run a shell command","parameters":{"type":"object","properties":{"command":{"type":"string"}},"required":["command"]}}}]});
    let (_, stream) = grok_body(GrokWebExecutor.execute(grok_request(&upstream.url, body, true)).await.unwrap()).await;
    assert!(stream.contains("\"name\":\"bash\"") && stream.contains("ls -la"), "{stream}");
    assert!(stream.contains("\"finish_reason\":\"tool_calls\""), "{stream}");
}

