#[path = "it/common.rs"]
mod common;

use common::{Env, chat_body, chat_completion};
use busbar_db::settings::{RateLimitDefaults, set_rate_limit_defaults};
use serde_json::json;

// go: internal/integration/ratelimit_metrics_test.go::TestRateLimiterRejectsThroughRouter
#[tokio::test]
async fn rate_limiter_rejects_before_upstream() {
    let env = Env::new();
    let upstream = env.upstream(|_| chat_completion()).await;
    env.add_connection("conn-rpm", "deepseek", "DeepSeek", &upstream, "sk-upstream")
        .await;
    let (id, key) = env.limit_key("rpm-bound").await;
    env.put(&format!("/api/keys/{id}"), &json!({"rateLimitRpm":2}))
        .await
        .assert_status(200);
    for _ in 0..2 {
        env.req(axum::http::Method::POST, "/v1/chat/completions")
            .api_key(&key)
            .json(&chat_body("deepseek/deepseek-chat", false))
            .send()
            .await
            .assert_status(200);
    }
    env.req(axum::http::Method::POST, "/v1/chat/completions")
        .api_key(&key)
        .json(&chat_body("deepseek/deepseek-chat", false))
        .send()
        .await
        .assert_status(429);
    assert_eq!(upstream.count(), 2);
}

// go: internal/integration/ratelimit_remaining_headers_test.go::TestAdmittedRequestsCarryRemainingQuota
#[tokio::test]
async fn admitted_requests_carry_remaining_rpm() {
    let env = Env::new();
    let upstream = env.upstream(|_| chat_completion()).await;
    env.add_connection(
        "conn-rpm-headroom",
        "deepseek",
        "DeepSeek",
        &upstream,
        "sk-upstream",
    )
    .await;
    let (id, key) = env.limit_key("rpm-headroom").await;
    env.put(&format!("/api/keys/{id}"), &json!({"rateLimitRpm":3}))
        .await
        .assert_status(200);
    let first = env
        .req(axum::http::Method::POST, "/v1/chat/completions")
        .api_key(&key)
        .json(&chat_body("deepseek/deepseek-chat", false))
        .send()
        .await;
    first.assert_status(200);
    assert_eq!(first.header("x-ratelimit-limit-rpm"), "3");
    assert_eq!(first.header("x-ratelimit-remaining-rpm"), "2");
    let second = env
        .req(axum::http::Method::POST, "/v1/chat/completions")
        .api_key(&key)
        .json(&chat_body("deepseek/deepseek-chat", false))
        .send()
        .await;
    second.assert_status(200);
    assert_eq!(second.header("x-ratelimit-remaining-rpm"), "1");
}

// go: internal/integration/ratelimit_remaining_headers_test.go::TestAdmittedRequestsWithoutLimitsCarryNoQuotaHeaders
#[tokio::test]
async fn admitted_requests_without_limits_have_no_quota_headers() {
    let (env, _upstream) = Env::provider().await;
    let res = env
        .post(
            "/v1/chat/completions",
            &chat_body("deepseek/deepseek-chat", false),
        )
        .await;
    res.assert_status(200);
    for name in [
        "x-ratelimit-limit",
        "x-ratelimit-remaining",
        "x-ratelimit-reset",
        "x-ratelimit-limit-rpm",
        "x-ratelimit-remaining-rpm",
    ] {
        assert!(res.header(name).is_empty(), "{name} unexpectedly present");
    }
}

// go: internal/integration/ratelimit_metrics_test.go::TestGlobalRateLimitDefaultAppliesToUnsetKeys
#[tokio::test]
async fn global_rate_limit_default_applies_to_unset_key() {
    let env = Env::new();
    let upstream = env.upstream(|_| chat_completion()).await;
    env.add_connection(
        "conn-global-rpm",
        "deepseek",
        "DeepSeek",
        &upstream,
        "sk-upstream",
    )
    .await;
    set_rate_limit_defaults(
        &env.db,
        RateLimitDefaults {
            enabled: true,
            rpm: 1,
            window_seconds: 60,
            ..Default::default()
        },
    )
    .expect("set defaults");
    env.post(
        "/v1/chat/completions",
        &chat_body("deepseek/deepseek-chat", false),
    )
    .await
    .assert_status(200);
    env.post(
        "/v1/chat/completions",
        &chat_body("deepseek/deepseek-chat", false),
    )
    .await
    .assert_status(429);
    assert_eq!(upstream.count(), 1);
}

// go: internal/integration/ratelimit_metrics_test.go::TestKeyLimitOverridesGlobalDefault
#[tokio::test]
async fn per_key_rate_limit_overrides_global_default() {
    let env = Env::new();
    let upstream = env.upstream(|_| chat_completion()).await;
    env.add_connection(
        "conn-override-rpm",
        "deepseek",
        "DeepSeek",
        &upstream,
        "sk-upstream",
    )
    .await;
    set_rate_limit_defaults(
        &env.db,
        RateLimitDefaults {
            enabled: true,
            rpm: 1,
            window_seconds: 60,
            ..Default::default()
        },
    )
    .expect("set defaults");
    let (id, key) = env.limit_key("rpm-override").await;
    env.put(&format!("/api/keys/{id}"), &json!({"rateLimitRpm":5}))
        .await
        .assert_status(200);
    for _ in 0..3 {
        env.req(axum::http::Method::POST, "/v1/chat/completions")
            .api_key(&key)
            .json(&chat_body("deepseek/deepseek-chat", false))
            .send()
            .await
            .assert_status(200);
    }
}

// go: internal/integration/ratelimit_metrics_test.go::TestRateLimitDisabledByDefault
#[tokio::test]
async fn rate_limit_disabled_by_default() {
    let (env, upstream) = Env::provider().await;
    for _ in 0..10 {
        env.post(
            "/v1/chat/completions",
            &chat_body("deepseek/deepseek-chat", false),
        )
        .await
        .assert_status(200);
    }
    assert_eq!(upstream.count(), 10);
}
