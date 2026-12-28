//! Go `model_budget_test.go`: the per-model spend ceiling (issue #2718), through the real routes.

use axum::Extension;
use axum::Router;
use axum::http::StatusCode;
use busbar_auth::AuthenticatedApiKey;
use busbar_db::repo::CreateApiKeyParams;
use busbar_db::usage::UsageHistoryWrite;
use serde_json::json;

use crate::common::{Fixture, Reply, call, chat, fixture, spawn_mock};

/// A caller with its own key row (no key-level budget): the ceiling under test is the model's.
fn keyed_app(f: &Fixture, raw: &str) -> Router {
    f.repo
        .create_api_key(CreateApiKeyParams {
            id: "k1".into(),
            key: raw.into(),
            name: Some("k1".into()),
            machine_id: None,
            key_display: None,
            token_quota: 0,
            context_limit: 0,
        })
        .expect("insert API key");
    let key = f
        .repo
        .get_api_key_by_key(raw)
        .expect("key lookup")
        .expect("key exists");
    f.app().layer(Extension(AuthenticatedApiKey(key)))
}

/// One served row under the masked client key, so the gate's ledger read has spend to measure.
fn seed_ledger(f: &Fixture, raw: &str, model: &str, cost: f64) {
    f.repo
        .insert_usage_history(&UsageHistoryWrite {
            provider: "deepseek".into(),
            model: model.into(),
            connection_id: "c1".into(),
            api_key: "sk-upstream".into(),
            client_key: busbar_chat::usage_log::mask_api_key(raw),
            endpoint: "/v1/chat/completions".into(),
            prompt_tokens: 10,
            completion_tokens: 5,
            cost,
            status: "success".into(),
            tokens: "{}".into(),
            meta: "{}".into(),
            ..UsageHistoryWrite::default()
        })
        .expect("ledger row");
}

fn budget(limit_micros: i64) -> serde_json::Value {
    json!({"limitMicros": limit_micros, "period": "monthly"})
}

async fn upstream_fixture(provider: &str) -> (Fixture, crate::common::Mock) {
    let up = spawn_mock(|_, _| Reply::ok("served")).await;
    let f = fixture();
    f.upstream_conn(provider, "conn-mbg", 1, &up.url);
    (f, up)
}

// go: internal/handlers/chat/model_budget_test.go::TestModelBudgetGateRefusesExhaustedModel
#[tokio::test]
async fn a_model_at_its_ceiling_is_refused_with_402() {
    let (f, up) = upstream_fixture("deepseek").await;
    let raw = "sk-mbgate...0001";
    seed_ledger(&f, raw, "deepseek-chat", 2.0);
    f.raw_settings(&json!({"modelBudgets": {"deepseek-chat": budget(1_000_000)}}).to_string());
    let (status, headers, body) =
        call(&keyed_app(&f, raw), "/chat/completions", &chat("deepseek/deepseek-chat")).await;
    assert_eq!(status, StatusCode::PAYMENT_REQUIRED, "{body}");
    assert_eq!(headers["x-budget-limit"], "1.00");
    assert_eq!(headers["x-budget-spent"], "2.00");
    assert_eq!(up.hits(), 0);
}

// go: internal/handlers/chat/model_budget_test.go::TestModelBudgetGateMatchesTheLiteLLMRule
#[tokio::test]
async fn entries_match_the_prefixed_spelling_and_their_family() {
    // The prefix rule: the client asked for anthropic/claude-opus-5 and the bare entry still binds it.
    let (f, up) = upstream_fixture("anthropic").await;
    let raw = "sk-mbgate...0002";
    seed_ledger(&f, raw, "claude-opus-5", 2.0);
    f.raw_settings(
        &json!({"modelBudgets": {
            "claude-opus-5": budget(1_000_000),
            "deepseek-*": budget(1_000_000),
        }})
        .to_string(),
    );
    let app = keyed_app(&f, raw);
    let (status, _, body) = call(&app, "/chat/completions", &chat("anthropic/claude-opus-5")).await;
    assert_eq!(status, StatusCode::PAYMENT_REQUIRED, "{body}");

    // The glob rule: an entry naming a family binds a member with no exact entry of its own.
    f.upstream_conn("deepseek", "conn-mbg-ds", 1, &up.url);
    seed_ledger(&f, raw, "deepseek-chat", 2.0);
    let (status, _, body) = call(&app, "/chat/completions", &chat("deepseek/deepseek-chat")).await;
    assert_eq!(status, StatusCode::PAYMENT_REQUIRED, "{body}");
}

