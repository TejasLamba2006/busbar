//! Dashboard console log: which account served a request, and the emitter level.
use axum::http::Method;
use serde_json::Value;

use crate::common::*;
use crate::util::*;

/// The console buffer is process-wide: tests that read it take turns and name their accounts uniquely.
static CONSOLE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn clear_console(env: &Env) {
    console_log();
    let res = env
        .req(Method::DELETE, "/api/translator/console-logs")
        .no_auth()
        .header(busbar_auth::CLI_TOKEN_HEADER, &env.state.auth.cli_token)
        .send()
        .await;
    assert_eq!(res.status, 200, "console-logs clear: {}", res.trunc());
}

async fn console_entries(env: &Env) -> Vec<Value> {
    let res = env
        .req(Method::GET, "/api/translator/console-logs")
        .no_auth()
        .header(busbar_auth::CLI_TOKEN_HEADER, &env.state.auth.cli_token)
        .send()
        .await;
    assert_eq!(res.status, 200, "console-logs: {}", res.trunc());
    let out = res.json();
    assert_eq!(out["success"], true, "console-logs not successful: {}", res.trunc());
    out["logs"].as_array().cloned().unwrap_or_default()
}

fn lines_with(entries: &[Value], substr: &str) -> Vec<String> {
    entries
        .iter()
        .filter_map(|e| e["line"].as_str())
        .filter(|line| line.contains(substr))
        .map(str::to_owned)
        .collect()
}

// go: internal/integration/console_account_log_test.go::TestConsoleLogNamesTheServingAccount
#[tokio::test]
async fn console_log_names_the_serving_account() {
    let _turn = CONSOLE.lock().await;
    let env = Env::new();
    clear_console(&env).await;
    let up = env.upstream(|_| chat_completion()).await;
    let (conn, name) = (unique("conn-deepseek"), unique("DeepSeek Integration"));
    env.add_connection(&conn, "deepseek", &name, &up, "sk-upstream").await;
    env.post("/v1/chat/completions", &chat_body("ds/deepseek-chat", false))
        .await
        .assert_status(200);
    env.flush_usage().await;
    let lines = lines_with(&console_entries(&env).await, "usage");
    let usage_line = lines
        .iter()
        .find(|line| line.contains(&conn))
        .unwrap_or_else(|| panic!("no usage line naming {conn} in console log: {lines:?}"));
    assert!(
        usage_line.contains(&format!("connName={name}")),
        "usage line must name the account that served the request, got {usage_line:?}"
    );
    assert!(
        usage_line.contains(&format!("conn={conn}")),
        "usage line must carry the connection id, got {usage_line:?}"
    );
}

// go: internal/integration/console_account_log_test.go::TestConsoleLogDistinguishesAccountsInRotation
#[tokio::test]
async fn console_log_distinguishes_accounts_in_rotation() {
    let _turn = CONSOLE.lock().await;
    let env = Env::new();
    clear_console(&env).await;
    let up = env.upstream(|_| chat_completion()).await;
    let (name_a, name_b) = (unique("Account A"), unique("Account B"));
    env.add_connection("conn-a", "deepseek", &name_a, &up, "sk-a").await;
    env.add_connection("conn-b", "deepseek", &name_b, &up, "sk-b").await;
    busbar_db::settings::set_provider_strategy(
        &env.db,
        "deepseek",
        &busbar_db::settings::ProviderStrategy {
            rotate_strategy: "round-robin".into(),
            sticky_limit: 1,
            ..Default::default()
        },
    )
    .expect("set round-robin strategy");
    for _ in 0..2 {
        env.post("/v1/chat/completions", &chat_body("ds/deepseek-chat", false))
            .await
            .assert_status(200);
    }
    env.flush_usage().await;
    let all = lines_with(&console_entries(&env).await, "usage");
    let lines: Vec<&String> = all
        .iter()
        .filter(|l| l.contains(&name_a) || l.contains(&name_b) || l.contains("conn-a") || l.contains("conn-b"))
        .collect();
    assert_eq!(lines.len(), 2, "want one usage line per request, got {lines:?}");
    let served_a = lines.iter().any(|l| l.contains(&format!("connName={name_a}")));
    let served_b = lines.iter().any(|l| l.contains(&format!("connName={name_b}")));
    assert!(served_a && served_b, "rotation served A={served_a} B={served_b}, want both; lines {lines:?}");
}

// go: internal/integration/console_account_log_test.go::TestConsoleLogCarriesEmitterLevel
#[tokio::test]
async fn console_log_carries_emitter_level() {
    let _turn = CONSOLE.lock().await;
    let env = Env::new();
    clear_console(&env).await;
    let up = env.upstream(|_| chat_completion()).await;
    env.add_connection(&unique("conn-deepseek"), "deepseek", "DeepSeek Integration", &up, "sk-upstream")
        .await;
    env.post("/v1/chat/completions", &chat_body("ds/deepseek-chat", false))
        .await
        .assert_status(200);
    env.flush_usage().await;
    let entries = console_entries(&env).await;
    assert!(!entries.is_empty(), "console buffer is empty after a served request");
    for entry in &entries {
        assert!(
            entry["time"].as_str().is_some_and(|t| !t.is_empty() && !t.starts_with("0001")),
            "entry has no arrival time: {entry}"
        );
    }
    assert!(
        entries.iter().any(|e| e["level"] == "info"),
        "want level=info rows for a served request, got {entries:?}"
    );

    let bad = env.req(Method::POST, "/v1/messages").raw("not-json").send().await;
    assert_eq!(bad.status, 400, "malformed messages body: {}", bad.trunc());
    let entries = console_entries(&env).await;
    let found = entries
        .iter()
        .find(|e| e["line"].as_str().is_some_and(|l| l.contains("parse JSON failed")))
        .unwrap_or_else(|| panic!("no console row for \"parse JSON failed\""));
    assert_eq!(found["level"], "error", "entry {found}");
}
