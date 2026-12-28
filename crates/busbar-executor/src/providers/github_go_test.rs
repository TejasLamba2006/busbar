use std::{
    sync::{Arc, Mutex},
    time::Instant,
};

use busbar_core::ClientFormat;
use busbar_providers::registry::{AuthScheme, ProviderFormat};
use serde_json::{Map, Value, json};

use super::*;
use crate::providers::test_support::{MockResp, spawn_mock};

const CLAUDE_MESSAGES_RESPONSE: &str = r#"{"id":"msg_01","type":"message","role":"assistant","model":"claude-3-7-sonnet","content":[{"type":"text","text":"hello"}],"stop_reason":"end_turn","usage":{"input_tokens":5,"output_tokens":3}}"#;
const CHAT_COMPLETION: &str = r#"{"id":"chatcmpl","object":"chat.completion","choices":[{"index":0,"message":{"role":"assistant","content":"hi"},"finish_reason":"stop"}]}"#;
const RESPONSES_SSE: &str = "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_1\",\"model\":\"gpt-6.1-terra\"}}\n\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"Hello world\"}\n\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\",\"model\":\"gpt-6.1-terra\",\"usage\":{\"input_tokens\":1,\"output_tokens\":2,\"total_tokens\":3}}}\n\ndata: [DONE]\n";

fn request(url: String, model: &str, body: Value, stream: bool) -> ExecRequest {
    let mut conn_data = Map::new();
    conn_data.insert("allowPrivateNetworking".into(), Value::Bool(true));
    ExecRequest {
        provider: "github".into(),
        model: model.into(),
        upstream: crate::Upstream {
            url,
            format: ProviderFormat::OpenAi,
            auth_header: Some("Authorization".into()),
            auth_scheme: AuthScheme::Bearer,
            headers: vec![(
                "copilot-integration-id".into(),
                "copilot-developer-cli".into(),
            )],
        },
        credential: "test-key".into(),
        body,
        stream,
        client_format: ClientFormat::Chat,
        stream_recovery_enabled: false,
        stream_length_continuation_enabled: false,
        connection_id: String::new(),
        auth_type: String::new(),
        api_key_id: String::new(),
        session_id: String::new(),
        conn_data,
        proxy_url: None,
        started: Instant::now(),
    }
}

/// `(path, body)` of every request the mock saw.
type Seen = Arc<Mutex<Vec<(String, String)>>>;

async fn serve(status: u16, content_type: &'static str, body: &'static str) -> (String, Seen) {
    let seen: Seen = Arc::default();
    let log = seen.clone();
    let url = spawn_mock(move |request| {
        log.lock().unwrap().push((
            request.path.clone(),
            String::from_utf8_lossy(&request.body).into_owned(),
        ));
        MockResp::bytes(status, content_type, body.as_bytes().to_vec())
    })
    .await;
    (url, seen)
}

