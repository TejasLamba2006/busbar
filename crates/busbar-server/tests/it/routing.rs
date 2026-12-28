use crate::common::*;
use serde_json::json;

// go: internal/integration/routing_test.go::TestRetryableUpstreamErrorRotatesAccount
#[tokio::test]
async fn retryable_upstream_error_rotates_account() {
    let env = Env::new();
    let throttled = env
        .upstream(|_| {
            Reply::json(
                429,
                r#"{"error":{"message":"rate limit reached for requests","type":"rate_limit_error"}}"#,
            )
        })
        .await;
    let healthy = env.upstream(|_| chat_completion()).await;
    env.add_connection_priority(
        "conn-1",
        "deepseek",
        "Throttled Account",
        &throttled,
        "sk-throttled",
        1,
    )
    .await;
    env.add_connection_priority(
        "conn-2",
        "deepseek",
        "Healthy Account",
        &healthy,
        "sk-healthy",
        2,
    )
    .await;

    let res = env
        .post(
            "/v1/chat/completions",
            &chat_body("deepseek/deepseek-chat", false),
        )
        .await;
    res.assert_status(200);
    assert_eq!(throttled.count(), 1);
    assert_eq!(healthy.count(), 1);

    let second = env
        .post(
            "/v1/chat/completions",
            &chat_body("deepseek/deepseek-chat", false),
        )
        .await;
    second.assert_status(200);
    assert_eq!(throttled.count(), 1, "the locked account must be skipped");
    assert_eq!(healthy.count(), 2);
}

// go: internal/integration/routing_test.go::TestAllAccountsThrottledSurfacesThrottle
#[tokio::test]
async fn all_accounts_throttled_surfaces_throttle() {
    let env = Env::new();
    let first = env
        .upstream(|_| {
            Reply::json(
                429,
                r#"{"error":{"message":"quota exhausted","type":"rate_limit_error"}}"#,
            )
        })
        .await;
    let second = env
        .upstream(|_| {
            Reply::json(
                429,
                r#"{"error":{"message":"quota exhausted too","type":"rate_limit_error"}}"#,
            )
        })
        .await;
    env.add_connection("conn-1", "deepseek", "Account One", &first, "sk-one")
        .await;
    env.add_connection("conn-2", "deepseek", "Account Two", &second, "sk-two")
        .await;

    let res = env
        .post(
            "/v1/chat/completions",
            &chat_body("deepseek/deepseek-chat", false),
        )
        .await;
    res.assert_status(429);
    assert!(
        res.error_message().contains("quota exhausted"),
        "want the upstream throttle reason from the last account tried"
    );
    assert_eq!(first.count(), 1);
    assert_eq!(second.count(), 1);
}

// go: internal/integration/routing_test.go::TestDisabledConnectionIsNotUsed
#[tokio::test]
async fn disabled_connection_is_not_used() {
    let env = Env::new();
    let disabled = env.upstream(|_| chat_completion()).await;
    let enabled = env.upstream(|_| chat_completion()).await;
    env.add_connection(
        "conn-disabled",
        "deepseek",
        "Disabled Account",
        &disabled,
        "sk-disabled",
    )
    .await;
    env.add_connection(
        "conn-enabled",
        "deepseek",
        "Enabled Account",
        &enabled,
        "sk-enabled",
    )
    .await;
    env.repo
        .set_connection_active("conn-disabled", false)
        .expect("disable connection");

    let res = env
        .post(
            "/v1/chat/completions",
            &chat_body("deepseek/deepseek-chat", false),
        )
        .await;
    res.assert_status(200);
    assert_eq!(disabled.count(), 0);
    assert_eq!(enabled.count(), 1);
}

// go: internal/integration/routing_test.go::TestProvidersStayIsolated
#[tokio::test]
async fn providers_stay_isolated() {
    let env = Env::new();
    let deepseek = env.upstream(|_| chat_completion()).await;
    let groq = env.upstream(|_| chat_completion()).await;
    env.add_connection(
        "conn-deepseek",
        "deepseek",
        "DeepSeek Account",
        &deepseek,
        "sk-deepseek-only",
    )
    .await;
    env.add_connection("conn-groq", "groq", "Groq Account", &groq, "sk-groq-only")
        .await;

    let res = env
        .post(
            "/v1/chat/completions",
            &chat_body("deepseek/deepseek-chat", false),
        )
        .await;
    res.assert_status(200);
    assert_eq!(deepseek.count(), 1);
    assert_eq!(
        groq.count(),
        0,
        "a deepseek/ model must not fall through to another provider"
    );
    assert_eq!(
        deepseek.last().header("authorization"),
        "Bearer sk-deepseek-only"
    );
}

// go: internal/integration/routing_test.go::TestProviderAliasResolvesToTheSameAccount
#[tokio::test]
async fn provider_alias_resolves_to_the_same_account() {
    let env = Env::new();
    let upstream = env.upstream(|_| chat_completion()).await;
    env.add_connection(
        "conn-deepseek",
        "deepseek",
        "DeepSeek Account",
        &upstream,
        "sk-upstream",
    )
    .await;

    let res = env
        .post(
            "/v1/chat/completions",
            &chat_body("ds/deepseek-chat", false),
        )
        .await;
    res.assert_status(200);
    assert_eq!(upstream.count(), 1);
    assert_eq!(upstream.last().model(), "deepseek-chat");
}

// go: internal/integration/routing_test.go::TestModelAliasRedirectsToTheProvider
#[tokio::test]
async fn model_alias_redirects_to_the_provider() {
    let env = Env::new();
    let upstream = env.upstream(|_| chat_completion()).await;
    env.add_connection(
        "conn-deepseek",
        "deepseek",
        "DeepSeek Account",
        &upstream,
        "sk-deepseek",
    )
    .await;
    env.repo
        .set_kv(
            "modelAliases",
            "team-fast",
            &json!("deepseek/deepseek-chat").to_string(),
        )
        .expect("set model alias");

    let res = env
        .post("/v1/chat/completions", &chat_body("team-fast", false))
        .await;
    res.assert_status(200);
    assert_eq!(upstream.count(), 1);
    assert_eq!(upstream.last().model(), "deepseek-chat");
}
