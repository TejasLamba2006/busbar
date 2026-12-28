use crate::common::*;
use axum::http::Method;
use serde_json::{Value, json};

async fn chat_as(env: &Env, key: &str, body: &Value) -> Res {
    env.req(Method::POST, "/v1/chat/completions")
        .api_key(key)
        .json(body)
        .send()
        .await
}

// go: internal/integration/keys_quota_reset_test.go::TestQuotaResetReopensAnExhaustedKey
#[tokio::test]
async fn quota_reset_reopens_an_exhausted_key() {
    let (env, upstream) = Env::provider().await;
    let (id, plaintext) = env.limit_key("quota-reset").await;
    env.put(&format!("/api/keys/{id}"), &json!({"tokenQuota": 1}))
        .await
        .assert_status(200);

    let body = chat_body("deepseek/deepseek-chat", false);
    chat_as(&env, &plaintext, &body).await.assert_status(200);
    let dispatched = upstream.count();
    let used = env.wait_for_key_usage(&id).await;
    assert!(
        used > 1,
        "recorded spend = {used}, want more than the 1-token budget"
    );

    let rejected = chat_as(&env, &plaintext, &body).await;
    rejected.assert_status(429);
    assert_eq!(rejected.header("x-token-quota-limit"), "1");
    assert!(
        !rejected.header("x-token-quota-used").is_empty(),
        "a refusal must say how much was spent"
    );
    assert_eq!(
        upstream.count(),
        dispatched,
        "the refused request reached the provider"
    );

    let reset = env
        .req(Method::POST, &format!("/api/keys/{id}/reset-quota"))
        .send()
        .await;
    reset.assert_status(200);
    let out = reset.json();
    assert_eq!(out["status"], "ok");
    assert_eq!(out["usedTokens"], 0);
    assert!(
        out["quotaResetId"].as_i64().unwrap_or(0) > 0,
        "want the usageHistory mark the reset recorded: {out}"
    );
    assert_eq!(out["tokenQuota"], 1, "a reset must not clear the budget");
    assert_eq!(env.key_usage_from_list(&id).await, 0);

    chat_as(&env, &plaintext, &body).await.assert_status(200);
}

// go: internal/integration/keys_quota_reset_test.go::TestQuotaResetRejectsAnUnknownKey
#[tokio::test]
async fn quota_reset_rejects_an_unknown_key() {
    let (env, _up) = Env::provider().await;
    env.req(Method::POST, "/api/keys/does-not-exist/reset-quota")
        .send()
        .await
        .assert_status(404);
}

// go: internal/integration/keys_quotas_limits_test.go::TestQuotaExhaustionAnswers429
#[tokio::test]
async fn quota_exhaustion_answers_429() {
    let (env, upstream) = Env::provider().await;
    let (id, plaintext) = env.limit_key("quota-429").await;
    env.put(&format!("/api/keys/{id}"), &json!({"tokenQuota": 1}))
        .await
        .assert_status(200);

    let body = chat_body("deepseek/deepseek-chat", false);
    chat_as(&env, &plaintext, &body).await.assert_status(200);
    let dispatched = upstream.count();
    let used = env.wait_for_key_usage(&id).await;
    assert!(
        used > 1,
        "recorded spend = {used}, want more than the 1-token budget"
    );

    let rejected = chat_as(&env, &plaintext, &body).await;
    rejected.assert_status(429);
    assert_eq!(rejected.header("x-token-quota-limit"), "1");
    assert!(!rejected.header("x-token-quota-used").is_empty());
    assert_eq!(refusal_type(&rejected), "insufficient_quota");
    assert_eq!(
        upstream.count(),
        dispatched,
        "the refused request reached the provider"
    );
}

fn long_conversation() -> Value {
    let messages: Vec<Value> = (0..40)
        .map(|i| json!({"role": if i % 2 == 1 { "assistant" } else { "user" }, "content": "x".repeat(400)}))
        .collect();
    json!({"model": "deepseek/deepseek-chat", "messages": messages, "max_tokens": 4000})
}

// go: internal/integration/keys_quotas_limits_test.go::TestKeyContextLimitTrimsTheRequest
#[tokio::test]
async fn key_context_limit_trims_the_request() {
    let (env, upstream) = Env::provider().await;
    let (id, plaintext) = env.limit_key("context-limit").await;
    let body = long_conversation();

    chat_as(&env, &plaintext, &body).await.assert_status(200);
    let unbounded = upstream.last().body.len();

    env.put(&format!("/api/keys/{id}"), &json!({"contextLimit": 200}))
        .await
        .assert_status(200);
    let after = chat_as(&env, &plaintext, &body).await;
    after.assert_status(200);
    let bounded = upstream.last().body.len();
    assert!(
        bounded < unbounded,
        "bounded request was not trimmed: {bounded} bytes upstream, want fewer than {unbounded}"
    );
}

