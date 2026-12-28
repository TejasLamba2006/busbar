#[path = "it/common.rs"]
mod common;

use common::{Env, Reply, Upstream, claude_messages_body};
use serde_json::json;

const CLAUDE_REPLY: &str = r#"{"id":"msg_integration","type":"message","role":"assistant","model":"MiniMax-M3","content":[{"type":"text","text":"upstream reply"}],"stop_reason":"end_turn","usage":{"input_tokens":11,"output_tokens":7}}"#;

async fn add_mcode_connection(
    env: &Env,
    id: &str,
    provider: &str,
    up: &Upstream,
    credential: &str,
) {
    let raw = serde_json::to_string(&json!({
        "apiKey": credential,
        "baseUrl": format!("{}/mavis/api/v1/llm/v1/messages", up.url),
    }))
    .expect("encode MiniMax Code connection");
    let db = env.db.clone();
    db.with(move |connection| {
        connection
            .execute(
                "INSERT INTO providerConnections (id, provider, authType, name, priority, isActive, data, createdAt, updatedAt) VALUES (?1, ?2, 'oauth', 'MiniMax Code', 1, 1, ?3, datetime('now'), datetime('now'))",
                rusqlite::params![id, provider, raw],
            )
            .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
        Ok(())
    })
    .expect("create OAuth provider connection");
}

// go: internal/integration/minimax_code_test.go::TestMiniMaxCodeClaudeWire
#[tokio::test]
async fn minimax_code_claude_wire() {
    let env = Env::new();
    let upstream = env.upstream(|_| Reply::json(200, CLAUDE_REPLY)).await;
    add_mcode_connection(
        &env,
        "conn-mcode",
        "minimax-code",
        &upstream,
        "mcode-access",
    )
    .await;
    let response = env
        .post(
            "/v1/messages",
            &claude_messages_body("minimax-code/MiniMax-M3", false),
        )
        .await;
    response.assert_status(200);
    let body = response.json();
    assert_eq!(body["type"], "message");
    assert_eq!(body["content"][0]["text"], "upstream reply");

    let sent = upstream.last();
    assert_eq!(sent.model(), "MiniMax-M3");
    assert_eq!(sent.json()["messages"][0]["role"], "user");
    assert_eq!(sent.header("authorization"), "Bearer mcode-access");
    assert!(!sent.header("x-api-key").is_empty());
    assert_eq!(sent.header("user-agent"), "MiniMaxAgent");
    assert_eq!(sent.header("x-mavis-agent-id"), "main");
    assert!(!sent.header("x-mavis-session-id").is_empty());
}

// go: internal/integration/minimax_code_test.go::TestMiniMaxCodeCreditsRefusalFailsOver
#[tokio::test]
async fn minimax_code_credits_refusal_fails_over() {
    let cases = [
        (
            402,
            r#"{"base_resp":{"status_code":1004,"status_msg":"积分不足，请充值"}}"#,
        ),
        (403, r#"{"error":{"message":"insufficient balance"}}"#),
    ];
    for (status, body) in cases {
        let env = Env::new();
        let upstream = env.upstream(move |_| Reply::json(status, body)).await;
        add_mcode_connection(
            &env,
            "conn-mcode",
            "minimax-code",
            &upstream,
            "mcode-access",
        )
        .await;
        let response = env
            .post(
                "/v1/messages",
                &claude_messages_body("minimax-code/MiniMax-M3", false),
            )
            .await;
        assert_eq!(response.status, 429, "{}", response.trunc());
        let error = response.json()["error"].clone();
        assert_eq!(error["type"], "rate_limit_error");
        assert!(
            error["message"]
                .as_str()
                .unwrap_or_default()
                .contains("usage limit reached")
        );
        assert_eq!(upstream.count(), 1);
    }
}

// go: internal/integration/minimax_code_test.go::TestMiniMaxCodeAuthRefusalKeepsItsStatus
#[tokio::test]
async fn minimax_code_auth_refusal_keeps_its_status() {
    let env = Env::new();
    let upstream = env
        .upstream(|_| Reply::json(403, r#"{"error":{"message":"invalid token"}}"#))
        .await;
    add_mcode_connection(
        &env,
        "conn-mcode",
        "minimax-code",
        &upstream,
        "mcode-access",
    )
    .await;
    let response = env
        .post(
            "/v1/messages",
            &claude_messages_body("minimax-code/MiniMax-M3", false),
        )
        .await;
    assert_eq!(response.status, 403, "{}", response.trunc());
}

// go: internal/integration/minimax_code_test.go::TestMiniMaxCodeGlobalSiteIsRoutable
#[tokio::test]
async fn minimax_code_global_site_is_routable() {
    let env = Env::new();
    let upstream = env.upstream(|_| Reply::json(200, CLAUDE_REPLY)).await;
    add_mcode_connection(
        &env,
        "conn-mcode-global",
        "minimax-code-global",
        &upstream,
        "mcode-access",
    )
    .await;
    let response = env
        .post(
            "/v1/messages",
            &claude_messages_body("minimax-code-global/MiniMax-M3.1-Flash-Preview", false),
        )
        .await;
    response.assert_status(200);
    assert_eq!(upstream.last().model(), "MiniMax-M3.1-Flash-Preview");
}
