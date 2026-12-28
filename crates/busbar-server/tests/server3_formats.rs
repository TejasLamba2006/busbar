#[path = "it/common.rs"]
mod common;

use common::{Env, Reply, chat_body, chat_completion};
use serde_json::json;

#[tokio::test]
// go: internal/integration/gemini_hydrogen_floor_test.go::TestGeminiAPIHydrogenMaxTokensFloored

async fn gemini_hydrogen_max_tokens_floor_is_forwarded() {
    let env = Env::new();
    let upstream = env.upstream(|request| {
            assert_eq!(request.path, "/v1beta/openai/chat/completions");
            assert_eq!(request.json()["max_tokens"], 65_535);
            Reply::json(200, common::CHAT_COMPLETION_JSON)
        })
        .await;
    env.add_connection_data("conn-gemini-hydrogen", "gemini", "Gemini", json!({"apiKey":"sk-upstream","baseUrl":format!("{}/v1beta/openai/chat/completions", upstream.url)}));
    let body = json!({"model":"gemini/gemini-4-hydrogen","messages":[{"role":"user","content":"hi"}],"max_tokens":300});
    let response = env.post("/v1/chat/completions", &body).await;
    response.assert_status(200);
    assert_eq!(upstream.last().json()["max_tokens"], 65_535);
}

// go: internal/integration/gemini_hydrogen_floor_test.go::TestGeminiAPINonHydrogenKeepsClientMaxTokens
#[tokio::test]
async fn nonhydrogen_gemini_preserves_client_max_tokens() {
    let env = Env::new();
    let upstream = env.upstream(|_| chat_completion()).await;
    env.add_connection("conn-gemini", "gemini", "Gemini", &upstream, "sk-upstream")
        .await;
    let response = env.post("/v1/chat/completions", &json!({"model":"gemini/gemini-2.5-pro","messages":[{"role":"user","content":"hi"}],"max_tokens":300})).await;
    response.assert_status(200);
    assert_eq!(upstream.last().json()["max_tokens"], 300);
}

#[tokio::test]
// go: internal/integration/gemini_hydrogen_floor_test.go::TestGeminiAPIHydrogenFloorOnClaudeNativeClient

async fn gemini_hydrogen_floor_applies_to_messages_client() {
    let env = Env::new();
    let upstream = env.upstream(|request| {
        assert_eq!(request.path, "/v1beta/openai/chat/completions");
        assert_eq!(request.json()["max_tokens"], 65_535);
        Reply::json(200, common::CHAT_COMPLETION_JSON)
    }).await;
    env.add_connection_data("conn-gemini-msg", "gemini", "Gemini", json!({"apiKey":"sk-upstream","baseUrl":format!("{}/v1beta/openai/chat/completions", upstream.url)}));
    let response = env.post("/v1/messages", &json!({"model":"gemini/gemini-4-hydrogen","messages":[{"role":"user","content":"hi"}],"max_tokens":300})).await;
    response.assert_status(200);
    assert_eq!(upstream.last().json()["max_tokens"], 65_535);
}

// go: internal/integration/bedrock_test.go::TestBedrockRejectsTheWrongModelFamilyBeforeBilling
#[tokio::test]
async fn wrong_model_family_fails_before_provider_dispatch() {
    let env = Env::new();
    let upstream = env.upstream(|_| chat_completion()).await;
    env.add_connection(
        "conn-bedrock",
        "bedrock",
        "Bedrock",
        &upstream,
        "sk-upstream",
    )
    .await;
    let body = chat_body("bedrock/xai-grok-3", false);
    let response = env.post("/v1/messages", &body).await;
    assert!(response.status >= 400);
    assert_eq!(upstream.count(), 0);
}