async fn drain(response: ExecResponse) -> String {
    match response.body {
        ExecBody::Buffered(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        ExecBody::Stream(mut stream) => {
            let mut out = Vec::new();
            while let Some(chunk) = futures::StreamExt::next(&mut stream).await {
                out.extend_from_slice(&chunk.expect("stream chunk"));
            }
            String::from_utf8_lossy(&out).into_owned()
        }
    }
}

// go: internal/proxy/executor/github_claude_messages_test.go::TestForwardGithubClaudeMessagesNonStream
#[tokio::test]
async fn forward_github_claude_messages_non_stream() {
    let (url, seen) = serve(200, "application/json", CLAUDE_MESSAGES_RESPONSE).await;
    let body = json!({"model":"claude-3-7-sonnet","messages":[{"role":"user","content":"hi"}]});
    let response = GitHubExecutor
        .execute(request(url, "claude-3-7-sonnet", body, false))
        .await
        .expect("ForwardGithub");
    assert_eq!(response.status, 200);
    let (path, wire) = seen.lock().unwrap()[0].clone();
    assert!(path.ends_with("/v1/messages"), "expected /v1/messages path, got {path:?}");
    assert!(wire.contains(r#""model":"claude-3-7-sonnet""#), "expected Claude model in body, got {wire:?}");
    assert!(wire.contains(r#""max_tokens""#), "expected max_tokens injected into Claude body, got {wire:?}");
    let out: Value = serde_json::from_str(&drain(response).await).expect("unmarshal response");
    assert_eq!(out["object"], "chat.completion", "expected OpenAI chat.completion object, got {out}");
}

// go: internal/proxy/executor/github_claude_messages_test.go::TestForwardGithubRoutesNonClaudeToOpenAI
#[tokio::test]
async fn forward_github_routes_non_claude_to_open_ai() {
    let (url, seen) = serve(200, "application/json", CHAT_COMPLETION).await;
    let body = json!({"model":"gpt-4o","messages":[]});
    GitHubExecutor
        .execute(request(format!("{url}/chat/completions"), "gpt-4o", body, false))
        .await
        .expect("ForwardGithub");
    let path = seen.lock().unwrap()[0].0.clone();
    assert!(path.contains("/chat/completions"), "expected /chat/completions path, got {path:?}");
}

// go: internal/proxy/executor/github_claude_messages_test.go::TestIsClaudeModel
#[test]
fn is_claude_model_rows() {
    for (model, want) in [
        ("claude-3-7-sonnet", true),
        ("claude-3-5-sonnet", true),
        ("claude-opus-4-1", true),
        ("claude-haiku-3-5", true),
        ("github/claude-3-7-sonnet", true),
        ("gh/claude-opus-4-1", true),
        ("gpt-4o", false),
        ("claude", false),
        ("", false),
    ] {
        assert_eq!(is_claude_model(model), want, "is_claude_model({model:?})");
    }
}

// go: internal/proxy/executor/github_responses_test.go::TestForwardGithubGPT6ResponsesStream
#[tokio::test]
async fn forward_github_gpt6_responses_stream() {
    let (url, seen) = serve(200, "text/event-stream", RESPONSES_SSE).await;
    let body = json!({"model":"gpt-6.1-terra","messages":[{"role":"user","content":"hi"}],"stream":true});
    let response = GitHubExecutor
        .execute(request(url, "gpt-6.1-terra", body, true))
        .await
        .expect("ForwardGithub");
    let (path, wire) = seen.lock().unwrap()[0].clone();
    assert!(path.contains("/responses"), "expected /responses path, got {path:?}");
    assert!(!wire.contains("temperature"), "expected temperature stripped from wire body, got {wire:?}");
    let out = drain(response).await;
    assert!(out.contains("chat.completion.chunk"), "expected chat.completion.chunk, got {out:?}");
    assert!(out.contains("Hello world"), "expected Hello world, got {out:?}");
    assert!(out.contains("data: [DONE]"), "expected [DONE], got {out:?}");
}

// go: internal/proxy/executor/github_responses_test.go::TestForwardGithubGPT6ResponsesNonStream
#[tokio::test]
async fn forward_github_gpt6_responses_non_stream() {
    let (url, _) = serve(200, "text/event-stream", RESPONSES_SSE).await;
    let body = json!({"model":"gpt-6.1-terra","messages":[{"role":"user","content":"hi"}],"stream":false});
    let response = GitHubExecutor
        .execute(request(url, "gpt-6.1-terra", body, false))
        .await
        .expect("ForwardGithub");
    assert_eq!(response.status, 200);
    assert!(matches!(response.body, ExecBody::Buffered(_)), "the folded answer is one document");
    let out = drain(response).await;
    assert!(out.contains("chat.completion"), "expected chat.completion, got {out:?}");
    assert!(out.contains("Hello world"), "expected Hello world, got {out:?}");
    assert!(!out.contains("data:"), "expected folded JSON, not raw SSE, got {out:?}");
}

// go: internal/proxy/executor/github_responses_test.go::TestForwardGithubClaudeAndGPT4oStillRoute
#[tokio::test]
async fn forward_github_claude_and_gpt4o_still_route() {
    let (url, seen) = serve(200, "application/json", CLAUDE_MESSAGES_RESPONSE).await;
    let body = json!({"model":"claude-sonnet-4-5","messages":[{"role":"user","content":"hi"}]});
    GitHubExecutor
        .execute(request(url, "claude-sonnet-4-5", body, false))
        .await
        .expect("ForwardGithub");
    let path = seen.lock().unwrap()[0].0.clone();
    assert!(path.ends_with("/v1/messages"), "expected /v1/messages path for claude, got {path:?}");

    let (url, seen) = serve(200, "application/json", CHAT_COMPLETION).await;
    let body = json!({"model":"gpt-4o","messages":[{"role":"user","content":"hi"}]});
    GitHubExecutor
        .execute(request(format!("{url}/chat/completions"), "gpt-4o", body, false))
        .await
        .expect("ForwardGithub");
    let path = seen.lock().unwrap()[0].0.clone();
    assert!(path.contains("/chat/completions"), "expected /chat/completions path for gpt-4o, got {path:?}");
}

// go: internal/proxy/executor/github_responses_test.go::TestForwardGithubGPT6ResponsesContextOverflow
#[tokio::test]
async fn forward_github_gpt6_responses_context_overflow() {
    let (url, _) = serve(
        400,
        "application/json",
        r#"{"error":{"code":"invalid_request_body","message":"Your input exceeds the context window of this model.","type":"invalid_request_error"}}"#,
    )
    .await;
    let body = json!({"model":"gpt-6.1-terra","messages":[{"role":"user","content":"hi"}],"stream":true});
    let response = GitHubExecutor
        .execute(request(url, "gpt-6.1-terra", body, true))
        .await
        .expect("the 400 reaches the chat layer as a response");
    assert_eq!(response.status, 400);
    let out = drain(response).await;
    assert!(out.contains("context_length_exceeded"), "expected context_length_exceeded, got {out:?}");
}

// go: internal/proxy/executor/github_test.go::TestForwardGithubContextOverflowNormalization
#[tokio::test]
async fn forward_github_context_overflow_normalization() {
    // (name, status, body, wanted error.code)
    for (name, status, body, want_code) in [
        (
            "copilot context window overflow normalized",
            400,
            r#"{"error":{"code":"invalid_request_body","message":"Your input exceeds the context window of this model. Please adjust your input and try again.","type":"invalid_request_error"}}"#,
            "context_length_exceeded",
        ),
        (
            "other invalid_request_body untouched",
            400,
            r#"{"error":{"code":"invalid_request_body","message":"Unknown parameter 'foo'.","type":"invalid_request_error"}}"#,
            "invalid_request_body",
        ),
        (
            "500 internal error untouched",
            500,
            r#"{"error":{"code":"server_error","message":"Internal error"}}"#,
            "server_error",
        ),
    ] {
        let (url, _) = serve(status, "application/json", body).await;
        let request = request(url, "gpt-4o", json!({"model":"gpt-4o","messages":[]}), false);
        let response = GitHubExecutor.execute(request).await.expect(name);
        assert_eq!(response.status, status, "{name}");
        let parsed: Value = serde_json::from_str(&drain(response).await).expect(name);
        assert_eq!(parsed["error"]["code"], want_code, "{name}");
    }
}
