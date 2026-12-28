//! Batch of ported Go tests.

use super::super::{
    exec::{drain, exec},
    support::{Reply, mock},
};
use crate::{Executor, providers::{gemini_web::GeminiWebExecutor, opencode::OpenCodeExecutor}};
use busbar_core::{ClientFormat, Error};
use busbar_providers::{caps, registry::ProviderFormat};
use serde_json::{Value, json};

const FREE_SSE: &str = "data: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"}}]}\n\ndata: [DONE]\n\n";

// go: internal/proxy/executor/gemini_web_test.go::TestGeminiWebCarriesTheConnectionProxyIntoTheTLSStack
#[tokio::test]
async fn gemini_web_uses_the_connection_proxy() {
    const PAGE: &str = r#"<script>{"cfb2h":"boq_test-bl","FdrFJe":"1234567890"}</script>"#;
    let proxy = mock(|_, request| {
        let body = if request.path == "/app" { PAGE } else { "" };
        Reply::new(200, body).header("content-type", "text/html")
    })
    .await;
    let direct = mock(|_, request| {
        let body = if request.path == "/app" { PAGE } else { "" };
        Reply::new(200, body).header("content-type", "text/html")
    })
    .await;

    // A session (cookie jar and TLS client) belongs to its credential, so each route gets its own.
    let request_for = |base: &str, proxy_url: Option<String>, credential: &str| {
        let mut request = exec(
            "gemini-web",
            "unavailable-model",
            &format!("{base}/app"),
            ProviderFormat::OpenAi,
            ClientFormat::Chat,
            json!({"model":"unavailable-model","messages":[{"role":"user","content":"ping"}]}),
            false,
        );
        request.proxy_url = proxy_url;
        request.credential = credential.into();
        request
    };

    // Assigned egress goes through the connection proxy, including the bootstrap and RPC calls.
    assert!(GeminiWebExecutor
        .execute(request_for(&direct.url, Some(proxy.url.clone()), "SID=proxied"))
        .await
        .is_err());
    let proxied = proxy.requests();
    assert_eq!(proxied.len(), 2, "Gemini Web requests must use assigned proxy");
    assert_eq!(proxied[0].path, "/app");
    assert!(proxied[1].path.ends_with("/batchexecute"));
    assert_eq!(direct.hits(), 0, "assigned proxy must prevent direct egress");

    // Without an assigned proxy, the same session goes directly to its origin.
    assert!(GeminiWebExecutor
        .execute(request_for(&direct.url, None, "SID=direct"))
        .await
        .is_err());
    let direct_requests = direct.requests();
    assert_eq!(direct_requests.len(), 2);
    assert_eq!(direct_requests[0].path, "/app");
    assert!(direct_requests[1].path.ends_with("/batchexecute"));
    assert_eq!(proxy.hits(), 2, "unproxied requests must not use prior proxy");
}

/// The model id and body the lane sends upstream for one free-tier request.
async fn glm_wire(model_or_body: Value, stream: bool) -> (u16, Value, String) {
    let upstream = mock(|_, _| Reply::new(200, FREE_SSE).header("content-type", "text/event-stream")).await;
    let request = exec("opencode", "glm-5.3-flash-free", &upstream.url, ProviderFormat::OpenAi, ClientFormat::Chat, model_or_body, stream);
    let response = OpenCodeExecutor.execute(request).await.expect("ForwardOpencode");
    let status = response.status;
    let (body, _) = drain(response).await;
    let sent = upstream.requests().last().expect("the upstream was called").json();
    (status, sent, body)
}

