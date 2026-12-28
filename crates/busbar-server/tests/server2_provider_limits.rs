#[path = "it/common.rs"]
mod common;

use common::{Env, Reply, Upstream, chat_body, chat_completion};
use serde_json::json;

fn seed_node(env: &Env, upstream: &Upstream) {
    env.repo
        .create_provider_node(
            "node-nara",
            Some("openai-compatible"),
            Some("Nara"),
            &serde_json::Map::from_iter([
                ("prefix".into(), json!("nara")),
                ("apiType".into(), json!("openai-compatible")),
            ]),
        )
        .expect("seed node");
    env.add_connection_data(
        "conn-nara",
        "node-nara",
        "Nara",
        json!({
            "apiKey":"sk-node",
            "baseUrl":upstream.chat_url(),
            "providerSpecificData":{"prefix":"nara"}
        }),
    );
}

// go: internal/integration/provider_limits_test.go::TestProviderNodeRateLimitIsEnforcedThroughTheRouter
#[tokio::test]
async fn provider_node_rate_limit_is_enforced_through_the_router() {
    let env = Env::new();
    let upstream = env.upstream(|_| chat_completion()).await;
    seed_node(&env, &upstream);
    env.put("/api/provider-nodes/node-nara/limits", &json!({"rpm":1}))
        .await
        .assert_status(200);
    env.post("/v1/chat/completions", &chat_body("nara/glm-5.3", false))
        .await
        .assert_status(200);
    let refused = env
        .post("/v1/chat/completions", &chat_body("nara/glm-5.3", false))
        .await;
    assert_eq!(refused.status, 429, "{}", refused.trunc());
    assert_eq!(refused.json()["error"]["type"], "rate_limit_exceeded");
    assert_eq!(upstream.count(), 1);
}

// go: internal/integration/provider_limits_test.go::TestProviderNodeSpentQuotaIsEnforcedThroughTheRouter
#[tokio::test]
async fn provider_node_spent_quota_is_enforced_through_the_router() {
    let env = Env::new();
    let upstream = env.upstream(|_| chat_completion()).await;
    seed_node(&env, &upstream);
    env.put(
        "/api/provider-nodes/node-nara/limits",
        &json!({"tokenQuota":1}),
    )
    .await
    .assert_status(200);
    env.post("/v1/chat/completions", &chat_body("nara/glm-5.3", false))
        .await
        .assert_status(200);
    // The ledger is written behind the reply (Go's test harness writes it inline).
    env.flush_usage().await;
    let refused = env
        .post("/v1/chat/completions", &chat_body("nara/glm-5.3", false))
        .await;
    assert_eq!(refused.status, 403, "{}", refused.trunc());
    assert_eq!(
        refused.json()["error"]["type"],
        "provider_token_quota_exhausted"
    );
    assert_eq!(upstream.count(), 1);
}

// go: internal/integration/provider_limits_test.go::TestProviderNodeContractExpiryIsEnforcedThroughTheRouter
#[tokio::test]
async fn provider_node_contract_expiry_is_enforced_through_the_router() {
    let env = Env::new();
    let upstream = env.upstream(|_| chat_completion()).await;
    seed_node(&env, &upstream);
    env.put(
        "/api/provider-nodes/node-nara/limits",
        &json!({"contractExpiresAt":"2020-01-01T00:00:00Z"}),
    )
    .await
    .assert_status(200);
    let refused = env
        .post("/v1/chat/completions", &chat_body("nara/glm-5.3", false))
        .await;
    assert_eq!(refused.status, 403, "{}", refused.trunc());
    assert_eq!(refused.json()["error"]["type"], "provider_contract_expired");
    assert_eq!(upstream.count(), 0);
}
fn stored_limits(env: &Env) -> busbar_db::repo::ProviderLimits {
    env.repo
        .get_provider_limits("node-nara")
        .expect("read provider limits")
}

