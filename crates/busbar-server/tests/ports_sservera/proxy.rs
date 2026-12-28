//! Proxy-pool assignment: the assigned pool is dialed, strict pools never fall back to direct.
use std::time::Duration;

use axum::body::{Body, to_bytes};
use axum::http::Request;
use serde_json::json;

use crate::common::*;
use busbar_db::repo::ProxyPoolData;

/// A proxy that refuses every request and counts what reached it.
async fn counting_proxy() -> Upstream {
    Upstream::start(|_| Reply::new(502, "text/plain", "proxy refuses to tunnel")).await
}

fn pool_data(name: &str, proxy_url: &str, strict: bool) -> ProxyPoolData {
    ProxyPoolData {
        name: name.into(),
        proxy_url: proxy_url.into(),
        no_proxy: String::new(),
        r#type: "http".into(),
        strict_proxy: strict,
        last_tested_at: None,
        last_error: None,
        is_active: None,
    }
}

fn add_pool(env: &Env, name: &str, proxy_url: &str, strict: bool) -> String {
    let created = env
        .repo
        .insert_proxy_pool_data(&pool_data(name, proxy_url, strict))
        .expect("create proxy pool");
    let id = created["id"].as_str().unwrap_or_default().to_owned();
    assert!(!id.is_empty(), "pool has no id: {created:?}");
    assert!(
        env.repo.get_proxy_pool(&id).expect("read pool").is_some(),
        "proxy pool {id} was not stored"
    );
    id
}

async fn assign_pool(env: &Env, conn_id: &str, pool_id: &str) {
    let res = env
        .put(
            &format!("/api/connections/{conn_id}"),
            &json!({"proxyPoolId": pool_id, "providerSpecificData": {"proxyPoolId": pool_id}}),
        )
        .await;
    res.assert_status(200);
}

fn set_provider_strategy(env: &Env, key: &str, pool_id: &str) {
    let updates = json!({"providerStrategies": {key: {"proxyPoolId": pool_id}}});
    env.repo
        .update_settings_raw(updates.as_object().expect("updates"))
        .expect("write settings");
}

// go: internal/integration/proxy_assignment_test.go::TestAssignedProxyPoolIsActuallyDialed
#[tokio::test]
async fn assigned_proxy_pool_is_actually_dialed() {
    let cases = [
        (
            "connection level, provider without a custom executor",
            "deepseek",
            "ds/deepseek-chat",
        ),
        (
            "connection level, provider with a custom executor",
            "kiro",
            "kiro/glm-5",
        ),
        (
            "provider level, connection bound while the pool is stored under ocg",
            "opencode-go",
            "opencode-go/deepseek-flash",
        ),
    ];
    for (name, provider, model) in cases {
        let proxy = counting_proxy().await;
        let env = Env::new();
        let up = env.upstream(|_| chat_completion()).await;
        let pool_id = add_pool(&env, "pool-a", &proxy.url, false);
        match provider {
            "deepseek" => {
                env.add_connection("conn-ds", "deepseek", "DeepSeek", &up, "sk-upstream").await;
                assign_pool(&env, "conn-ds", &pool_id).await;
            }
            "kiro" => {
                env.add_connection("conn-kiro", "kiro", "Kiro", &up, "sk-upstream").await;
                assign_pool(&env, "conn-kiro", &pool_id).await;
            }
            _ => {
                env.add_connection("conn-ocg", "opencode-go", "OpenCode Go", &up, "sk-upstream").await;
                set_provider_strategy(&env, "ocg", &pool_id);
            }
        }
        let chat = env.post("/v1/chat/completions", &chat_body(model, false)).await;
        assert_ne!(
            proxy.count(),
            0,
            "{name}: the assigned proxy pool was never dialed for {provider}: the request bypassed it (status {}): {}",
            chat.status,
            chat.trunc()
        );
    }
}

