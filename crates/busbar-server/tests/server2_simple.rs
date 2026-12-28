#[path = "it/common.rs"]
mod common;

use common::{Env, Reply};
use serde_json::json;

// go: internal/integration/provider_overrides_test.go::TestProviderHeaderOverrideReachesUpstream
#[tokio::test]
async fn provider_header_override_reaches_upstream() {
    let env = Env::new();
    env.add_node(
        "openai-compatible-test",
        "openai-compatible",
        "Custom",
        json!({"prefix":"custom"}),
    );
    let upstream = env
        .upstream(|_| Reply::json(200, common::CHAT_COMPLETION_JSON))
        .await;
    env.add_connection_data(
        "conn-custom",
        "openai-compatible-test",
        "Custom",
        json!({"apiKey":"upstream-key","baseUrl":upstream.chat_url(),"headers":{"X-Example":"forwarded"}}),
    );
    let response = env
        .post(
            "/v1/chat/completions",
            &json!({
                "model":"custom/test-model","messages":[{"role":"user","content":"hi"}]
            }),
        )
        .await;
    response.assert_status(200);
    assert_eq!(upstream.last().header("x-example"), "forwarded");
}
