//! Rate-limit rejection headers and the `/api/metrics` counters.
use axum::http::Method;
use busbar_db::repo::GuardrailPolicy;
use serde_json::json;

use crate::common::*;

async fn limited_key(env: &Env, name: &str, rpm: i64) -> String {
    let (id, plaintext) = env.limit_key(name).await;
    env.put(&format!("/api/keys/{id}"), &json!({"rateLimitRpm": rpm}))
        .await
        .assert_status(200);
    plaintext
}

async fn chat_as(env: &Env, key: &str) -> Res {
    env.req(Method::POST, "/v1/chat/completions")
        .json(&chat_body("deepseek/deepseek-chat", false))
        .api_key(key)
        .send()
        .await
}

// go: internal/integration/ratelimit_metrics_test.go::TestRateLimitRejectionCarriesRetryHeaders
#[tokio::test]
async fn rate_limit_rejection_carries_retry_headers() {
    let (env, _up) = Env::provider().await;
    let key = limited_key(&env, "headers", 1).await;
    chat_as(&env, &key).await;
    let res = chat_as(&env, &key).await;
    assert_eq!(res.status, 429, "{}", res.trunc());
    for header in ["retry-after", "x-ratelimit-limit", "x-ratelimit-remaining", "x-ratelimit-reset"] {
        assert!(!res.header(header).is_empty(), "429 is missing {header}");
    }
    assert_eq!(res.header("x-ratelimit-limit"), "1", "want the configured limit");
    let message = res.error_message();
    assert!(message.contains("Retry after"), "429 message {message:?} does not state the retry delay");
}

// go: internal/integration/ratelimit_metrics_test.go::TestMetricsEndpointRequiresAuth
#[tokio::test]
async fn metrics_endpoint_requires_auth() {
    let env = Env::new();
    let res = env.req(Method::GET, "/api/metrics").no_auth().send().await;
    assert_eq!(res.status, 401, "anonymous /api/metrics: {}", res.trunc());
}

// go: internal/integration/ratelimit_metrics_test.go::TestMetricsCountsServedRequests
#[tokio::test]
async fn metrics_counts_served_requests() {
    let (env, _up) = Env::provider().await;
    env.post("/v1/chat/completions", &chat_body("deepseek/deepseek-chat", false))
        .await
        .assert_status(200);
    let res = env.get("/api/metrics").await;
    res.assert_status(200);
    let body = res.text();
    assert!(body.contains("router_requests_total"), "metrics do not expose router_requests_total: {}", res.trunc());
    assert!(body.contains(r#"provider="deepseek""#), "a served request did not reach the counter: {}", res.trunc());
}

// go: internal/integration/ratelimit_metrics_test.go::TestMetricsCountsRateLimitRejections
#[tokio::test]
async fn metrics_counts_rate_limit_rejections() {
    let (env, _up) = Env::provider().await;
    let key = limited_key(&env, "metric-limited", 1).await;
    chat_as(&env, &key).await;
    chat_as(&env, &key).await;
    let res = env.get("/api/metrics").await;
    let body = res.text();
    assert!(
        body.contains("router_rate_limit_rejects_total"),
        "metrics do not expose router_rate_limit_rejects_total: {}",
        res.trunc()
    );
    assert!(body.contains(r#"scope="rpm""#), "the rejection was not counted: {}", res.trunc());
}

// go: internal/integration/ratelimit_metrics_test.go::TestMetricsCountsGuardrailDecisions
#[tokio::test]
async fn metrics_counts_guardrail_decisions() {
    let env = Env::new();
    let up = env
        .upstream(|_| {
            Reply::json(
                200,
                r#"{"choices":[{"index":0,"message":{"role":"assistant","content":"mail billing@acme-corp.com"}}]}"#,
            )
        })
        .await;
    env.add_connection("conn-deepseek", "deepseek", "DeepSeek Integration", &up, "sk-upstream")
        .await;
    env.repo
        .create_guardrail_policy(&GuardrailPolicy {
            id: "pol-metrics-pii".into(),
            tenant_id: String::new(),
            scope: "global".into(),
            scope_id: String::new(),
            name: "integration pii".into(),
            enabled: 1,
            config: json!({"detectors": ["pii"], "action": "mask"}),
            created_at: String::new(),
            updated_at: String::new(),
            extra: Default::default(),
        })
        .expect("create guardrail policy");
    let res = env
        .post("/v1/chat/completions", &chat_body("deepseek/deepseek-chat", false))
        .await;
    assert!(!res.text().contains("billing@acme-corp.com"), "address survived the policy: {}", res.trunc());
    let metrics = env.get("/api/metrics").await;
    let body = metrics.text();
    assert!(
        body.contains("router_guardrail_decisions_total"),
        "metrics do not expose router_guardrail_decisions_total: {}",
        metrics.trunc()
    );
    assert!(body.contains(r#"direction="outbound""#), "the guardrail decision was not counted: {}", metrics.trunc());
}
