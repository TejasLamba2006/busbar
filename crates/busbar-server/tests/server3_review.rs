#[path = "it/common.rs"]
mod common;

use axum::{body::Body, extract::ConnectInfo, http::{Method, Request}};
use common::{Env, chat_body, chat_completion};
use serde_json::{Value, json};
use std::net::SocketAddr;

async fn local_setup(env: &Env, payload: &Value) -> common::Res {
    let mut request = Request::builder().method(Method::POST).uri("/api/setup")
        .header("content-type", "application/json").header("host", "localhost").header("origin", "http://localhost")
        .body(Body::from(serde_json::to_vec(payload).expect("setup request JSON"))).expect("setup request");
    request.extensions_mut().insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 30000))));
    env.send(request).await
}

fn ledger_mask(key: &str) -> String {
    busbar_chat::usage_log::mask_api_key(key)
}

// go: internal/integration/setup_wizard_test.go::TestSetupWizardFreshInstall
#[tokio::test]
async fn setup_wizard_fresh_install_with_loopback_peer() {
    let env = Env::new();
    let initial = env.req(Method::GET, "/api/setup").no_auth().send().await;
    initial.assert_status(200);
    assert_eq!(initial.json()["status"], true);
    assert_eq!(initial.json()["requestIsLocal"], false);
    let applied = local_setup(&env, &json!({"password":"first-run-password"})).await;
    applied.assert_status(200);
    assert_eq!(applied.json()["success"], true);
    assert!(applied.headers.get("set-cookie").is_some());
    local_setup(&env, &json!({"password":"second-password"})).await.assert_status(403);
    assert_eq!(env.get("/api/setup").await.json()["status"], false);
}

// go: internal/integration/setup_wizard_test.go::TestSetupWizardRejectsShortPassword
#[tokio::test]
async fn setup_wizard_rejects_short_password_with_loopback_peer() {
    let env = Env::new();
    local_setup(&env, &json!({"password":"short"})).await.assert_status(400);
}

// go: internal/integration/setup_wizard_test.go::TestSetupWizardPersonalModeHidesSurfaces
#[tokio::test]
async fn setup_wizard_personal_mode_is_a_sidebar_preset() {
    let env = Env::new();
    let setup = local_setup(&env, &json!({"password":"first-run-password","advancedMode":false})).await;
    setup.assert_status(200);
    let cookie = setup.header("set-cookie");
    let token = cookie.split(';').next().unwrap_or_default();
    let settings = env.req(Method::GET, "/api/settings").no_auth().header("cookie", token).send().await;
    settings.assert_status(200);
    let hidden = settings.json()["navVisibility"]["hidden"].as_array().cloned().unwrap_or_default();
    assert!(hidden.iter().any(|entry| entry == "plans"));
    assert!(hidden.iter().any(|entry| entry == "jailbreak"));
    assert!(!hidden.iter().any(|entry| entry == "token-saver"));
    env.req(Method::GET, "/api/plans").no_auth().header("cookie", token).send().await.assert_status(200);
}

// go: internal/integration/setup_wizard_test.go::TestSetupWizardAdvancedModeLeavesNavAlone
#[tokio::test]
async fn setup_wizard_advanced_mode_preserves_navigation() {
    let env = Env::new();
    let setup = local_setup(&env, &json!({"password":"first-run-password","advancedMode":true})).await;
    setup.assert_status(200);
    let token = setup.header("set-cookie");
    let settings = env.req(Method::GET, "/api/settings").no_auth().header("cookie", token.split(';').next().unwrap_or_default()).send().await;
    settings.assert_status(200);
    assert!(settings.json()["navVisibility"].is_null());
}

// go: internal/integration/setup_wizard_test.go::TestSetupWizardSkipPasswordDisablesLogin
#[tokio::test]
async fn setup_wizard_skip_password_disables_login() {
    let env = Env::new();
    let response = local_setup(&env, &json!({"skipPassword":true})).await;
    response.assert_status(200);
    assert_eq!(response.json()["success"], true);
    assert_eq!(response.json()["passwordSkipped"], true);
    assert_eq!(env.get("/api/settings").await.json()["requireLogin"], false);
    assert_eq!(env.get("/api/auth/status").await.json()["requireLogin"], false);
}

// go: internal/integration/setup_wizard_test.go::TestSetupWizardRefusedWhenInitialPasswordSet
#[tokio::test]
async fn setup_refuses_preconfigured_password() {
    let env = Env::with_config(|config| config.initial_password = Some("configured-password".into()));
    local_setup(&env, &json!({"password":"first-run-password"})).await.assert_status(403);
    assert_eq!(env.get("/api/setup").await.json()["status"], false);
}

// go: internal/integration/usage_test.go::TestSuccessfulRequestIsRecordedInUsageHistory
#[tokio::test]
async fn successful_turn_records_its_usage() {
    let (env, upstream) = Env::provider().await;
    env.post("/v1/chat/completions", &chat_body("deepseek/deepseek-chat", false)).await.assert_status(200);
    let rows = env.usage_rows().await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].provider, "deepseek");
    assert_eq!(rows[0].model, "deepseek-chat");
    assert_eq!(rows[0].endpoint, "/v1/chat/completions");
    assert_eq!(rows[0].status, "success");
    assert_eq!((rows[0].prompt_tokens, rows[0].completion_tokens), (11, 7));
    assert_eq!(rows[0].connection_id, "conn-deepseek");
    assert_ne!(rows[0].api_key, "sk-upstream");
    assert_eq!(upstream.count(), 1);
}

