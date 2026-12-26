#[path = "it/common.rs"]
mod common;

use common::{Env, chat_body, chat_completion};
use serde_json::json;

// go: internal/integration/auth_test.go::TestQueryParamKeyIsRejectedOnNonStream
#[tokio::test]
async fn query_key_does_not_authenticate_models_request() {
    let env = Env::new();
    let response = env
        .req(
            axum::http::Method::GET,
            &format!("/v1/models?key={}", env.api_key),
        )
        .no_auth()
        .send()
        .await;
    response.assert_status(401);
}

// go: internal/integration/auth_test.go::TestAPIKeyIsAcceptedFromBearerAndHeader
#[tokio::test]
async fn api_key_header_authenticates_engine_request() {
    let env = Env::new();
    let upstream = env.upstream(|_| chat_completion()).await;
    env.add_connection(
        "conn-auth-extra",
        "deepseek",
        "DeepSeek",
        &upstream,
        "sk-upstream",
    )
    .await;
    let response = env
        .req(axum::http::Method::POST, "/v1/chat/completions")
        .no_auth()
        .header("x-api-key", &env.api_key)
        .json(&chat_body("deepseek/deepseek-chat", false))
        .send()
        .await;
    response.assert_status(200);
    assert_eq!(upstream.count(), 1);
}

// go: internal/integration/playground_test.go::TestPlaygroundChatRequiresDashboardAuth
#[tokio::test]
async fn playground_chat_rejects_anonymous_request() {
    let env = Env::new();
    let response = env
        .req(axum::http::Method::POST, "/api/playground/chat")
        .no_auth()
        .json(
            &json!({"model":"deepseek/deepseek-chat","messages":[{"role":"user","content":"hi"}]}),
        )
        .send()
        .await;
    response.assert_status(401);
}
