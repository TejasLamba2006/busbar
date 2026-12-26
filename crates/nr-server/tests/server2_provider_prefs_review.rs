#[path = "it/common.rs"]
mod common;

use common::{Env, chat_body, chat_completion};
use serde_json::json;

fn prefs_body(model: &str, prefs: serde_json::Value) -> serde_json::Value {
    let mut body = chat_body(model, false);
    body["provider"] = prefs;
    body
}

// go: internal/integration/provider_prefs_review_test.go::TestProviderPreferencesSteerSeparatesCacheEntries
#[tokio::test]
async fn provider_preferences_steer_separates_cache_entries() {
    let env = Env::new();
    env.patch_settings(json!({"semanticCacheEnabled":true,"promptCacheEnabled":true}));
    let deepseek = env.upstream(|_| common::Reply::json(200, r#"{"id":"d","object":"chat.completion","choices":[{"index":0,"message":{"role":"assistant","content":"FROM_DEEPSEEK"}}],"usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}}"#)).await;
    let groq = env.upstream(|_| common::Reply::json(200, r#"{"id":"g","object":"chat.completion","choices":[{"index":0,"message":{"role":"assistant","content":"FROM_GROQ"}}],"usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}}"#)).await;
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
    env.add_combo(
        "combo-1",
        "resilient",
        &["deepseek/deepseek-chat", "groq/llama-3.3-70b-versatile"],
    );

    let first = env
        .post(
            "/v1/chat/completions",
            &prefs_body("resilient", json!({"ignore":["deepseek"]})),
        )
        .await;
    first.assert_status(200);
    assert!(first.text().contains("FROM_GROQ"));
    let second = env
        .post(
            "/v1/chat/completions",
            &prefs_body("resilient", json!({"ignore":["groq"]})),
        )
        .await;
    second.assert_status(200);
    assert!(
        second.text().contains("FROM_DEEPSEEK"),
        "steer crossed cached response: {}",
        second.trunc()
    );
    assert_ne!(second.header("x-cache"), "HIT");
    assert_eq!(groq.count(), 1);
    assert_eq!(deepseek.count(), 1);

    let repeat = env
        .post(
            "/v1/chat/completions",
            &prefs_body("resilient", json!({"ignore":["deepseek"]})),
        )
        .await;
    repeat.assert_status(200);
    assert_eq!(repeat.header("x-cache"), "HIT");
    assert!(repeat.text().contains("FROM_GROQ"));
    assert_eq!(groq.count(), 1);
}

// go: internal/integration/provider_prefs_review_test.go::TestProviderPreferencesExcludeByNodePrefix
#[tokio::test]
async fn provider_preferences_exclude_by_node_prefix() {
    let env = Env::new();
    let upstream = env.upstream(|_| chat_completion()).await;
    env.add_node(
        "openai-compatible-chat-bn",
        "openai-compatible",
        "BN Node",
        json!({"prefix":"bn","apiType":"openai-compatible"}),
    );
    env.add_connection_data(
        "conn-bn",
        "openai-compatible-chat-bn",
        "BN Node",
        json!({
            "apiKey":"sk-bn","baseUrl":upstream.chat_url(),"providerSpecificData":{"prefix":"bn"}
        }),
    );
    env.post(
        "/v1/chat/completions",
        &prefs_body("bn/some-model", json!({})),
    )
    .await
    .assert_status(200);
    assert_eq!(upstream.count(), 1);
    for ignore in ["bn", "openai-compatible-chat-bn"] {
        let response = env
            .post(
                "/v1/chat/completions",
                &prefs_body("bn/some-model", json!({"ignore":[ignore]})),
            )
            .await;
        assert_eq!(response.status, 400, "{}", response.trunc());
        assert_eq!(upstream.count(), 1, "excluded node was called");
    }
}
