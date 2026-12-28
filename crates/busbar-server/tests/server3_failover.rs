#[path = "it/common.rs"]
mod common;

use common::{Env, Reply, chat_body, chat_completion};

// go: internal/integration/routing_test.go::TestAllAccountsThrottledSurfacesThrottle
#[tokio::test]
async fn all_throttled_accounts_surface_last_quota_error() {
    let env = Env::new();
    let first = env.upstream(|_| Reply::json(429, r#"{"error":{"message":"quota exhausted","type":"rate_limit_error"}}"#)).await;
    let last = env.upstream(|_| Reply::json(429, r#"{"error":{"message":"quota exhausted too","type":"rate_limit_error"}}"#)).await;
    env.add_connection("conn-throttle-1", "deepseek", "One", &first, "sk-one").await;
    env.add_connection("conn-throttle-2", "deepseek", "Two", &last, "sk-two").await;
    let response = env.post("/v1/chat/completions", &chat_body("deepseek/deepseek-chat", false)).await;
    response.assert_status(429);
    assert!(response.error_message().contains("quota exhausted"));
    assert_eq!(first.count(), 1);
    assert_eq!(last.count(), 1);
}

// go: internal/integration/routing_test.go::TestDisabledConnectionIsNotUsed
#[tokio::test]
async fn disabled_connection_never_reaches_upstream() {
    let env = Env::new();
    let disabled = env.upstream(|_| chat_completion()).await;
    let enabled = env.upstream(|_| chat_completion()).await;
    env.add_connection("conn-disabled", "deepseek", "Disabled", &disabled, "sk-disabled").await;
    env.add_connection("conn-enabled", "deepseek", "Enabled", &enabled, "sk-enabled").await;
    env.repo.set_connection_active("conn-disabled", false).expect("disable connection");
    env.post("/v1/chat/completions", &chat_body("deepseek/deepseek-chat", false)).await.assert_status(200);
    assert_eq!(disabled.count(), 0);
    assert_eq!(enabled.count(), 1);
}

// go: internal/integration/routing_test.go::TestProvidersStayIsolated
#[tokio::test]
async fn provider_routes_do_not_cross_credentials() {
    let env = Env::new();
    let deepseek = env.upstream(|_| chat_completion()).await;
    let groq = env.upstream(|_| chat_completion()).await;
    env.add_connection("conn-isolated-deepseek", "deepseek", "DeepSeek", &deepseek, "sk-deepseek-only").await;
    env.add_connection("conn-isolated-groq", "groq", "Groq", &groq, "sk-groq-only").await;
    env.post("/v1/chat/completions", &chat_body("deepseek/deepseek-chat", false)).await.assert_status(200);
    assert_eq!(deepseek.count(), 1);
    assert_eq!(groq.count(), 0);
    assert_eq!(deepseek.last().header("authorization"), "Bearer sk-deepseek-only");
}

// go: internal/integration/routing_test.go::TestProviderAliasResolvesToTheSameAccount
#[tokio::test]
async fn provider_alias_resolves_to_same_account() {
    let env = Env::new();
    let upstream = env.upstream(|_| chat_completion()).await;
    env.add_connection("conn-alias", "deepseek", "DeepSeek", &upstream, "sk-upstream").await;
    env.post("/v1/chat/completions", &chat_body("ds/deepseek-chat", false)).await.assert_status(200);
    assert_eq!(upstream.count(), 1);
    assert_eq!(upstream.last().model(), "deepseek-chat");
}

// go: internal/integration/routing_test.go::TestModelAliasRedirectsToTheProvider
#[tokio::test]
async fn model_alias_redirects_to_provider() {
    let env = Env::new();
    let upstream = env.upstream(|_| chat_completion()).await;
    env.add_connection("conn-model-alias", "deepseek", "DeepSeek", &upstream, "sk-upstream").await;
    env.repo.set_kv("modelAliases", "team-fast", r#""deepseek/deepseek-chat""#).expect("set alias");
    env.post("/v1/chat/completions", &chat_body("team-fast", false)).await.assert_status(200);
    assert_eq!(upstream.count(), 1);
    assert_eq!(upstream.last().model(), "deepseek-chat");
}
