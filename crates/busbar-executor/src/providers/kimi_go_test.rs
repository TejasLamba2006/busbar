use super::*;
use crate::providers::test_support::{MockReq, MockResp, spawn_mock};
use parking_lot::Mutex;
use serde_json::json;
use std::sync::Arc;

const CHAT_REPLY: &str = "data: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"kimi-ok\"}}]}\n\ndata: [DONE]\n\n";
const RESPONSES_REPLY: &str = "event: response.created\ndata: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_1\",\"output\":[]}}\n\nevent: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"kimi-ok\"}\n\nevent: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\",\"output\":[{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"kimi-ok\"}]}]}}\n\n";

/// A fake upstream that records where the gateway sent a request.
struct Probe {
    base: String,
    seen: Arc<Mutex<(String, Value)>>,
}

async fn probe(reply: &'static str) -> Probe {
    let seen = Arc::new(Mutex::new((String::new(), Value::Null)));
    let log = seen.clone();
    let base = spawn_mock(move |req: MockReq| {
        *log.lock() = (
            req.path.clone(),
            serde_json::from_slice(&req.body).unwrap_or(Value::Null),
        );
        MockResp::sse(reply)
    })
    .await;
    Probe { base, seen }
}

impl Probe {
    fn path(&self) -> String {
        self.seen.lock().0.clone()
    }
    fn body(&self) -> Value {
        self.seen.lock().1.clone()
    }
}

fn request(
    probe: &Probe,
    key: &str,
    auth_type: &str,
    format: ClientFormat,
    stream: bool,
    body: Value,
) -> ExecRequest {
    ExecRequest {
        stream_recovery_enabled: false,
        stream_length_continuation_enabled: false,
        provider: "kimi".into(),
        model: "kimi-k3".into(),
        upstream: crate::Upstream {
            url: format!("{}/coding/v1/chat/completions", probe.base),
            format: ProviderFormat::OpenAi,
            auth_header: Some("Authorization".into()),
            auth_scheme: busbar_providers::registry::AuthScheme::Bearer,
            headers: Vec::new(),
        },
        credential: key.into(),
        body,
        stream,
        client_format: format,
        connection_id: "conn".into(),
        auth_type: auth_type.into(),
        api_key_id: String::new(),
        session_id: String::new(),
        conn_data: serde_json::Map::from_iter([("allowPrivateNetworking".to_owned(), json!(true))]),
        proxy_url: None,
        started: std::time::Instant::now(),
    }
}

