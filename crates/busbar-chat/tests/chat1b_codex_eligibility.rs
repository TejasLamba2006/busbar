mod common;

use common::fixture;
use busbar_chat::attempt::resolve_provider_auth_token;
use busbar_chat::connections::{SelectCtx, codex_account_serves_model};
use busbar_db::repo::ProviderConnection;
use serde_json::json;

fn connection(provider: &str, data: &str) -> ProviderConnection {
    serde_json::from_value(json!({
        "id":"connection",
        "provider":provider,
        "authType":"oauth",
        "isActive":1,
        "data":data,
        "createdAt":"2026-07-18T00:00:00Z",
        "updatedAt":"2026-07-18T00:00:00Z"
    }))
    .expect("connection row")
}

// go: internal/handlers/chat/codex_enabled_models_test.go::TestFilterConnectionsByEnabledModels_OtherProvidersUntouched
#[test]
fn codex_enabled_models_filter_only_codex_and_empty_list_is_unrestricted() {
    let codex = connection(
        "codex",
        r#"{"providerSpecificData":{"enabledModels":["gpt-5","gpt-5-codex"]}}"#,
    );
    assert!(codex_account_serves_model(&codex, "gpt-5"));
    assert!(!codex_account_serves_model(&codex, "gpt-4o"));
    assert!(codex_account_serves_model(&codex, ""));

    let unrestricted = connection("codex", r#"{"providerSpecificData":{"enabledModels":[]}}"#);
    assert!(codex_account_serves_model(&unrestricted, "gpt-4o"));
    let other = connection(
        "openai",
        r#"{"providerSpecificData":{"enabledModels":["gpt-5"]}}"#,
    );
    assert!(codex_account_serves_model(&other, "gpt-4o"));
}

// go: internal/handlers/chat/codex_enabled_models_test.go::TestGetBestConnection_CodexEnabledModelsPickOnlyEligibleAccount
#[test]
fn codex_picker_chooses_only_account_that_enables_model() {
    let f = fixture();
    f.insert_conn(
        "codex",
        "conn-a",
        1,
        &json!({"apiKey":"a","providerSpecificData":{"enabledModels":["gpt-6-astra"]}}).to_string(),
    );
    f.insert_conn("codex", "conn-b", 2, &json!({"apiKey":"b","providerSpecificData":{"enabledModels":["gpt-6-astra","gpt-6-luna"]}}).to_string());
    let selected = f
        .state
        .get_best_connection("codex", "", &[], "gpt-6-luna", &SelectCtx::default())
        .expect("eligible account");
    assert_eq!(selected.conn.id, "conn-b");
}

// go: internal/handlers/chat/codex_enabled_models_test.go::TestGetBestConnection_CodexEnabledModelsEmptyListLeavesAccountEligible
#[test]
fn codex_empty_enabled_models_list_remains_unrestricted() {
    let f = fixture();
    f.insert_conn(
        "codex",
        "conn-empty",
        1,
        &json!({"apiKey":"key","providerSpecificData":{"enabledModels":[]}}).to_string(),
    );
    let selected = f
        .state
        .get_best_connection("codex", "", &[], "gpt-6-luna", &SelectCtx::default())
        .expect("unrestricted account");
    assert_eq!(selected.conn.id, "conn-empty");
}

// go: internal/handlers/chat/codex_enabled_models_test.go::TestPinnedConnectionIneligible_CodexEnabledModels
#[test]
fn codex_pin_to_disabled_model_falls_through_to_eligible_account() {
    let f = fixture();
    f.insert_conn(
        "codex",
        "conn-a",
        1,
        &json!({"apiKey":"a","providerSpecificData":{"enabledModels":["gpt-6-astra"]}}).to_string(),
    );
    f.insert_conn(
        "codex",
        "conn-b",
        2,
        &json!({"apiKey":"b","providerSpecificData":{"enabledModels":["gpt-6-luna"]}}).to_string(),
    );
    let selected = f
        .state
        .get_best_connection("codex", "conn-a", &[], "gpt-6-luna", &SelectCtx::default())
        .expect("eligible fallback account");
    assert_eq!(selected.conn.id, "conn-b");
}

// go: internal/handlers/chat/codex_enabled_models_test.go::TestGetBestConnection_CodexNoAccountHasModel
#[test]
fn codex_selection_reports_when_no_account_enables_model() {
    let f = fixture();
    f.insert_conn(
        "codex",
        "conn-a",
        1,
        &json!({"apiKey":"a","providerSpecificData":{"enabledModels":["gpt-6-astra"]}}).to_string(),
    );
    let error = f
        .state
        .get_best_connection("codex", "", &[], "gpt-6-luna", &SelectCtx::default())
        .expect_err("missing model should be refused");
    assert!(error.to_string().contains("gpt-6-luna"));
}

// go: internal/handlers/chat/antigravity_token_test.go::TestResolveProviderAuthToken_AccessTokenOnlyProviders
#[test]
fn access_token_only_providers_ignore_stale_api_key_copy() {
    for provider in ["antigravity", "gemini-cli"] {
        assert_eq!(
            resolve_provider_auth_token(provider, "stale-copy", "fresh-token", None),
            "fresh-token"
        );
        assert_eq!(
            resolve_provider_auth_token(provider, "only-key", "", None),
            "only-key"
        );
    }
}
