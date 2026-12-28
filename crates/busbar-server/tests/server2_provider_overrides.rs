#[path = "it/common.rs"]
mod common;

use common::{Env, chat_body, chat_completion};
use serde_json::json;

// go: internal/integration/provider_overrides_test.go::TestProviderHeaderOverrideReachesUpstream
#[tokio::test]
async fn provider_header_override_reaches_upstream() {
    let env = Env::new();
    let upstream = env.upstream(|_| chat_completion()).await;
    env.add_connection(
        "conn-deepseek",
        "deepseek",
        "DeepSeek",
        &upstream,
        "sk-upstream",
    )
    .await;
    busbar_db::settings::set_provider_override(
        &env.db,
        "deepseek",
        Some(&busbar_db::settings::ProviderOverrides {
            headers: std::collections::BTreeMap::from([
                ("X-Tenant".into(), "acme".into()),
                ("X-Trace".into(), "abc-123".into()),
            ]),
            ..Default::default()
        }),
    )
    .expect("store provider override");
    let response = env
        .post(
            "/v1/chat/completions",
            &chat_body("deepseek/deepseek-chat", false),
        )
        .await;
    response.assert_status(200);
    let sent = upstream.last();
    assert_eq!(sent.header("x-tenant"), "acme");
    assert_eq!(sent.header("x-trace"), "abc-123");
    assert!(sent.header("authorization").contains("sk-upstream"));
}

// go: internal/integration/provider_overrides_test.go::TestProviderHeaderOverrideBeatsRegistryHeader
#[tokio::test]
async fn provider_header_override_beats_registry_header() {
    let env = Env::new();
    let upstream = env.upstream(|_| chat_completion()).await;
    env.add_connection(
        "conn-minimax",
        "minimax-code",
        "MiniMax",
        &upstream,
        "oauth-key",
    )
    .await;
    busbar_db::settings::set_provider_override(
        &env.db,
        "minimax-code",
        Some(&busbar_db::settings::ProviderOverrides {
            headers: std::collections::BTreeMap::from([(
                "User-Agent".into(),
                "override-agent".into(),
            )]),
            ..Default::default()
        }),
    )
    .expect("store provider override");
    let response = env
        .post(
            "/v1/messages",
            &common::claude_messages_body("minimax-code/MiniMax-M3", false),
        )
        .await;
    assert_eq!(response.status, 200, "{}", response.trunc());
    assert_eq!(upstream.last().header("user-agent"), "override-agent");
}

// go: internal/integration/provider_overrides_test.go::TestProviderHeaderOverrideIsScopedToItsProvider
#[tokio::test]
async fn provider_header_override_is_scoped_to_its_provider() {
    let env = Env::new();
    let deepseek = env.upstream(|_| chat_completion()).await;
    let groq = env.upstream(|_| chat_completion()).await;
    env.add_connection("conn-deepseek", "deepseek", "DeepSeek", &deepseek, "ds-key")
        .await;
    env.add_connection("conn-groq", "groq", "Groq", &groq, "gq-key")
        .await;
    busbar_db::settings::set_provider_override(
        &env.db,
        "deepseek",
        Some(&busbar_db::settings::ProviderOverrides {
            headers: std::collections::BTreeMap::from([(
                "X-Scoped".into(),
                "deepseek-only".into(),
            )]),
            ..Default::default()
        }),
    )
    .expect("store provider override");
    env.post(
        "/v1/chat/completions",
        &chat_body("deepseek/deepseek-chat", false),
    )
    .await
    .assert_status(200);
    env.post(
        "/v1/chat/completions",
        &chat_body("groq/llama-3.3-70b-versatile", false),
    )
    .await
    .assert_status(200);
    assert_eq!(deepseek.last().header("x-scoped"), "deepseek-only");
    assert!(groq.last().header("x-scoped").is_empty());
}

// go: internal/integration/provider_overrides_test.go::TestProviderHeaderOverrideCannotStealCredentials
#[tokio::test]
async fn provider_header_override_cannot_steal_credentials() {
    let env = Env::new();
    env.add_node(
        "openai-compatible-custom",
        "openai-compatible",
        "Custom",
        json!({"prefix":"custom"}),
    );
    let response = env
        .put(
            "/api/providers/openai-compatible-custom/overrides",
            &json!({"headers":{"Authorization":"Bearer stolen"}}),
        )
        .await;
    assert_ne!(
        response.status,
        200,
        "credential-stealing override accepted: {}",
        response.trunc()
    );
}