// go: internal/integration/usage_test.go::TestUsageStatsAggregatesCompletedRequests
#[tokio::test]
async fn completed_turns_aggregate_under_provider() {
    let (env, upstream) = Env::provider().await;
    for _ in 0..2 { env.post("/v1/chat/completions", &chat_body("deepseek/deepseek-chat", false)).await.assert_status(200); }
    let response = env.get("/api/usage/stats?period=all").await;
    response.assert_status(200);
    assert_eq!(response.json()["totalRequests"], 2);
    assert_eq!(response.json()["totalPromptTokens"], 22);
    assert_eq!(response.json()["byProvider"]["deepseek"]["requests"], 2);
    assert_eq!(upstream.count(), 2);
}

// go: internal/integration/period_budget_test.go::TestPeriodBudgetRefusesExhaustedKey
#[tokio::test]
async fn period_budget_refuses_spend_over_hard_limit() {
    let env = Env::new();
    let upstream = env.upstream(|_| chat_completion()).await;
    env.add_connection("conn-budget", "deepseek", "DeepSeek", &upstream, "sk-upstream").await;
    let (id, key) = env.limit_key("budget-hard").await;
    env.put(&format!("/api/keys/{id}"), &json!({"limitMicros":1_000_000,"budgetPeriod":"total","hardCutoff":true})).await.assert_status(200);
    env.repo.write_usage_bundle(&busbar_db::usage::UsageBundleWrite {history:busbar_db::usage::UsageHistoryWrite {
        provider:"deepseek".into(), model:"deepseek-chat".into(), connection_id:"conn-budget".into(), api_key:"sk-upstream".into(), client_key:ledger_mask(&key), endpoint:"/v1/chat/completions".into(), prompt_tokens:1000, completion_tokens:500, cost:2.0, status:"success".into(), tokens:"{}".into(), meta:"{}".into(), ..Default::default()
    },..Default::default()}).expect("seed ledger spend");
    let response = env.req(Method::POST,"/v1/chat/completions").api_key(&key).json(&chat_body("deepseek/deepseek-chat",false)).send().await;
    response.assert_status(402);
    assert_eq!(response.header("x-budget-limit"),"1.00");
    assert_eq!(response.header("x-budget-spent"),"2.00");
    assert_eq!(upstream.count(),0);
}

// go: internal/integration/period_budget_test.go::TestPeriodBudgetAllowsUnderCeiling
#[tokio::test]
async fn period_budget_allows_under_limit() {
    let env = Env::new();
    let upstream = env.upstream(|_| chat_completion()).await;
    env.add_connection("conn-budget-under","deepseek","DeepSeek",&upstream,"sk-upstream").await;
    let (id,key)=env.limit_key("budget-under").await;
    env.put(&format!("/api/keys/{id}"),&json!({"limitMicros":10_000_000,"budgetPeriod":"monthly","hardCutoff":true})).await.assert_status(200);
    env.repo.write_usage_bundle(&busbar_db::usage::UsageBundleWrite {history:busbar_db::usage::UsageHistoryWrite {provider:"deepseek".into(),model:"deepseek-chat".into(),connection_id:"conn-budget-under".into(),api_key:"sk-upstream".into(),client_key:ledger_mask(&key),endpoint:"/v1/chat/completions".into(),prompt_tokens:1000,completion_tokens:500,cost:0.5,status:"success".into(),tokens:"{}".into(),meta:"{}".into(),..Default::default()},..Default::default()}).expect("seed spend");
    env.req(Method::POST,"/v1/chat/completions").api_key(&key).json(&chat_body("deepseek/deepseek-chat",false)).send().await.assert_status(200);
    assert_eq!(upstream.count(),1);
}

// go: internal/integration/period_budget_test.go::TestPeriodBudgetAlertHeaderOnSoftCeiling
#[tokio::test]
async fn soft_budget_warns_without_cutoff() {
    let env = Env::new();
    let upstream = env.upstream(|_| chat_completion()).await;
    env.add_connection("conn-soft","deepseek","DeepSeek",&upstream,"sk-upstream").await;
    let (id,key)=env.limit_key("budget-soft").await;
    env.put(&format!("/api/keys/{id}"),&json!({"limitMicros":1_000_000,"budgetPeriod":"monthly","alertPct":80,"hardCutoff":false})).await.assert_status(200);
    env.repo.write_usage_bundle(&busbar_db::usage::UsageBundleWrite {history:busbar_db::usage::UsageHistoryWrite {provider:"deepseek".into(),model:"deepseek-chat".into(),connection_id:"conn-soft".into(),api_key:"sk-upstream".into(),client_key:ledger_mask(&key),endpoint:"/v1/chat/completions".into(),prompt_tokens:1000,completion_tokens:500,cost:0.90,status:"success".into(),tokens:"{}".into(),meta:"{}".into(),..Default::default()},..Default::default()}).expect("seed near ceiling");
    let response=env.req(Method::POST,"/v1/chat/completions").api_key(&key).json(&chat_body("deepseek/deepseek-chat",false)).send().await;
    response.assert_status(200);
    assert_eq!(response.header("x-budget-status"),"approaching");
}
