#[path = "it/common.rs"]
mod common;

use axum::http::Method;
use common::{Env, Reply, claude_messages_body, stream_reply};
use serde_json::json;

// go: internal/integration/messages_test.go::TestMessagesTranslatesToAnOpenAIUpstream
#[tokio::test]
async fn messages_translates_to_an_openai_upstream() {
    let (env, upstream) = Env::provider().await;
    let response = env
        .post(
            "/v1/messages",
            &claude_messages_body("deepseek/deepseek-chat", false),
        )
        .await;
    response.assert_status(200);
    let message = response.json();
    assert_eq!(message["type"], "message");
    assert_eq!(message["role"], "assistant");
    assert_eq!(message["content"][0]["type"], "text");
    assert_eq!(message["content"][0]["text"], "upstream reply");
    assert_eq!(message["stop_reason"], "end_turn");

    let sent = upstream.last();
    assert_eq!(sent.model(), "deepseek-chat");
    let forwarded = sent.json();
    assert_eq!(forwarded["messages"].as_array().map(Vec::len), Some(2));
    assert_eq!(forwarded["messages"][0]["role"], "system");
    assert_eq!(forwarded["messages"][0]["content"], "be terse");
    assert_eq!(forwarded["messages"][1]["role"], "user");
    assert_eq!(
        forwarded["messages"][1]["content"],
        "Summarize the Go memory model."
    );
    assert!(forwarded.get("system").is_none());
    assert_eq!(forwarded["max_tokens"], 512);
}

// go: internal/integration/messages_test.go::TestMessagesRejectsAnInvalidBody
#[tokio::test]
async fn messages_rejects_an_invalid_body() {
    let bodies = [
        ("not json", "{oops".to_owned()),
        (
            "missing model",
            json!({"max_tokens":64,"messages":[]} ).to_string(),
        ),
        (
            "empty model",
            json!({"model":"","max_tokens":64,"messages":[]} ).to_string(),
        ),
    ];
    for (name, body) in bodies {
        let (env, upstream) = Env::provider().await;
        let response = env.req(Method::POST, "/v1/messages").raw(body).send().await;
        assert_eq!(response.status, 400, "{name}: {}", response.trunc());
        assert_eq!(upstream.count(), 0, "{name} reached upstream");
    }
}

// go: internal/integration/messages_test.go::TestMessagesSurfacesTheUpstreamError
#[tokio::test]
async fn messages_surfaces_the_upstream_error() {
    let env = Env::new();
    let upstream = env
        .upstream(|_| {
            Reply::json(
                429,
                r#"{"error":{"message":"account quota exhausted","type":"rate_limit_error"}}"#,
            )
        })
        .await;
    env.add_connection(
        "conn-deepseek",
        "deepseek",
        "DeepSeek Account",
        &upstream,
        "sk-deepseek",
    )
    .await;
    let response = env
        .post(
            "/v1/messages",
            &claude_messages_body("deepseek/deepseek-chat", false),
        )
        .await;
    assert_eq!(response.status, 429, "{}", response.trunc());
    assert!(response.error_message().contains("quota"));
}

// go: internal/integration/middleware_stream_test.go::TestChiMiddlewareStackDoesNotCompressStream
#[tokio::test]
async fn middleware_stack_does_not_compress_stream() {
    use axum::http::Method;

    let env = Env::new();
    let upstream = env.upstream(|_| stream_reply()).await;
    env.add_connection(
        "conn-mw-gzip",
        "deepseek",
        "DeepSeek",
        &upstream,
        "sk-upstream",
    )
    .await;
    let response = env
        .req(Method::POST, "/v1/chat/completions")
        .json(&json!({"model":"deepseek/deepseek-chat","stream":true,"messages":[{"role":"user","content":"hi"}]}))
        .header("accept", "text/event-stream")
        .header("accept-encoding", "gzip, deflate, br")
        .send()
        .await;
    response.assert_status(200);
    assert!(response.header("content-encoding").is_empty());
    assert!(
        response
            .text()
            .lines()
            .any(|line| line.starts_with("data: "))
    );
}
