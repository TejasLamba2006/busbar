use crate::common::*;
use serde_json::json;

// go: internal/integration/opencode_zen_test.go::TestOpenCodeZenRoutesChatLane
#[tokio::test]
async fn open_code_zen_routes_chat_lane() {
    let env = Env::new();
    let up = env.upstream(|_| chat_completion()).await;
    env.add_zen_connection(&up);
    env.post(
        "/v1/chat/completions",
        &chat_body("ocz/deepseek-v4-pro", false),
    )
    .await
    .assert_status(200);
    assert_eq!(up.last().path, "/zen/v1/chat/completions");
}

const MESSAGES_REPLY: &str = r#"{"id":"msg_1","type":"message","role":"assistant","content":[{"type":"text","text":"zen-messages-ok"}],"usage":{"input_tokens":5,"output_tokens":3}}"#;

// go: internal/integration/opencode_zen_test.go::TestOpenCodeZenRoutesMessagesLane
#[tokio::test]
async fn open_code_zen_routes_messages_lane() {
    let env = Env::new();
    let up = env.upstream(|_| Reply::json(200, MESSAGES_REPLY)).await;
    env.add_zen_connection(&up);
    let res = env
        .post(
            "/v1/chat/completions",
            &chat_body("ocz/claude-sonnet-4-6", false),
        )
        .await;
    res.assert_status(200);
    assert_eq!(up.last().path, "/zen/v1/messages");
    assert!(
        res.text().contains("zen-messages-ok"),
        "client must see the upstream text, got {}",
        res.trunc()
    );
}

// go: internal/integration/opencode_zen_test.go::TestOpenCodeZenClaudeClientKeepsMessagesFormat
#[tokio::test]
async fn open_code_zen_claude_client_keeps_messages_format() {
    let env = Env::new();
    let up = env
        .upstream(|_| {
            Reply::json(
                200,
                &MESSAGES_REPLY.replace("zen-messages-ok", "native-messages-ok"),
            )
        })
        .await;
    env.add_zen_connection(&up);
    let res = env
        .post(
            "/v1/messages",
            &claude_messages_body("ocz/claude-sonnet-4-6", false),
        )
        .await;
    res.assert_status(200);
    let sent = up.last();
    assert_eq!(sent.path, "/zen/v1/messages");
    assert!(
        sent.text().contains("be terse"),
        "a Claude client body must reach Messages untouched: {}",
        sent.text()
    );
    assert_eq!(
        sent.header("x-api-key"),
        "sk-zen",
        "Messages lane must use the raw x-api-key auth"
    );
    assert!(res.text().contains("native-messages-ok"), "{}", res.trunc());
}

fn responses_ping(model: &str) -> serde_json::Value {
    json!({
        "model": model,
        "stream": true,
        "input": [{"type": "message", "role": "user", "content": [{"type": "input_text", "text": "ping"}]}],
    })
}

// go: internal/integration/opencode_zen_test.go::TestOpenCodeZenRoutesResponsesLane
#[tokio::test]
async fn open_code_zen_routes_responses_lane() {
    let env = Env::new();
    let up = env
        .upstream(|_| {
            Reply::new(200, "text/event-stream", "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_zen\",\"output\":[{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"zen-responses-ok\"}]}]}}\n\n")
        })
        .await;
    env.add_zen_connection(&up);
    let res = env
        .post("/v1/responses", &responses_ping("ocz/muse-spark-1.3"))
        .await;
    res.assert_status(200);
    assert_eq!(up.last().path, "/zen/v1/responses");
    assert!(
        res.text().contains("response.completed"),
        "a native Responses relay must reach the client unchanged: {}",
        res.trunc()
    );
}

// go: internal/integration/opencode_zen_test.go::TestOpenCodeZenResponsesClientOnChatLaneIsTranslated
#[tokio::test]
async fn open_code_zen_responses_client_on_chat_lane_is_translated() {
    let env = Env::new();
    let up = env.upstream(|_| chat_completion()).await;
    env.add_zen_connection(&up);
    let res = env
        .post("/v1/responses", &responses_ping("ocz/deepseek-v4-pro"))
        .await;
    res.assert_status(200);
    let sent = up.last();
    assert_eq!(sent.path, "/zen/v1/chat/completions");
    assert!(
        !sent.text().contains(r#""input""#),
        "the chat lane must receive messages[], not input[]: {}",
        sent.text()
    );
    assert!(
        res.text().contains("response.completed"),
        "the answer must still be replayed as Responses events: {}",
        res.trunc()
    );
}

// go: internal/integration/opencode_zen_usage_test.go::TestOpenCodeZenIsListedForQuotaTracking
#[tokio::test]
async fn open_code_zen_is_listed_for_quota_tracking() {
    let env = Env::new();
    let up = env.upstream(|_| chat_completion()).await;
    env.add_zen_connection(&up);
    let res = env.get("/api/providers/client").await;
    res.assert_status(200);
    let page = res.json();
    let connections = page["connections"].as_array().cloned().unwrap_or_default();
    assert_eq!(
        connections.len(),
        1,
        "want exactly the zen connection, got {page}"
    );
    assert_eq!(connections[0]["provider"], "opencode-zen");
    assert_eq!(page["providerOptions"], json!(["opencode-zen"]));
}

// go: internal/integration/opencode_zen_usage_test.go::TestOpenCodeZenQuotaParsesProviderShape
#[tokio::test]
async fn open_code_zen_quota_parses_provider_shape() {
    let env = Env::new();
    let usage = env
        .upstream(|req| {
            assert_eq!(req.path, "/zen/v1/usage");
            assert_eq!(req.header("authorization"), "Bearer sk-zen");
            Reply::json(200, r#"{"usage":{"rolling":{"percent":18.25,"resetsAt":"2026-10-05T00:00:00Z"},"weekly":{"percent":41}}}"#)
        })
        .await;
    env.add_zen_connection_at(&format!("{}/zen/v1/chat/completions", usage.url));
    let res = env.get("/api/usage/conn-ocz").await;
    res.assert_status(200);
    let body = res.text();
    for want in [
        r#""plan":"OpenCode Zen""#,
        r#""used":18.25"#,
        r#""remaining":81.75"#,
        r#""used":41"#,
        r#""resetAt":"2026-10-05T00:00:00Z""#,
    ] {
        assert!(
            body.contains(want),
            "quota payload missing {want}: {}",
            res.trunc()
        );
    }
}
