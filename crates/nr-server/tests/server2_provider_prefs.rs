#[path = "it/common.rs"]
mod common;

use common::{Env, chat_body, chat_completion};
use serde_json::json;

fn prefs_body(model: &str, prefs: serde_json::Value) -> serde_json::Value {
    let mut body = chat_body(model, false);
    body["provider"] = prefs;
    body
}

async fn add_two_providers(env: &Env) -> (common::Upstream, common::Upstream) {
    let deepseek = env.upstream(|_| chat_completion()).await;
    let groq = env.upstream(|_| chat_completion()).await;
    env.add_connection(
        "conn-deepseek",
        "deepseek",
        "DeepSeek",
        &deepseek,
        "sk-deepseek",
    )
    .await;
    env.add_connection("conn-groq", "groq", "Groq", &groq, "sk-groq")
        .await;
    (deepseek, groq)
}

// go: internal/integration/provider_prefs_test.go::TestProviderPreferencesIgnoreSteersTheCombo
#[tokio::test]
async fn provider_preferences_ignore_steers_the_combo() {
    let env = Env::new();
    let (excluded, kept) = add_two_providers(&env).await;
    env.add_combo(
        "combo-1",
        "resilient",
        &["deepseek/deepseek-chat", "groq/llama-3.3-70b-versatile"],
    );
    let response = env
        .post(
            "/v1/chat/completions",
            &prefs_body("resilient", json!({"ignore":["deepseek"]})),
        )
        .await;
    response.assert_status(200);
    assert_eq!(excluded.count(), 0);
    assert_eq!(kept.count(), 1);
    assert_eq!(kept.last().model(), "llama-3.3-70b-versatile");
}

// go: internal/integration/provider_prefs_test.go::TestProviderPreferencesOnlyRejectsAnExcludedSingleModel
#[tokio::test]
async fn provider_preferences_only_rejects_an_excluded_single_model() {
    let env = Env::new();
    let upstream = env.upstream(|_| chat_completion()).await;
    env.add_connection(
        "conn-deepseek",
        "deepseek",
        "DeepSeek",
        &upstream,
        "sk-deepseek",
    )
    .await;
    let response = env
        .post(
            "/v1/chat/completions",
            &prefs_body("deepseek/deepseek-chat", json!({"only":["groq"]})),
        )
        .await;
    assert_eq!(response.status, 400, "{}", response.trunc());
    assert!(!response.error_message().is_empty());
    assert_eq!(upstream.count(), 0);
}

// go: internal/integration/provider_prefs_test.go::TestProviderPreferencesOrderWithFallbacksDisabled
#[tokio::test]
async fn provider_preferences_order_with_fallbacks_disabled() {
    let env = Env::new();
    let (first, second) = add_two_providers(&env).await;
    env.add_combo(
        "combo-1",
        "resilient",
        &["deepseek/deepseek-chat", "groq/llama-3.3-70b-versatile"],
    );
    let response = env
        .post(
            "/v1/chat/completions",
            &prefs_body(
                "resilient",
                json!({"order":["groq"],"allow_fallbacks":false}),
            ),
        )
        .await;
    response.assert_status(200);
    assert_eq!(first.count(), 0);
    assert_eq!(second.count(), 1);
}

// go: internal/integration/provider_prefs_test.go::TestProviderPreferencesOnTheMessagesLane
#[tokio::test]
async fn provider_preferences_on_the_messages_lane() {
    let env = Env::new();
    let (excluded, kept) = add_two_providers(&env).await;
    env.add_combo(
        "combo-1",
        "resilient",
        &["deepseek/deepseek-chat", "groq/llama-3.3-70b-versatile"],
    );
    let mut body = common::claude_messages_body("resilient", false);
    body["provider"] = json!({"ignore":["deepseek"]});
    let response = env.post("/v1/messages", &body).await;
    response.assert_status(200);
    assert_eq!(excluded.count(), 0);
    assert_eq!(kept.count(), 1);
}