// go: internal/handlers/chat/model_budget_test.go::TestModelBudgetGateExactEntryOutranksTheGlob
#[tokio::test]
async fn an_exact_entry_outranks_the_glob() {
    let (f, _up) = upstream_fixture("deepseek").await;
    let raw = "sk-mbgate...0003";
    seed_ledger(&f, raw, "deepseek-chat", 2.0);
    f.raw_settings(
        &json!({"modelBudgets": {
            "deepseek-chat": budget(1_000_000),
            "deepseek-*": budget(100_000_000),
        }})
        .to_string(),
    );
    let (status, headers, body) =
        call(&keyed_app(&f, raw), "/chat/completions", &chat("deepseek/deepseek-chat")).await;
    assert_eq!(status, StatusCode::PAYMENT_REQUIRED, "{body}");
    assert_eq!(headers["x-budget-limit"], "1.00", "the exact entry's ceiling, not the glob's 100.00");
}

// go: internal/handlers/chat/model_budget_test.go::TestModelBudgetGateInertWithoutAMatch
#[tokio::test]
async fn the_gate_is_inert_without_a_match() {
    let raw = "sk-mbgate...0004";
    let entries = json!({"modelBudgets": {"gpt-4o": budget(1_000_000)}}).to_string();

    // A model no entry names.
    let (f, up) = upstream_fixture("deepseek").await;
    seed_ledger(&f, raw, "deepseek-chat", 2.0);
    f.raw_settings(&entries);
    let (status, _, body) =
        call(&keyed_app(&f, raw), "/chat/completions", &chat("deepseek/deepseek-chat")).await;
    assert_eq!(status, StatusCode::OK, "unconfigured_model: {body}");

    // A keyless caller: nothing to measure the spend of.
    let (f, _up) = upstream_fixture("deepseek").await;
    seed_ledger(&f, raw, "deepseek-chat", 2.0);
    f.raw_settings(
        &json!({"modelBudgets": {"deepseek-chat": budget(1_000_000)}}).to_string(),
    );
    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("deepseek/deepseek-chat")).await;
    assert_eq!(status, StatusCode::OK, "keyless_caller: {body}");

    // A combo resolution: its member is chosen per attempt.
    let (f, _up) = upstream_fixture("deepseek").await;
    seed_ledger(&f, raw, "deepseek-chat", 2.0);
    f.raw_settings(
        &json!({"modelBudgets": {"deepseek-chat": budget(1_000_000)}}).to_string(),
    );
    f.combo("mb-combo", &["deepseek/deepseek-chat"], "fallback");
    let (status, _, body) =
        call(&keyed_app(&f, raw), "/chat/completions", &chat("mb-combo")).await;
    assert_eq!(status, StatusCode::OK, "combo_resolution: {body}");

    // A settings row with no model budgets leaves every request alone.
    let (f, _up) = upstream_fixture("deepseek").await;
    seed_ledger(&f, raw, "deepseek-chat", 2.0);
    f.raw_settings(&json!({"modelBudgets": {}}).to_string());
    let (status, _, body) =
        call(&keyed_app(&f, raw), "/chat/completions", &chat("deepseek/deepseek-chat")).await;
    assert_eq!(status, StatusCode::OK, "empty modelBudgets: {body}");
    assert_eq!(up.hits(), 1);
}