// go: internal/proxy/executor/glm_free_outbound_test.go::TestGLM53FlashFree_OutboundWireScenarios
#[tokio::test]
async fn glm_53_flash_free_outbound_wire_scenarios() {
    // CapabilityCheck
    for (provider, model) in [
        ("opencode", "glm-5.3-flash"),
        ("", "glm-5.3-flash-free"),
        ("opencode", "glm-5.3-flash-free"),
        ("opencode-go", "glm-5.3-flash"),
    ] {
        assert!(
            caps::get_capabilities_for_model(provider, model).reasoning,
            "expected Reasoning=true for ({provider}, {model})"
        );
    }
    for (provider, model) in [("opencode", "glm-5.3-flash"), ("", "glm-5.3-flash-free")] {
        assert!(
            caps::get_capabilities_detail_for_model(provider, model).reasoning,
            "expected Detail.Reasoning=true for ({provider}, {model})"
        );
    }

    // NoIntent_DoesNotInjectReasoningParams: upstream answers 400 if a reasoning parameter leaks.
    let upstream = mock(|_, request| {
        let sent = request.json();
        if ["reasoning_effort", "thinking", "enable_thinking"].iter().any(|key| !sent[*key].is_null()) {
            return Reply::new(400, r#"{"error":{"message":"unexpected reasoning parameter without intent","type":"invalid_request_error","code":400}}"#)
                .header("content-type", "application/json");
        }
        Reply::new(200, "data: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hello from glm\"}}]}\n\ndata: [DONE]\n\n")
            .header("content-type", "text/event-stream")
    })
    .await;
    let request = exec(
        "opencode",
        "glm-5.3-flash-free",
        &upstream.url,
        ProviderFormat::OpenAi,
        ClientFormat::Chat,
        json!({"model":"glm-5.3-flash-free","messages":[{"role":"user","content":"ping"}]}),
        true,
    );
    let response = OpenCodeExecutor.execute(request).await.expect("unexpected ForwardOpencode error");
    assert_eq!(response.status, 200);
    let (stream, _) = drain(response).await;
    assert!(stream.contains("hello from glm"), "stream = {stream}");
    let sent = upstream.requests().last().unwrap().json();
    for key in ["reasoning_effort", "thinking", "enable_thinking"] {
        assert!(sent[key].is_null(), "outbound wire MUST NOT contain {key} when client has no intent, got: {}", sent[key]);
    }
    assert_eq!(sent["stream"], true, "outbound wire must enforce stream=true for opencode free tier");
    assert_eq!(sent["model"], "glm-5.3-flash-free");

    // ExplicitIntent_PreservedOnOutboundWire
    for (name, body, key, want) in [
        ("effort_low", json!({"model":"glm-5.3-flash-free","reasoning_effort":"low","messages":[{"role":"user","content":"calc"}]}), "reasoning_effort", json!("low")),
        ("effort_medium", json!({"model":"glm-5.3-flash-free","reasoning_effort":"medium","messages":[{"role":"user","content":"calc"}]}), "reasoning_effort", json!("medium")),
        ("effort_high", json!({"model":"glm-5.3-flash-free","reasoning_effort":"high","messages":[{"role":"user","content":"calc"}]}), "reasoning_effort", json!("high")),
        ("thinking_enabled", json!({"model":"glm-5.3-flash-free","thinking":{"type":"enabled"},"messages":[{"role":"user","content":"calc"}]}), "thinking", json!({"type":"enabled"})),
        ("thinking_budget", json!({"model":"glm-5.3-flash-free","thinking":{"type":"enabled","budget_tokens":2048},"messages":[{"role":"user","content":"calc"}]}), "thinking", json!({"type":"enabled","budget_tokens":2048})),
    ] {
        let (status, sent, _) = glm_wire(body, true).await;
        assert_eq!(status, 200, "{name}");
        assert_eq!(sent[key], want, "{name}: wire field {key}");
    }

    // ModelPrefixStripping
    for (input, expected) in [
        ("opencode/glm-5.3-flash-free", "glm-5.3-flash-free"),
        ("oc/glm-5.3-flash-free", "glm-5.3-flash-free"),
        ("glm-5.3-flash-free(medium)", "glm-5.3-flash-free"),
    ] {
        let (_, sent, _) = glm_wire(json!({"model":input,"messages":[{"role":"user","content":"hi"}]}), true).await;
        assert_eq!(sent["model"], expected, "input {input}");
    }

    // NonStreamingConversion: the lane streams upstream and folds the answer back into JSON.
    let (status, _, body) = glm_wire(json!({"model":"glm-5.3-flash-free","messages":[{"role":"user","content":"hi"}]}), false).await;
    assert_eq!(status, 200);
    let folded: Value = serde_json::from_str(&body).unwrap_or_else(|error| panic!("non-streaming response is not JSON: {error}, raw: {body}"));
    assert!(folded["choices"].as_array().is_some_and(|choices| !choices.is_empty()), "expected choices array, got: {folded}");

    // UpstreamErrorHandling
    let upstream = mock(|_, _| Reply::new(400, r#"{"error":{"message":"quota exceeded","code":400}}"#).header("content-type", "application/json")).await;
    let request = exec(
        "opencode",
        "glm-5.3-flash-free",
        &upstream.url,
        ProviderFormat::OpenAi,
        ClientFormat::Chat,
        json!({"model":"glm-5.3-flash-free","messages":[{"role":"user","content":"hi"}]}),
        true,
    );
    match OpenCodeExecutor.execute(request).await {
        Err(Error::Upstream { status, .. }) => assert_eq!(status, 400),
        Ok(response) => assert_eq!(response.status, 400, "expected the upstream 400"),
        Err(other) => panic!("expected an upstream error, got {other}"),
    }
}
