//! A streamed turn is billed like any other: its usage reaches the ledger the quota and budget
//! gates read, so the next request of an exhausted key is refused.
use crate::common::*;
use axum::http::Method;
use serde_json::{Value, json};

async fn stream_as(env: &Env, key: &str, body: &Value) -> Res {
    env.req(Method::POST, "/v1/chat/completions")
        .api_key(key)
        .json(body)
        .send()
        .await
}

async fn streaming_env() -> (Env, Upstream) {
    let env = Env::new();
    let up = env.upstream(|_| Reply::sse(SSE_STREAM_BODY)).await;
    env.add_connection(
        "conn-stream",
        "deepseek",
        "DeepSeek Stream",
        &up,
        "sk-upstream",
    )
    .await;
    (env, up)
}

#[tokio::test]
async fn streamed_usage_exhausts_the_key_token_quota() {
    let (env, upstream) = streaming_env().await;
    let (id, plaintext) = env.limit_key("stream-quota").await;
    env.put(&format!("/api/keys/{id}"), &json!({"tokenQuota": 1}))
        .await
        .assert_status(200);
    let body = chat_body("deepseek/deepseek-chat", true);

    let served = stream_as(&env, &plaintext, &body).await;
    served.assert_status(200);
    assert!(served.text().contains("streamed "), "{}", served.trunc());
    let dispatched = upstream.count();
    let used = env.wait_for_key_usage(&id).await;
    assert!(
        used > 1,
        "recorded spend = {used}, want more than the 1-token quota"
    );

    let refused = stream_as(&env, &plaintext, &body).await;
    refused.assert_status(429);
    assert_eq!(refused.header("x-token-quota-limit"), "1");
    assert_eq!(
        upstream.count(),
        dispatched,
        "the refused request reached the provider"
    );
}

#[tokio::test]
async fn streamed_usage_exhausts_the_key_token_budget() {
    let (env, upstream) = streaming_env().await;
    let (id, plaintext) = env.limit_key("stream-budget").await;
    env.put(
        &format!("/api/keys/{id}"),
        &json!({"limitTokens": 5, "budgetPeriod": "total", "hardCutoff": true}),
    )
    .await
    .assert_status(200);
    let body = chat_body("deepseek/deepseek-chat", true);

    stream_as(&env, &plaintext, &body).await.assert_status(200);
    let dispatched = upstream.count();
    env.flush_usage().await;

    let refused = stream_as(&env, &plaintext, &body).await;
    refused.assert_status(402);
    assert_eq!(
        upstream.count(),
        dispatched,
        "the refused request reached the provider"
    );
}

#[tokio::test]
async fn streamed_hold_is_released_when_the_body_ends() {
    let (env, _up) = streaming_env().await;
    let (id, plaintext) = env.limit_key("stream-hold").await;
    env.put(
        &format!("/api/keys/{id}"),
        &json!({"limitMicros": 1_000_000_000_i64, "budgetPeriod": "total", "hardCutoff": true}),
    )
    .await
    .assert_status(200);
    let mut body = chat_body("deepseek/deepseek-chat", true);
    body["max_tokens"] = json!(4000);

    stream_as(&env, &plaintext, &body).await.assert_status(200);
    assert_eq!(
        busbar_policy::budget::held_micros(&busbar_policy::budget::key_dim(&plaintext)),
        0
    );
}

#[tokio::test]
async fn tag_budget_refuses_the_tag_after_its_spend() {
    let (env, upstream) = streaming_env().await;
    let mut team_a = env
        .connection_data("conn-stream")
        .as_object()
        .unwrap()
        .clone();
    team_a.insert("providerSpecificData".into(), json!({"tags": ["team-a"]}));
    env.repo
        .update_connection_data_context("conn-stream", &serde_json::to_string(&team_a).unwrap())
        .expect("tag team-a connection");
    let mut team_b = team_a.clone();
    team_b.insert("providerSpecificData".into(), json!({"tags": ["team-b"]}));
    env.add_connection_data(
        "conn-team-b",
        "deepseek",
        "DeepSeek Team B",
        Value::Object(team_b),
    );
    let (_, plaintext) = env.limit_key("tag-budget").await;
    env.patch_settings(json!({"tagBudgets": {"team-a": {"limitMicros": 1, "period": "total"}}}));
    let mut tagged = chat_body("deepseek/deepseek-chat", true);
    tagged["metadata"] = json!({"tags": ["Team-A"]});

    stream_as(&env, &plaintext, &tagged)
        .await
        .assert_status(200);
    assert_eq!(
        upstream.count(),
        1,
        "team-a request reaches its matching connection"
    );
    let dispatched = upstream.count();
    env.flush_usage().await;

    let refused = stream_as(&env, &plaintext, &tagged).await;
    refused.assert_status(402);
    assert!(
        refused.error_message().contains("tag \"team-a\""),
        "{}",
        refused.trunc()
    );
    assert_eq!(upstream.count(), dispatched);
    // Another tag, and an untagged request, are not bound by it.
    let mut other = tagged.clone();
    other["metadata"] = json!({"tags": ["team-b"]});
    stream_as(&env, &plaintext, &other).await.assert_status(200);
    stream_as(&env, &plaintext, &chat_body("deepseek/deepseek-chat", true))
        .await
        .assert_status(200);
}

#[tokio::test]
async fn model_budget_refuses_the_model_after_its_spend() {
    let (env, upstream) = streaming_env().await;
    let (_, plaintext) = env.limit_key("model-budget").await;
    env.patch_settings(
        json!({"modelBudgets": {"deepseek/deepseek-*": {"limitMicros": 1, "period": "total"}}}),
    );
    let body = chat_body("deepseek/deepseek-chat", true);

    stream_as(&env, &plaintext, &body).await.assert_status(200);
    let dispatched = upstream.count();
    env.flush_usage().await;

    let refused = stream_as(&env, &plaintext, &body).await;
    refused.assert_status(402);
    assert!(
        refused.error_message().contains("model \"deepseek-chat\""),
        "{}",
        refused.trunc()
    );
    assert_eq!(upstream.count(), dispatched);
}

#[tokio::test]
async fn session_iteration_cap_refuses_the_next_call_of_a_session() {
    let (env, _up) = streaming_env().await;
    let (id, plaintext) = env.limit_key("session-cap").await;
    env.put(&format!("/api/keys/{id}"), &json!({"maxIterations": 1}))
        .await
        .assert_status(200);
    let send = |session: &'static str| {
        let (env, plaintext) = (&env, &plaintext);
        async move {
            env.req(Method::POST, "/v1/chat/completions")
                .api_key(plaintext)
                .header("x-session-id", session)
                .json(&chat_body("deepseek/deepseek-chat", true))
                .send()
                .await
        }
    };
    send("s1").await.assert_status(200);
    send("s1").await.assert_status(429);
    send("s2").await.assert_status(200);
}
