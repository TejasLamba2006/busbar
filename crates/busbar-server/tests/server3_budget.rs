#[path = "it/common.rs"]
mod common;

use axum::http::Method;
use common::{Env, Reply, chat_body, chat_completion};
use busbar_db::{SqlExt, usage::{UsageBundleWrite, UsageHistoryWrite}};
use serde_json::json;

async fn chat_with_key(env: &Env, key: &str, body: &serde_json::Value) -> common::Res {
    env.req(Method::POST, "/v1/chat/completions")
        .api_key(key)
        .json(body)
        .send()
        .await
}

fn ledger_mask(key: &str) -> String {
    busbar_chat::usage_log::mask_api_key(key)
}

// go: internal/integration/usage_test.go::TestSuccessfulRequestIsRecordedInUsageHistory
#[tokio::test]
async fn successful_request_is_recorded_in_usage_history() {
    let (env, _upstream) = Env::provider().await;
    env.post(
        "/v1/chat/completions",
        &chat_body("deepseek/deepseek-chat", false),
    )
    .await
    .assert_status(200);
    let rows = env.usage_rows().await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].provider, "deepseek");
    assert_eq!(rows[0].model, "deepseek-chat");
    assert_eq!(rows[0].endpoint, "/v1/chat/completions");
    assert_eq!(rows[0].status, "success");
    assert_eq!(rows[0].prompt_tokens, 11);
    assert_eq!(rows[0].completion_tokens, 7);
    assert_eq!(rows[0].connection_id, "conn-deepseek");
    assert_ne!(rows[0].api_key, "sk-upstream");
}

// go: internal/integration/usage_test.go::TestFailedRequestIsNotCountedAsSpend
#[tokio::test]
async fn failed_request_is_not_counted_as_spend() {
    let env = Env::new();
    env.keep_request_details();
    let upstream = env
        .upstream(|_| {
            Reply::json(
                500,
                r#"{"error":{"message":"upstream exploded","type":"server_error"}}"#,
            )
        })
        .await;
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
            &chat_body("deepseek/deepseek-chat", false),
        )
        .await;
    res.assert_status(500);
    assert!(
        env.usage_rows().await.is_empty(),
        "failed request must not enter billing history"
    );
    assert!(
        !env.request_details().await.is_empty(),
        "failure must remain visible in request diagnostics"
    );
}

// go: internal/integration/usage_test.go::TestUsageStatsAggregatesCompletedRequests
#[tokio::test]
async fn usage_stats_aggregate_completed_requests() {
    let (env, _upstream) = Env::provider().await;
    env.keep_request_details();
    for _ in 0..2 {
        env.post(
            "/v1/chat/completions",
            &chat_body("deepseek/deepseek-chat", false),
        )
        .await
        .assert_status(200);
    }
    env.flush_usage().await;
    let stats = env.get("/api/usage/stats?period=all").await;
    stats.assert_status(200);
    let stats = stats.json();
    assert_eq!(stats["totalRequests"], 2);
    assert_eq!(stats["totalPromptTokens"], 22);
    assert_eq!(stats["byProvider"]["deepseek"]["requests"], 2);
    assert_eq!(stats["byProvider"]["deepseek"]["promptTokens"], 22);
}

// go: internal/integration/period_budget_test.go::TestPeriodBudgetRefusesExhaustedKey
#[tokio::test]
async fn exhausted_key_budget_refuses_before_upstream() {
    let env = Env::new();
    let upstream = env.upstream(|_| chat_completion()).await;
    env.add_connection(
        "conn-budget",
        "deepseek",
        "DeepSeek",
        &upstream,
        "sk-upstream",
    )
    .await;
    let (id, key) = env.limit_key("budget-hard").await;
    env.put(
        &format!("/api/keys/{id}"),
        &json!({"limitMicros":1_000_000,"budgetPeriod":"total","hardCutoff":true}),
    )
    .await
    .assert_status(200);
    env.repo
        .write_usage_bundle(&UsageBundleWrite {
            history: UsageHistoryWrite {
                provider: "deepseek".into(),
                model: "deepseek-chat".into(),
                connection_id: "conn-budget".into(),
                api_key: "sk-upstream".into(),
                client_key: ledger_mask(&key),
                endpoint: "/v1/chat/completions".into(),
                prompt_tokens: 1_000,
                completion_tokens: 500,
                cost: 2.0,
                status: "success".into(),
                tokens: "{}".into(),
                meta: "{}".into(),
                ..Default::default()
            },
            ..Default::default()
        })
        .expect("seed exhausted budget");
    let response = chat_with_key(&env, &key, &chat_body("deepseek/deepseek-chat", false)).await;
    response.assert_status(402);
    assert_eq!(response.header("x-budget-limit"), "1.00");
    assert_eq!(response.header("x-budget-spent"), "2.00");
    assert_eq!(upstream.count(), 0);
}