// go: internal/integration/keys_quotas_limits_test.go::TestKeyContextLimitLeavesOtherKeysAlone
#[tokio::test]
async fn key_context_limit_leaves_other_keys_alone() {
    let (env, upstream) = Env::provider().await;
    let (id, plaintext) = env.limit_key("context-limited").await;
    let (_, other) = env.limit_key("context-free").await;
    let body = long_conversation();

    env.put(&format!("/api/keys/{id}"), &json!({"contextLimit": 200}))
        .await
        .assert_status(200);
    chat_as(&env, &plaintext, &body).await;
    let bounded = upstream.last().body.len();
    chat_as(&env, &other, &body).await;
    let unbounded = upstream.last().body.len();
    assert!(
        unbounded > bounded,
        "the key without a ceiling was trimmed too: {unbounded} bytes, want more than {bounded}"
    );
}

// go: internal/integration/keys_policy_test.go::TestKeyPolicyRoundTrip
#[tokio::test]
async fn key_policy_round_trip() {
    let env = Env::new();
    let create = env
        .post(
            "/api/keys",
            &json!({"name": "policy-roundtrip", "key": "sk-policy-216"}),
        )
        .await;
    create.assert_status(200);
    let id = create.json()["id"].as_str().unwrap_or_default().to_owned();
    let metadata = r#"{"customerId":"acme","priceCents":5000}"#;
    env.put(
        &format!("/api/keys/{id}"),
        &json!({"rateLimitRpm": 30, "rateLimitTpm": 1500, "rateLimitConcurrency": 4,
                "expiresAt": "2030-01-02T03:04:05Z", "metadata": metadata}),
    )
    .await
    .assert_status(200);
    let rows = env.get("/api/keys").await.json();
    let got = rows
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["id"] == id.as_str()))
        .cloned()
        .expect("key listed");
    assert_eq!(got["rateLimitRpm"], 30);
    assert_eq!(got["rateLimitTpm"], 1500);
    assert_eq!(got["rateLimitConcurrency"], 4);
    assert_eq!(got["expiresAt"], "2030-01-02T03:04:05Z");
    assert_eq!(got["metadata"], metadata);
}

async fn allowlist(env: &Env, id: &str) -> Vec<String> {
    let res = env.get(&format!("/api/keys/{id}/models")).await;
    res.assert_status(200);
    res.json()["models"]
        .as_array()
        .map(|models| {
            models
                .iter()
                .filter_map(|m| m.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

// go: internal/integration/keys_policy_test.go::TestKeyModelAllowlistRoundTrip
#[tokio::test]
async fn key_model_allowlist_round_trip() {
    let env = Env::new();
    let create = env
        .post(
            "/api/keys",
            &json!({"name": "allowlist", "key": "sk-allowlist-216"}),
        )
        .await;
    let id = create.json()["id"].as_str().unwrap_or_default().to_owned();
    env.put(
        &format!("/api/keys/{id}/models"),
        &json!({"models": ["e2e/allowed-*", "gpt-4o"]}),
    )
    .await
    .assert_status(200);
    let got = allowlist(&env, &id).await;
    assert_eq!(got.len(), 2, "allowlist = {got:?}");
    for pattern in ["e2e/allowed-*", "gpt-4o"] {
        assert!(
            got.iter().any(|p| p == pattern),
            "allowlist {got:?} is missing {pattern:?}"
        );
    }
}

// go: internal/integration/keys_policy_test.go::TestKeyPolicySavePreservesAllowlist
#[tokio::test]
async fn key_policy_save_preserves_allowlist() {
    let env = Env::new();
    let create = env
        .post(
            "/api/keys",
            &json!({"name": "preserve", "key": "sk-preserve-216"}),
        )
        .await;
    let id = create.json()["id"].as_str().unwrap_or_default().to_owned();
    env.put(
        &format!("/api/keys/{id}/models"),
        &json!({"models": ["claude/*"]}),
    )
    .await
    .assert_status(200);
    env.put(
        &format!("/api/keys/{id}"),
        &json!({"rateLimitRpm": 60, "metadata": r#"{"customerId":"acme"}"#}),
    )
    .await
    .assert_status(200);
    let got = allowlist(&env, &id).await;
    assert!(
        got.iter().any(|p| p == "claude/*"),
        "allowlist = {got:?}, want it to still hold claude/* after a policy-only write"
    );
    let rows = env.get("/api/keys").await.json();
    let row = rows
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["id"] == id.as_str()))
        .cloned()
        .expect("key listed");
    assert_eq!(row["rateLimitRpm"], 60);
}