// go: internal/integration/provider_limits_test.go::TestProviderNodeLimitsAreEditableThroughTheRouter
#[tokio::test]
async fn provider_node_limits_are_editable_through_the_router() {
    let env = Env::new();
    env.add_node(
        "node-nara",
        "openai-compatible",
        "Nara AI",
        json!({"prefix":"nara","apiType":"openai-compatible"}),
    );
    let response = env
        .put(
            "/api/provider-nodes/node-nara/limits",
            &json!({"rpm":60,"tpm":90000,"concurrency":4,"tokenQuota":700}),
        )
        .await;
    response.assert_status(200);
    let limits = stored_limits(&env);
    assert_eq!(
        (
            limits.rpm,
            limits.tpm,
            limits.concurrency,
            limits.token_quota
        ),
        (60, 90_000, 4, 700)
    );
}

// go: internal/integration/provider_limits_test.go::TestProviderNodeLimits_ClearedToZero
#[tokio::test]
async fn provider_node_limits_cleared_to_zero() {
    let env = Env::new();
    let upstream = env.upstream(|_| chat_completion()).await;
    seed_node(&env, &upstream);
    env.put(
        "/api/provider-nodes/node-nara/limits",
        &json!({"rpm":60,"tpm":90000,"concurrency":4,"tokenQuota":700}),
    )
    .await
    .assert_status(200);
    env.put(
        "/api/provider-nodes/node-nara/limits",
        &json!({"rpm":0,"tpm":0,"concurrency":0,"tokenQuota":0}),
    )
    .await
    .assert_status(200);
    let limits = stored_limits(&env);
    assert_eq!(
        (
            limits.rpm,
            limits.tpm,
            limits.concurrency,
            limits.token_quota
        ),
        (0, 0, 0, 0)
    );
}

// go: internal/integration/provider_limits_test.go::TestProviderNodeStateRefusalDoesNotParkTheConnection
#[tokio::test]
async fn provider_node_state_refusal_does_not_park_the_connection() {
    let env = Env::new();
    let upstream = env.upstream(|_| chat_completion()).await;
    seed_node(&env, &upstream);
    env.put(
        "/api/provider-nodes/node-nara/limits",
        &json!({"contractExpiresAt":"2020-01-01T00:00:00Z"}),
    )
    .await
    .assert_status(200);
    for _ in 0..2 {
        let refused = env
            .post("/v1/chat/completions", &chat_body("nara/test-model", false))
            .await;
        assert_eq!(refused.status, 403, "{}", refused.trunc());
        assert_eq!(refused.json()["error"]["type"], "provider_contract_expired");
    }
    let stored = env
        .repo
        .get_provider_connection_by_id("conn-nara")
        .expect("read connection")
        .expect("connection")
        .data;
    assert!(
        !stored.contains("rateLimitedUntil") && !stored.contains("modelLock_"),
        "a node refusal must not park the account: {stored}"
    );
    assert!(stored.contains(r#""status":403"#), "lastError names the client's status: {stored}");
    assert_eq!(upstream.count(), 0, "the refusal comes before dispatch");
}

// An anthropic-compatible node keeps its Messages wire whatever its id is: the node row's type,
// not an id prefix, picks the executor and format.
#[tokio::test]
async fn anthropic_type_node_with_arbitrary_id_reaches_the_messages_wire() {
    let env = Env::new();
    let upstream = env
        .upstream(|_| {
            Reply::json(
                200,
                r#"{"id":"msg_1","type":"message","role":"assistant","model":"claude-x","content":[{"type":"text","text":"node-messages-ok"}],"stop_reason":"end_turn","usage":{"input_tokens":5,"output_tokens":3}}"#,
            )
        })
        .await;
    env.add_node(
        "node-claude",
        "anthropic-compatible",
        "Claude node",
        json!({"prefix":"clx","apiType":"anthropic-compatible"}),
    );
    env.add_connection_data(
        "conn-claude",
        "node-claude",
        "Claude node",
        json!({"apiKey":"sk-node","baseUrl":format!("{}/v1/messages", upstream.url)}),
    );
    let response = env
        .post("/v1/chat/completions", &chat_body("clx/claude-x", false))
        .await;
    response.assert_status(200);
    assert_eq!(upstream.count(), 1);
    let seen = upstream.last();
    assert_eq!(seen.path, "/v1/messages");
    assert!(seen.json()["max_tokens"].is_number(), "{}", seen.text());
    assert!(seen.json()["messages"].is_array());
    assert!(response.text().contains("node-messages-ok"), "{}", response.trunc());
}