// go: internal/integration/tag_budget_test.go::TestTagBudgetLeavesUntaggedRequestsAlone
#[tokio::test]
async fn untagged_request_is_not_gated_by_tag_budget() {
    let env = Env::new();
    let upstream = env.upstream(|_| chat_completion()).await;
    env.add_connection(
        "conn-tags",
        "deepseek",
        "DeepSeek",
        &upstream,
        "sk-upstream",
    )
    .await;
    env.patch_settings(json!({"tagBudgets":{"team-a":{"limitMicros":1,"period":"total"}}}));
    let response = env
        .post(
            "/v1/chat/completions",
            &chat_body("deepseek/deepseek-chat", false),
        )
        .await;
    response.assert_status(200);
    assert_eq!(upstream.count(), 1);
}

// go: internal/integration/tag_budget_test.go::TestTagBudgetChargesSpendToTheRequestTags
#[tokio::test]
async fn tag_budget_spend_is_attributed_only_to_the_request_tag() {
    let env = Env::new();
    let upstream = env.upstream(|_| chat_completion()).await;
    env.add_connection_data("conn-tag-attribution", "deepseek", "DeepSeek", json!({"apiKey":"sk-upstream","baseUrl":upstream.chat_url(),"providerSpecificData":{"tags":["team-a"]}}));
    let (_, key) = env.limit_key("tag-attribution").await;
    let mut body = chat_body("deepseek/deepseek-chat", false);
    body["metadata"] = json!({"tags":["team-a"]});
    env.req(Method::POST, "/v1/chat/completions")
        .api_key(&key)
        .json(&body)
        .send()
        .await
        .assert_status(200);
    env.flush_usage().await;
    let tagged = env
        .repo
        .spend_for_key_tag_since(&key, "team-a", "")
        .expect("tag spend");
    assert!(
        tagged.tokens > 0,
        "tagged turn missing from ledger: {tagged:?}"
    );
    let other = env
        .repo
        .spend_for_key_tag_since(&key, "team-z", "")
        .expect("other tag spend");
    assert_eq!(other, busbar_policy::budget::Spend::default());
}

// go: internal/integration/tag_budget_test.go::TestTagBudgetInheritsTheKeyDefaultTag
#[tokio::test]
async fn key_default_tag_applies_to_requests_without_metadata() {
    let env = Env::new();
    let upstream = env.upstream(|_| chat_completion()).await;
    env.add_connection(
        "conn-tag-default",
        "deepseek",
        "DeepSeek",
        &upstream,
        "sk-upstream",
    )
    .await;
    env.patch_settings(json!({"tagBudgets":{"team-a":{"limitMicros":1,"period":"total"}}}));
    let (id, key) = env.limit_key("tag-default").await;
    env.repo
        .set_api_key_default_tag(&id, "team-a")
        .expect("set default tag");
    env.repo
        .write_usage_bundle(&UsageBundleWrite {
            history: UsageHistoryWrite {
                provider: "deepseek".into(),
                model: "deepseek-chat".into(),
                connection_id: "conn-tag-default".into(),
                api_key: "sk-upstream".into(),
                client_key: ledger_mask(&key),
                endpoint: "/v1/chat/completions".into(),
                prompt_tokens: 1000,
                completion_tokens: 500,
                cost: 2.0,
                status: "success".into(),
                tokens: "{}".into(),
                meta: "{}".into(),
                tags: "team-a".into(),
                ..Default::default()
            },
            ..Default::default()
        })
        .expect("seed tag budget usage");
    let response = chat_with_key(&env, &key, &chat_body("deepseek/deepseek-chat", false)).await;
    response.assert_status(402);
    assert_eq!(upstream.count(), 0);
}
// go: internal/integration/period_budget_test.go::TestPeriodBudgetAllowsUnderCeiling
#[tokio::test]
async fn period_budget_allows_spend_under_limit() {
    let env = Env::new();
    let upstream = env.upstream(|_| chat_completion()).await;
    env.add_connection(
        "conn-budget-under",
        "deepseek",
        "DeepSeek",
        &upstream,
        "sk-upstream",
    )
    .await;
    let (id, key) = env.limit_key("budget-under").await;
    env.put(
        &format!("/api/keys/{id}"),
        &json!({"limitMicros":10_000_000,"budgetPeriod":"monthly","hardCutoff":true}),
    )
    .await
    .assert_status(200);
    env.repo
        .write_usage_bundle(&UsageBundleWrite {
            history: UsageHistoryWrite {
                provider: "deepseek".into(),
                model: "deepseek-chat".into(),
                connection_id: "conn-budget-under".into(),
                api_key: "sk-upstream".into(),
                client_key: ledger_mask(&key),
                endpoint: "/v1/chat/completions".into(),
                prompt_tokens: 1000,
                completion_tokens: 500,
                cost: 0.5,
                status: "success".into(),
                tokens: "{}".into(),
                meta: "{}".into(),
                ..Default::default()
            },
            ..Default::default()
        })
        .expect("seed under-budget spend");
    chat_with_key(&env, &key, &chat_body("deepseek/deepseek-chat", false))
        .await
        .assert_status(200);
    assert_eq!(upstream.count(), 1);
}

