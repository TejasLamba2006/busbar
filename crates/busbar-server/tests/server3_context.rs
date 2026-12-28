#[path = "it/common.rs"]
mod common;

use common::Env;
use serde_json::{Value, json};

fn large_chat() -> Value {
    let messages: Vec<Value> = (0..30).map(|i| json!({"role":if i % 2 == 1 {"assistant"} else {"user"},"content":"x".repeat(8000)})).collect();
    json!({"model":"deepseek/deepseek-chat","messages":messages})
}

// go: internal/integration/keys_context_ceiling_test.go::TestKeyContextCeilingHoldsTheRequest
#[tokio::test]
async fn key_context_ceiling_holds_chat_request() {
    let (env, upstream) = Env::provider().await;
    let (id, key) = env.limit_key("context-ceiling").await;
    env.put(&format!("/api/keys/{id}"), &json!({"contextLimit":20_000}))
        .await
        .assert_status(200);
    let response = env
        .req(axum::http::Method::POST, "/v1/chat/completions")
        .api_key(&key)
        .json(&large_chat())
        .send()
        .await;
    response.assert_status(200);
    assert!(
        upstream.last().body.len() <= 20_000 * 4,
        "request bypassed context ceiling: {} bytes",
        upstream.last().body.len()
    );
}

// go: internal/integration/keys_context_ceiling_test.go::TestKeyContextCeilingClampsTheOutputBudget
#[tokio::test]
async fn key_context_ceiling_clamps_output_budget() {
    let (env, upstream) = Env::provider().await;
    let (id, key) = env.limit_key("context-output").await;
    env.put(&format!("/api/keys/{id}"), &json!({"contextLimit":20_000}))
        .await
        .assert_status(200);
    let mut body = large_chat();
    body["max_tokens"] = json!(100_000);
    let response = env
        .req(axum::http::Method::POST, "/v1/chat/completions")
        .api_key(&key)
        .json(&body)
        .send()
        .await;
    response.assert_status(200);
    let sent = upstream.last().json();
    assert!(
        sent["max_tokens"]
            .as_i64()
            .is_some_and(|value| value > 0 && value <= 20_000),
        "max_tokens not clamped: {}",
        sent["max_tokens"]
    );
}

// go: internal/integration/keys_context_ceiling_test.go::TestKeyContextCeilingRefusesAnUntrimmableRequest
#[tokio::test]
async fn key_context_ceiling_refuses_untrimmable_request() {
    let (env, upstream) = Env::provider().await;
    let (id, key) = env.limit_key("context-refuse").await;
    env.put(&format!("/api/keys/{id}"), &json!({"contextLimit":20_000}))
        .await
        .assert_status(200);
    let body = json!({"model":"deepseek/deepseek-chat","messages":[{"role":"user","content":"x".repeat(400_000)}]});
    let response = env
        .req(axum::http::Method::POST, "/v1/chat/completions")
        .api_key(&key)
        .json(&body)
        .send()
        .await;
    response.assert_status(400);
    assert_eq!(upstream.count(), 0);
}

// go: internal/integration/keys_context_ceiling_test.go::TestKeyContextCeilingHoldsOnTheResponsesLane
#[tokio::test]
async fn key_context_ceiling_holds_responses_request() {
    let (env, upstream) = Env::provider().await;
    let (id, key) = env.limit_key("context-responses").await;
    env.put(&format!("/api/keys/{id}"), &json!({"contextLimit":20_000}))
        .await
        .assert_status(200);
    let input: Vec<Value> = (0..30).map(|i| json!({"role":if i % 2 == 1 {"assistant"} else {"user"},"content":"x".repeat(8000)})).collect();
    let response = env
        .req(axum::http::Method::POST, "/v1/responses")
        .api_key(&key)
        .json(&json!({"model":"deepseek/deepseek-chat","input":input}))
        .send()
        .await;
    response.assert_status(200);
    assert!(
        upstream.last().body.len() <= 20_000 * 4,
        "responses body exceeds key context ceiling"
    );
}
