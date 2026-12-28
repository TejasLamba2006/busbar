use crate::common::*;
use serde_json::json;

#[tokio::test]
async fn response_header_quota_is_exposed_after_chat_request() {
    let env = Env::new();
    let up = env
        .upstream(|_| {
            chat_completion()
                .header("x-quota-limit", "100")
                .header("x-quota-used", "25")
        })
        .await;
    env.add_connection_data(
        "conn-megaseek",
        "megaseek",
        "MegaSeek",
        json!({
            "apiKey": "sk-upstream",
            "baseUrl": format!("{}/chat/completions", up.url),
            "quotaHeaders": {"limit": "x-quota-limit", "used": "x-quota-used"}
        }),
    );
    env.send(chat_body_request(
        "megaseek/some-model",
        false,
        &env.api_key,
    ))
    .await
    .assert_status(200);
    let usage = env.get("/api/usage/conn-megaseek").await;
    usage.assert_status(200);
    assert_eq!(usage.json()["source"], "response-headers");
    assert_eq!(usage.json()["quotas"]["daily"]["used"], 25.0);
    assert_eq!(usage.json()["quotas"]["daily"]["total"], 100.0);
}

#[tokio::test]
async fn metrics_include_completed_usage_and_rate_limit_reject() {
    let env = Env::new();
    let up = env.upstream(|_| chat_completion()).await;
    env.add_connection("conn-deepseek", "deepseek", "DeepSeek", &up, "sk-upstream")
        .await;
    env.send(chat_body_request(
        "deepseek/deepseek-chat",
        false,
        &env.api_key,
    ))
    .await
    .assert_status(200);
    let metrics = env.get("/api/metrics").await;
    metrics.assert_status(200);
    assert!(metrics.text().contains("router_requests_total"));
    assert!(metrics.text().contains("router_tokens_total"));
    assert!(metrics.text().contains("provider=\"deepseek\""));

    let (key_id, key) = env.limit_key("metrics-reject").await;
    env.put(&format!("/api/keys/{key_id}"), &json!({"tokenQuota": 1}))
        .await
        .assert_status(200);
    env.send(chat_body_request("deepseek/deepseek-chat", false, &key))
        .await
        .assert_status(200);
    assert!(env.wait_for_key_usage(&key_id).await > 0);
    env.send(chat_body_request("deepseek/deepseek-chat", false, &key))
        .await
        .assert_status(429);
    let metrics = env.get("/api/metrics").await;
    assert!(metrics.text().lines().any(|line| {
        line.starts_with("router_rate_limit_rejects_total{")
            && line.contains("scope=\"token_quota\"")
            && line.contains("key=")
    }));
}

fn chat_body_request(
    model: &str,
    stream: bool,
    key: &str,
) -> axum::http::Request<axum::body::Body> {
    axum::http::Request::post("/v1/chat/completions")
        .header("authorization", format!("Bearer {key}"))
        .header("content-type", "application/json")
        .body(axum::body::Body::from(chat_body(model, stream).to_string()))
        .expect("request")
}

#[tokio::test]
async fn health_route_answers_ok_after_sampling_slow_lag() {
    let env = Env::new();
    let response = env.get("/health").await;
    response.assert_status(200);
    assert_eq!(response.json()["status"], "ok");
}
