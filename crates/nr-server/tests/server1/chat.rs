use crate::common::*;
use serde_json::json;

// go: internal/integration/chat_test.go::TestChatCompletionForwardsToUpstream
#[tokio::test]
async fn chat_completion_forwards_to_upstream() {
    let (env, up) = Env::provider().await;
    let res = env
        .post(
            "/v1/chat/completions",
            &chat_body("deepseek/deepseek-chat", false),
        )
        .await;
    res.assert_status(200);
    let body = res.json();
    assert_eq!(body["object"], "chat.completion");
    assert_eq!(
        body["choices"].as_array().map(Vec::len),
        Some(1),
        "{}",
        res.trunc()
    );
    assert_eq!(body["choices"][0]["message"]["content"], "upstream reply");
    assert_eq!(body["choices"][0]["finish_reason"], "stop");

    let sent = up.last();
    assert_eq!(sent.method, "POST");
    assert_eq!(sent.path, "/chat/completions");
    assert_eq!(sent.model(), "deepseek-chat");
    assert_eq!(sent.header("authorization"), "Bearer sk-upstream");
    assert_eq!(sent.header("content-type"), "application/json");
    assert!(!sent.header("accept").contains("text/event-stream"));
}

// go: internal/integration/chat_test.go::TestChatCompletionPreservesClientPayload
#[tokio::test]
async fn chat_completion_preserves_client_payload() {
    let (env, up) = Env::provider().await;
    let res = env
        .post(
            "/v1/chat/completions",
            &json!({
                "model": "deepseek/deepseek-chat",
                "stream": false,
                "temperature": 0.25,
                "max_tokens": 256,
                "messages": [
                    {"role": "system", "content": "be terse"},
                    {"role": "user", "content": "Summarize the Go memory model."},
                ],
                "tools": [{"type": "function", "function": {"name": "lookup", "parameters": {"type": "object"}}}],
            }),
        )
        .await;
    res.assert_status(200);
    let forwarded = up.last().json();
    assert_eq!(forwarded["temperature"], 0.25);
    assert_eq!(forwarded["max_tokens"], 256);
    let messages = forwarded["messages"].as_array().expect("messages");
    assert_eq!(messages.len(), 2, "{}", up.last().text());
    assert_eq!(messages[0]["role"], "system");
    assert_eq!(messages[1]["content"], "Summarize the Go memory model.");
    let tools = forwarded["tools"].as_array().expect("tools");
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["function"]["name"], "lookup");
}

// go: internal/integration/chat_test.go::TestUpstreamErrorIsRelayedVerbatim
#[tokio::test]
async fn upstream_error_is_relayed_verbatim() {
    let cases = [
        (
            400,
            r#"{"error":{"message":"context length exceeded","type":"invalid_request_error"}}"#,
            "context length exceeded",
        ),
        (
            404,
            r#"{"error":{"message":"model does not exist","type":"invalid_request_error"}}"#,
            "model does not exist",
        ),
        (
            500,
            r#"{"error":{"message":"upstream exploded","type":"server_error"}}"#,
            "upstream exploded",
        ),
    ];
    for (status, body, message) in cases {
        let env = Env::new();
        let up = env.upstream(move |_| Reply::json(status, body)).await;
        env.add_connection(
            "conn-deepseek",
            "deepseek",
            "DeepSeek Integration",
            &up,
            "sk-upstream",
        )
        .await;
        let res = env
            .post(
                "/v1/chat/completions",
                &chat_body("deepseek/deepseek-chat", false),
            )
            .await;
        assert_eq!(res.status, status, "{}", res.trunc());
        assert_eq!(res.error_message(), message);
        assert_eq!(
            up.count(),
            1,
            "a non-retryable status must not rotate accounts"
        );
    }
}

// go: internal/integration/chat_test.go::TestProviderWithoutConnectionReturnsBadGateway
#[tokio::test]
async fn provider_without_connection_returns_bad_gateway() {
    let env = Env::new();
    let res = env
        .post(
            "/v1/chat/completions",
            &chat_body("deepseek/deepseek-chat", false),
        )
        .await;
    res.assert_status(502);
    assert!(
        res.error_message().contains("connection"),
        "{}",
        res.trunc()
    );
}

// go: internal/integration/chat_test.go::TestMalformedChatRequestsAreRejected
#[tokio::test]
async fn malformed_chat_requests_are_rejected() {
    use axum::http::Method;
    let bodies: [&str; 4] = [
        "this is not json",
        r#"{"model":"#,
        r#"{"messages":[]}"#,
        r#"{"model":"","messages":[]}"#,
    ];
    for body in bodies {
        let (env, up) = Env::provider().await;
        let res = env
            .req(Method::POST, "/v1/chat/completions")
            .raw(body)
            .send()
            .await;
        res.assert_status(400);
        assert_eq!(up.count(), 0, "{body}");
    }
}