// go: internal/integration/proxy_assignment_test.go::TestProviderLevelPoolReachesBespokeTransport
#[tokio::test]
async fn provider_level_pool_reaches_bespoke_transport() {
    let proxy = counting_proxy().await;
    let env = Env::new();
    let pool_id = add_pool(&env, "pool-a", &proxy.url, false);
    set_provider_strategy(&env, "mmf", &pool_id);
    let chat = env
        .post("/v1/chat/completions", &chat_body("mmf/mimo-v2.5-free", false))
        .await;
    assert_ne!(
        proxy.count(),
        0,
        "the provider-level pool was never dialed on the MiMo lane (status {}): {}",
        chat.status,
        chat.trunc()
    );
}

// go: internal/integration/proxy_assignment_test.go::TestInactiveProxyPoolDoesNotSilentlyGoDirect
#[tokio::test]
async fn inactive_proxy_pool_does_not_silently_go_direct() {
    let proxy = counting_proxy().await;
    let env = Env::new();
    let up = env.upstream(|_| chat_completion()).await;
    env.add_connection("conn-ds", "deepseek", "DeepSeek", &up, "sk-upstream").await;
    let pool_id = add_pool(&env, "pool-a", &proxy.url, false);
    assign_pool(&env, "conn-ds", &pool_id).await;
    let data = serde_json::to_value(pool_data("pool-a", &proxy.url, false)).expect("pool data");
    env.repo
        .update_proxy_pool(&pool_id, data.as_object().expect("data"), Some(false))
        .expect("deactivate pool");
    let chat = env.post("/v1/chat/completions", &chat_body("ds/deepseek-chat", false)).await;
    assert_ne!(chat.status, 200, "a bound but inactive pool must not fall back to a direct 200: {}", chat.trunc());
}