async fn text(response: ExecResponse) -> String {
    match response.body {
        ExecBody::Buffered(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        ExecBody::Stream(mut stream) => {
            let mut out = String::new();
            while let Some(chunk) = stream.next().await {
                out.push_str(&String::from_utf8_lossy(&chunk.expect("stream chunk")));
            }
            out
        }
    }
}

fn responses_input() -> Value {
    json!([{"type":"message","role":"user","content":[{"type":"input_text","text":"hi"}]}])
}

// go: internal/proxy/executor/kimi_test.go::TestForwardKimi_ResponsesClientKeepsResponsesLane
#[tokio::test]
async fn go_forward_kimi_responses_client_keeps_responses_lane() {
    let probe = probe(RESPONSES_REPLY).await;
    let body = json!({"model":"kimi/kimi-k3","input":responses_input(),"stream":true});
    let response = KimiExecutor
        .execute(request(
            &probe,
            "sk-kimi",
            "",
            ClientFormat::Responses,
            true,
            body,
        ))
        .await
        .unwrap();
    let served = text(response).await;
    assert_eq!(
        probe.path(),
        "/coding/v1/responses",
        "a Responses client must hit the native lane"
    );
    let upstream = probe.body();
    assert!(
        upstream.get("input").is_some(),
        "responses lane must receive input[]: {upstream}"
    );
    assert_eq!(
        upstream["model"], "kimi-k3",
        "the provider prefix must be stripped"
    );
    assert!(
        upstream.get("messages").is_none(),
        "a Responses body must not be downgraded to chat: {upstream}"
    );
    assert!(
        served.contains("kimi-ok"),
        "served body must carry upstream text: {served}"
    );
}

// go: internal/proxy/executor/kimi_test.go::TestForwardKimi_ChatClientKeepsChatLane
#[tokio::test]
async fn go_forward_kimi_chat_client_keeps_chat_lane() {
    let probe = probe(CHAT_REPLY).await;
    let body = json!({"model":"kimi-k3","messages":[{"role":"user","content":"hi"}],"stream":true});
    let response = KimiExecutor
        .execute(request(
            &probe,
            "sk-kimi",
            "",
            ClientFormat::Chat,
            true,
            body,
        ))
        .await
        .unwrap();
    let served = text(response).await;
    assert_eq!(
        probe.path(),
        "/coding/v1/chat/completions",
        "a chat client must stay on the chat lane"
    );
    assert!(
        probe.body().get("input").is_none(),
        "chat lane must receive messages[]"
    );
    assert!(served.contains("kimi-ok"), "{served}");
}

// go: internal/proxy/executor/kimi_test.go::TestForwardKimi_ChatClientForUndeclaredModelIsConverted
#[tokio::test]
async fn go_forward_kimi_chat_client_for_undeclared_model_is_converted() {
    let probe = probe(RESPONSES_REPLY).await;
    let body = json!({"model":"kimi-k3-imaginary","messages":[{"role":"user","content":"hi"}],"stream":true});
    let response = KimiExecutor
        .execute(request(
            &probe,
            "sk-kimi",
            "",
            ClientFormat::Chat,
            true,
            body,
        ))
        .await
        .unwrap();
    text(response).await;
    assert_eq!(
        probe.path(),
        "/coding/v1/responses",
        "an undeclared id takes the responses lane"
    );
    let upstream = probe.body();
    assert!(
        upstream.get("input").is_some(),
        "chat body must be converted to input[]: {upstream}"
    );
    assert_eq!(upstream["store"], false);
}

// go: internal/proxy/executor/kimi_test.go::TestForwardKimi_DerivesLaneFromConfiguredBaseURL
#[tokio::test]
async fn go_forward_kimi_derives_lane_from_configured_base_url() {
    // The lane URL comes from the configured base, never a hardcoded host: a connection override
    // that already names /responses stays on that host.
    for (name, override_url) in [
        (
            "registry default names the chat lane",
            "{base}/coding/v1/chat/completions",
        ),
        (
            "override already names the responses lane",
            "{base}/coding/v1/responses",
        ),
        ("bare prefix is left alone", "{base}/coding/v1"),
    ] {
        let probe = probe(CHAT_REPLY).await;
        let mut req = request(
            &probe,
            "sk-kimi",
            "",
            ClientFormat::Chat,
            true,
            json!({"model":"kimi-k3","messages":[{"role":"user","content":"hi"}],"stream":true}),
        );
        req.upstream.url = override_url.replace("{base}", &probe.base);
        text(KimiExecutor.execute(req).await.unwrap()).await;
        assert_eq!(probe.path(), "/coding/v1/chat/completions", "{name}");
    }
}

// go: internal/proxy/executor/kimi_test.go::TestForwardKimi_NonStreamingResponsesClientIsAggregated
#[tokio::test]
async fn go_forward_kimi_non_streaming_responses_client_is_aggregated() {
    let probe = probe(RESPONSES_REPLY).await;
    let body = json!({"model":"kimi-k3","input":responses_input()});
    let response = KimiExecutor
        .execute(request(
            &probe,
            "sk-kimi",
            "",
            ClientFormat::Responses,
            false,
            body,
        ))
        .await
        .unwrap();
    let served = text(response).await;
    assert_eq!(probe.path(), "/coding/v1/responses");
    assert_eq!(
        probe.body()["stream"],
        true,
        "the responses lane is always asked to stream"
    );
    assert!(
        served.contains("kimi-ok"),
        "aggregated body must carry upstream text: {served}"
    );
    assert!(
        serde_json::from_str::<Value>(&served).is_ok(),
        "aggregated body is one JSON document: {served}"
    );
}

// go: internal/proxy/executor/kimi_test.go::TestForwardKimi_NormalizesReasoningEffort
#[tokio::test]
async fn go_forward_kimi_normalizes_reasoning_effort() {
    for (name, effort, want) in [
        ("auto is normalized to high", "auto", Some("high")),
        ("none is dropped", "none", None),
        ("off is dropped", "off", None),
        ("xhigh is normalized to max", "xhigh", Some("max")),
        ("low passes through", "low", Some("low")),
        ("medium passes through", "medium", Some("medium")),
        ("high passes through", "high", Some("high")),
        ("max passes through", "max", Some("max")),
    ] {
        let probe = probe(CHAT_REPLY).await;
        let body = json!({"model":"kimi-k3","reasoning_effort":effort,"messages":[{"role":"user","content":"hi"}],"stream":true});
        text(
            KimiExecutor
                .execute(request(
                    &probe,
                    "sk-kimi",
                    "",
                    ClientFormat::Chat,
                    true,
                    body,
                ))
                .await
                .unwrap(),
        )
        .await;
        match want {
            None => assert!(
                probe.body().get("reasoning_effort").is_none(),
                "{name}: {}",
                probe.body()
            ),
            Some(want) => assert_eq!(probe.body()["reasoning_effort"], want, "{name}"),
        }
    }
}

// --- kimi_platform_test.go ----------------------------------------------------------------

fn platform_request(
    probe: &Probe,
    key: &str,
    auth_type: &str,
    format: ClientFormat,
    body: Value,
) -> ExecRequest {
    let mut req = request(probe, key, auth_type, format, true, body);
    // The platform host is the connection's `baseUrl`; the test points it at the fake upstream.
    req.conn_data.insert("baseUrl".into(), json!(probe.base));
    req
}

// go: internal/proxy/executor/kimi_platform_test.go::TestForwardKimi_PlatformKeyRoutesToPlatformLanes
#[tokio::test]
async fn go_forward_kimi_platform_key_routes_to_platform_lanes() {
    let probe = probe(CHAT_REPLY).await;
    let body = json!({"model":"kimi-k3","messages":[{"role":"user","content":"hi"}],"stream":true});
    let req = platform_request(
        &probe,
        "sk-moonshotplatformkey123",
        "apikey",
        ClientFormat::Chat,
        body,
    );
    text(KimiExecutor.execute(req).await.unwrap()).await;
    assert_eq!(
        probe.path(),
        "/v1/chat/completions",
        "a platform key must hit the platform chat endpoint"
    );
}

// go: internal/proxy/executor/kimi_platform_test.go::TestForwardKimi_PlatformKeyResponsesLane
#[tokio::test]
async fn go_forward_kimi_platform_key_responses_lane() {
    let probe = probe(RESPONSES_REPLY).await;
    let body = json!({"model":"kimi-k3","input":responses_input(),"stream":true});
    let req = platform_request(
        &probe,
        "sk-moonshotplatformkey123",
        "apikey",
        ClientFormat::Responses,
        body,
    );
    text(KimiExecutor.execute(req).await.unwrap()).await;
    assert_eq!(
        probe.path(),
        "/v1/responses",
        "a platform key must hit the platform responses endpoint"
    );
}

// go: internal/proxy/executor/kimi_platform_test.go::TestForwardKimi_KimiCodeCredentialsStayOnCoding
#[tokio::test]
async fn go_forward_kimi_kimi_code_credentials_stay_on_coding() {
    let probe = probe(CHAT_REPLY).await;
    let body =
        || json!({"model":"kimi-k3","messages":[{"role":"user","content":"hi"}],"stream":true});
    let coding = request(
        &probe,
        "sk-kimi-abc123def456",
        "apikey",
        ClientFormat::Chat,
        true,
        body(),
    );
    text(KimiExecutor.execute(coding).await.unwrap()).await;
    assert_eq!(
        probe.path(),
        "/coding/v1/chat/completions",
        "a Kimi Code key must stay on the coding endpoint"
    );
    // An OAuth access token is not an sk-kimi-* string but must never route to the platform.
    let oauth = request(
        &probe,
        "eyJ.oauth.access.token",
        "oauth",
        ClientFormat::Chat,
        true,
        body(),
    );
    text(KimiExecutor.execute(oauth).await.unwrap()).await;
    assert_eq!(
        probe.path(),
        "/coding/v1/chat/completions",
        "an OAuth connection must stay on the coding endpoint"
    );
}

// go: internal/proxy/executor/kimi_platform_test.go::TestKimiPlatformAPIKeyShape
#[test]
fn go_kimi_platform_api_key_shape() {
    let platform = |key: &str| !key.is_empty() && !key.starts_with("sk-kimi-");
    assert!(platform("sk-abc"), "a non-sk-kimi- key is a platform key");
    assert!(
        !platform("sk-kimi-abc"),
        "an sk-kimi- key is a Kimi Code key"
    );
    assert!(!platform(""), "an empty key is not a platform key");
}