// go: internal/integration/period_budget_test.go::TestPeriodBudgetAlertHeaderOnSoftCeiling
#[tokio::test]
async fn soft_period_budget_emits_approaching_header() {
    let env = Env::new();
    let upstream = env.upstream(|_| chat_completion()).await;
    env.add_connection(
        "conn-budget-soft",
        "deepseek",
        "DeepSeek",
        &upstream,
        "sk-upstream",
    )
    .await;
    let (id, key) = env.limit_key("budget-soft").await;
    env.put(
        &format!("/api/keys/{id}"),
        &json!({"limitMicros":1_000_000,"budgetPeriod":"monthly","alertPct":80,"hardCutoff":false}),
    )
    .await
    .assert_status(200);
    env.repo
        .write_usage_bundle(&UsageBundleWrite {
            history: UsageHistoryWrite {
                provider: "deepseek".into(),
                model: "deepseek-chat".into(),
                connection_id: "conn-budget-soft".into(),
                api_key: "sk-upstream".into(),
                client_key: ledger_mask(&key),
                endpoint: "/v1/chat/completions".into(),
                prompt_tokens: 1000,
                completion_tokens: 500,
                cost: 0.90,
                status: "success".into(),
                tokens: "{}".into(),
                meta: "{}".into(),
                ..Default::default()
            },
            ..Default::default()
        })
        .expect("seed near ceiling");
    let response = chat_with_key(&env, &key, &chat_body("deepseek/deepseek-chat", false)).await;
    response.assert_status(200);
    assert_eq!(response.header("x-budget-status"), "approaching");
}

// go: internal/integration/period_budget_test.go::TestGetApiKeyBudgetRouteIsRegistered
#[tokio::test]
async fn key_budget_route_is_registered() {
    let env = Env::new();
    let (id, _) = env.limit_key("budget-route").await;
    let response = env.get(&format!("/api/keys/{id}/budget")).await;
    response.assert_status(200);
    assert_eq!(response.json()["status"], "ok");
}

