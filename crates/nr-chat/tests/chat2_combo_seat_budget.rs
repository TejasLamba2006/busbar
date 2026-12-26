mod common;

use common::{Reply, call, chat, fixture, spawn_mock};
use serde_json::json;

// go: internal/handlers/chat/combo_seat_budget_test.go::TestComboSeatAttemptBudgetAdvancesToNextMember
#[tokio::test]
async fn combo_seat_budget_advances_to_healthy_member() {
    let stalled =
        spawn_mock(|_, _| Reply::json(503, r#"{"error":{"message":"service unavailable"}}"#)).await;
    let healthy = spawn_mock(|_, _| Reply::ok("healthy fallback response")).await;
    let f = fixture();
    f.upstream_conn("deepseek", "conn-ds", 0, &stalled.url);
    f.upstream_conn("groq", "conn-gq", 1, &healthy.url);
    f.combo(
        "budget-combo",
        &["deepseek/deepseek-chat", "groq/qwen3-32b"],
        "llm",
    );
    f.raw_settings(r#"{"seatAttemptBudgetMs":40,"providerOverrides":{"deepseek":{"retryPolicy":{"maxRetries":3,"baseDelayMs":2000}}}}"#);
    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("budget-combo")).await;
    assert_eq!(status.as_u16(), 200, "{body}");
    assert!(body.contains("healthy fallback response"), "{body}");
    assert_eq!(stalled.hits(), 4);
}

// go: internal/handlers/chat/combo_seat_budget_test.go::TestComboSeatAttemptBudgetUnsetAllowsRetries
#[tokio::test]
async fn unset_combo_seat_budget_keeps_retry_policy_active() {
    let stalled =
        spawn_mock(|_, _| Reply::json(503, r#"{"error":{"message":"service unavailable"}}"#)).await;
    let healthy = spawn_mock(|_, _| Reply::ok("healthy fallback response")).await;
    let f = fixture();
    f.upstream_conn("deepseek", "conn-ds", 0, &stalled.url);
    f.upstream_conn("groq", "conn-gq", 1, &healthy.url);
    f.combo(
        "budget-combo-unset",
        &["deepseek/deepseek-chat", "groq/qwen3-32b"],
        "llm",
    );
    f.raw_settings(r#"{"providerRetryPolicy":{"deepseek":{"maxRetries":3,"baseDelayMs":1}}}"#);
    let (status, _, body) = call(
        &f.app(),
        "/chat/completions",
        &json!({"model":"budget-combo-unset","messages":[{"role":"user","content":"hello"}]}),
    )
    .await;
    assert_eq!(status.as_u16(), 200, "{body}");
    assert!(body.contains("healthy fallback response"), "{body}");
    assert_eq!(stalled.hits(), 4);
}