// go: internal/integration/proxy_assignment_test.go::TestProxyStampingSurvivesTheHop
#[tokio::test]
async fn proxy_stamping_survives_the_hop() {
    let origin = Upstream::start(|_| {
        Reply::json(
            200,
            r#"{"id":"c1","object":"chat.completion","created":1,"model":"deepseek-chat","choices":[{"index":0,"message":{"role":"assistant","content":"through-proxy"},"finish_reason":"stop"}],"usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}}"#,
        )
    })
    .await;
    // A forwarding proxy: replays each request against the origin with a stamp header.
    let origin_url = origin.url.clone();
    let client = reqwest::Client::new();
    let proxy_app = axum::Router::new().fallback(move |request: Request<Body>| {
        let (origin_url, client) = (origin_url.clone(), client.clone());
        async move {
            let (parts, body) = request.into_parts();
            let body = to_bytes(body, 1 << 20).await.unwrap_or_default();
            let sent = client
                .request(parts.method, format!("{origin_url}{}", parts.uri.path()))
                .header("X-Via-Proxy", "assigned")
                .body(body)
                .send()
                .await;
            match sent {
                Ok(response) => {
                    let status = response.status();
                    let content_type = response
                        .headers()
                        .get("content-type")
                        .cloned()
                        .unwrap_or_else(|| "application/json".parse().expect("header"));
                    let bytes = response.bytes().await.unwrap_or_default();
                    axum::response::Response::builder()
                        .status(status)
                        .header("content-type", content_type)
                        .body(Body::from(bytes))
                        .expect("proxy response")
                }
                Err(error) => axum::response::Response::builder()
                    .status(502)
                    .body(Body::from(error.to_string()))
                    .expect("proxy error"),
            }
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind proxy");
    let proxy_url = format!("http://{}", listener.local_addr().expect("proxy addr"));
    let proxy_task = tokio::spawn(async move {
        let _ = axum::serve(listener, proxy_app).await;
    });

    let env = Env::new();
    let up = env.upstream(|_| chat_completion()).await;
    env.add_connection("conn-ds", "deepseek", "DeepSeek", &up, "sk-upstream").await;
    let pool_id = add_pool(&env, "pool-a", &proxy_url, false);
    assign_pool(&env, "conn-ds", &pool_id).await;

    let chat = env.post("/v1/chat/completions", &chat_body("ds/deepseek-chat", false)).await;
    proxy_task.abort();
    chat.assert_status(200);
    assert_eq!(origin.count(), 1, "the origin was never reached through the assigned proxy");
    assert_eq!(
        origin.last().header("x-via-proxy"),
        "assigned",
        "origin must see the value stamped by the assigned proxy"
    );
    assert!(chat.text().contains("through-proxy"), "client must receive the origin's answer: {}", chat.trunc());
}

// go: internal/integration/strict_proxy_test.go::TestStrictPoolNeverFallsBackToTheProviderDirectly
#[tokio::test]
async fn strict_pool_never_falls_back_to_the_provider_directly() {
    let proxy = counting_proxy().await;
    let env = Env::new();
    let up = env.upstream(|_| chat_completion()).await;
    env.add_connection("conn-ds", "deepseek", "DeepSeek", &up, "sk-upstream").await;
    let pool_id = add_pool(&env, "pool-strict", &proxy.url, true);
    assign_pool(&env, "conn-ds", &pool_id).await;
    let data = serde_json::to_value(pool_data("pool-strict", &proxy.url, true)).expect("pool data");
    env.repo
        .update_proxy_pool(&pool_id, data.as_object().expect("data"), None)
        .expect("mark pool strict");
    let chat = env.post("/v1/chat/completions", &chat_body("ds/deepseek-chat", false)).await;
    assert_ne!(chat.status, 200, "a strict pool with dead proxies must not answer 200: {}", chat.trunc());
    assert_eq!(up.count(), 0, "strict traffic escaped over the real IP");
}

// go: internal/integration/strict_proxy_test.go::TestNonStrictPoolStillDegradesToDirect
#[tokio::test]
async fn non_strict_pool_still_degrades_to_direct() {
    let proxy = counting_proxy().await;
    let env = Env::new();
    let up = env.upstream(|_| chat_completion()).await;
    env.add_connection("conn-ds", "deepseek", "DeepSeek", &up, "sk-upstream").await;
    let pool_id = add_pool(&env, "pool-lax", &proxy.url, false);
    assign_pool(&env, "conn-ds", &pool_id).await;
    let chat = env.post("/v1/chat/completions", &chat_body("ds/deepseek-chat", false)).await;
    assert_ne!(
        proxy.count(),
        0,
        "the assigned pool was never dialed (status {}): {}",
        chat.status,
        chat.trunc()
    );
}

// go: internal/integration/strict_proxy_test.go::TestResponsesClientGetsTerminalEventWhenUpstreamStallsAfterFinish
#[tokio::test]
async fn responses_client_gets_terminal_event_when_upstream_stalls_after_finish() {
    let env = Env::new();
    let up = env
        .upstream(|_| {
            Reply::new(200, "text/event-stream", "").paced(vec![
                (
                    Duration::ZERO,
                    b"data: {\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"stalled\"}}]}\n\ndata: {\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n".to_vec(),
                ),
                // The upstream then holds the connection open without a [DONE].
                (Duration::from_secs(60), Vec::new()),
            ])
        })
        .await;
    env.add_connection("conn-ds", "deepseek", "DeepSeek", &up, "sk-upstream").await;
    let sent = tokio::time::timeout(
        Duration::from_secs(20),
        env.post(
            "/v1/responses",
            &json!({"model": "ds/deepseek-chat", "input": "hi", "stream": true}),
        ),
    )
    .await
    .expect("the gateway kept the stream open waiting for an upstream that had already finished");
    sent.assert_status(200);
    let body = sent.text();
    assert_eq!(
        body.matches(r#""type":"response.completed""#).count(),
        1,
        "response.completed count: {}",
        sent.trunc()
    );
    assert!(
        body.contains(r#""text":"stalled""#),
        "the terminal event must carry the answer that already streamed: {}",
        sent.trunc()
    );
}