// go: internal/integration/period_budget_test.go::TestPeriodBudgetPlanAppliesToKey
#[tokio::test]
async fn plan_budget_applies_to_key() {
    let env = Env::new();
    let upstream = env.upstream(|_| chat_completion()).await;
    env.add_connection(
        "conn-budget-plan",
        "deepseek",
        "DeepSeek",
        &upstream,
        "sk-upstream",
    )
    .await;
    env.repo
        .create_plan(&busbar_db::repo::Plan {
            id: "budget-plan".into(),
            name: "Budget plan".into(),
            limit_micros: 1_000_000,
            period: "monthly".into(),
            hard_cutoff: 1,
            tenant_id: "default".into(),
            description: String::new(),
            limit_tokens: 0,
            rpm_limit: 0,
            tpm_limit: 0,
            rph_limit: 0,
            rpd_limit: 0,
            concurrency_limit: 0,
            alert_pct: 80,
            allowed_models: Vec::new(),
            created_at: String::new(),
            updated_at: String::new(),
            extra: serde_json::Map::new(),
        })
        .expect("create plan");
    let (id, key) = env.limit_key("budget-plan-key").await;
    env.repo
        .set_api_key_plan(&id, "budget-plan")
        .expect("assign plan");
    env.repo
        .write_usage_bundle(&UsageBundleWrite {
            history: UsageHistoryWrite {
                provider: "deepseek".into(),
                model: "deepseek-chat".into(),
                connection_id: "conn-budget-plan".into(),
                api_key: "sk-upstream".into(),
                client_key: ledger_mask(&key),
                endpoint: "/v1/chat/completions".into(),
                prompt_tokens: 1000,
                completion_tokens: 500,
                cost: 2.0,
                status: "success".into(),
                tokens: "{}".into(),
                meta: "{}".into(),
                ..Default::default()
            },
            ..Default::default()
        })
        .expect("seed plan usage");
    let response = chat_with_key(&env, &key, &chat_body("deepseek/deepseek-chat", false)).await;
    response.assert_status(402);
    assert_eq!(upstream.count(), 0);
}

// go: internal/integration/period_budget_test.go::TestPeriodBudgetWindowFloor
#[tokio::test]
async fn monthly_budget_ignores_out_of_window_usage() {
    let env = Env::new();
    let upstream = env.upstream(|_| chat_completion()).await;
    env.add_connection(
        "conn-budget-old",
        "deepseek",
        "DeepSeek",
        &upstream,
        "sk-upstream",
    )
    .await;
    let (id, key) = env.limit_key("budget-old").await;
    env.put(
        &format!("/api/keys/{id}"),
        &json!({"limitMicros":1_000_000,"budgetPeriod":"monthly","hardCutoff":true}),
    )
    .await
    .assert_status(200);
    let before_last_month = (chrono::Utc::now() - chrono::Duration::days(95))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    env.db.with(|connection| {
        connection.execute("INSERT INTO usageHistory(timestamp,provider,model,connectionId,apiKey,clientKey,endpoint,promptTokens,completionTokens,cost,status,tokens,meta) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?)", rusqlite::params![before_last_month, "deepseek", "deepseek-chat", "conn-budget-old", "sk-upstream", ledger_mask(&key), "/v1/chat/completions", 1000, 500, 9.0, "success", "{}", "{}"]).db()
    }).expect("seed expired usage");
    chat_with_key(&env, &key, &chat_body("deepseek/deepseek-chat", false))
        .await
        .assert_status(200);
    assert_eq!(upstream.count(), 1);
}
// go: internal/integration/tag_budget_test.go::TestTagBudgetRefusesExhaustedTag
#[tokio::test]
async fn exhausted_tag_budget_refuses_tagged_request() {
    let env = Env::new();
    let upstream = env.upstream(|_| chat_completion()).await;
    env.add_connection_data("conn-tag", "deepseek", "DeepSeek", json!({"apiKey":"sk-upstream","baseUrl":upstream.chat_url(),"providerSpecificData":{"tags":["team-a"]}}));
    env.patch_settings(json!({"tagBudgets":{"team-a":{"limitMicros":1,"period":"total"}}}));
    let (_id, key) = env.limit_key("tag-budget-seed").await;
    env.repo
        .write_usage_bundle(&UsageBundleWrite {
            history: UsageHistoryWrite {
                provider: "deepseek".into(),
                model: "deepseek-chat".into(),
                connection_id: "conn-tag".into(),
                api_key: "sk-upstream".into(),
                client_key: ledger_mask(&key),
                endpoint: "/v1/chat/completions".into(),
                prompt_tokens: 1_000,
                completion_tokens: 500,
                cost: 2.0,
                status: "success".into(),
                tokens: "{}".into(),
                meta: "{}".into(),
                tags: "team-a".into(),
                ..Default::default()
            },
            ..Default::default()
        })
        .expect("seed exhausted tag");
    let mut body = chat_body("deepseek/deepseek-chat", false);
    body["metadata"] = json!({"tags":["team-a"]});
    let response = chat_with_key(&env, &key, &body).await;
    response.assert_status(402);
    assert_eq!(response.header("x-budget-limit"), "0.00");
    assert_eq!(upstream.count(), 0);
}
