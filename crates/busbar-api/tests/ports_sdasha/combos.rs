use axum::http::StatusCode;
use serde_json::{Value, json};

use crate::support::*;

async fn post(state: &busbar_api::ApiState, path: &str, body: Value) -> (StatusCode, Value) {
    call(state, "POST", path, Some(&body.to_string())).await
}

async fn put(state: &busbar_api::ApiState, path: &str, body: Value) -> (StatusCode, Value) {
    call(state, "PUT", path, Some(&body.to_string())).await
}

async fn create_rule_combo(state: &busbar_api::ApiState, id: &str, pattern: &str) {
    let (status, body) = post(
        state,
        "/api/combos",
        json!({"id":id,"name":id,"models":[],"matchRules":[{"pattern":pattern,"mode":"glob"}]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create combo: {body}");
}

async fn create_plain_combo(state: &busbar_api::ApiState, id: &str, models: Value) {
    let (status, body) = post(state, "/api/combos", json!({"id":id,"name":id,"models":models})).await;
    assert_eq!(status, StatusCode::OK, "create combo: {body}");
}

// go: internal/handlers/dashboard/combos_test.go::TestAutoFreeComboExcludesNonChatFreeModels
#[tokio::test]
async fn auto_free_combo_excludes_non_chat_free_models() {
    let (_file, state) = state();
    seed_plain_connection(&state, "openrouter");
    let (status, body) = post(&state, "/api/combos/auto-free", Value::Null).await;
    assert_eq!(status, StatusCode::CONFLICT, "embedding-only free models: {body}");

    seed_plain_connection(&state, "bazaarlink");
    let (status, body) = post(&state, "/api/combos/auto-free", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(combo_members(&state, "auto-free-tier"), ["bzl/auto:free"]);
}

// go: internal/handlers/dashboard/combos_test.go::TestIsFreeTierModel
#[test]
fn is_free_tier_model_reads_the_free_suffix() {
    for (model, want) in [
        ("deepseek-v4.1-flash:free", true),
        ("kilo-auto/free", true),
        ("mimo-v2.5-free", true),
        ("claude-opus-4.7", false),
        ("free-tier-proxy", false),
        ("", false),
    ] {
        assert_eq!(busbar_providers::models::is_free_tier_model(model), want, "{model:?}");
    }
}

// go: internal/handlers/dashboard/combos_fallback_codes_test.go::TestComboFallbackCodesAPI
#[tokio::test]
async fn combo_fallback_codes_api_create_update_clear_and_refuse() {
    let (_file, state) = state();
    let (status, body) = post(
        &state,
        "/api/combos",
        json!({"id":"c-fb-api","name":"c-fb-api","models":["openai/gpt-4o"],"strategy":"fallback","fallbackStatusCodes":[400,429]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create with codes: {body}");
    assert_eq!(state.repo.combo_fallback_status_codes_by_name("c-fb-api").unwrap(), "[400,429]");

    let (status, body) = put(&state, "/api/combos/c-fb-api", json!({"name":"c-fb-api"})).await;
    assert_eq!(status, StatusCode::OK, "update without field: {body}");
    assert_eq!(state.repo.combo_fallback_status_codes_by_name("c-fb-api").unwrap(), "[400,429]");

    let (status, body) = put(&state, "/api/combos/c-fb-api", json!({"name":"c-fb-api","fallbackStatusCodes":[]})).await;
    assert_eq!(status, StatusCode::OK, "update with empty list: {body}");
    assert_eq!(state.repo.combo_fallback_status_codes_by_name("c-fb-api").unwrap(), "");

    let (status, body) = post(
        &state,
        "/api/combos",
        json!({"id":"c-fb-bad","name":"c-fb-bad","models":["openai/gpt-4o"],"strategy":"fallback","fallbackStatusCodes":[99]}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "code 99: {body}");
    assert!(state.repo.get_combo_by_id("c-fb-bad").unwrap().is_none(), "combo with invalid code was written");
}

// go: internal/handlers/dashboard/combos_smart_test.go::TestCreateComboWithRulesMaterializesMembers
#[tokio::test]
async fn create_combo_with_rules_materializes_members() {
    let (_file, state) = state();
    seed_smart_node(&state, "node-kenari", "kenari", "deepseek-v4");
    create_rule_combo(&state, "ds-all", "kenari/deepseek*").await;

    assert!(combo_members(&state, "ds-all").contains(&"kenari/deepseek-v4".into()));
    let stored = state.repo.get_combo_rules("ds-all").unwrap();
    let rules = busbar_db::repo::parse_combo_rules(&stored).unwrap();
    assert_eq!(rules.len(), 1);
    assert!(rules[0].resolved.contains(&"kenari/deepseek-v4".into()), "{:?}", rules[0].resolved);
}

// go: internal/handlers/dashboard/combos_smart_test.go::TestSaveCustomModelAddsToCombo
#[tokio::test]
async fn save_custom_model_adds_to_rule_combo() {
    let (_file, state) = state();
    seed_smart_node(&state, "node-kenari", "kenari", "placeholder");
    create_rule_combo(&state, "ds-all", "kenari/deepseek*").await;
    assert!(combo_members(&state, "ds-all").is_empty());

    let (status, body) = post(&state, "/api/models/custom", json!({"providerAlias":"kenari","id":"deepseek-v4","type":"llm"})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(combo_members(&state, "ds-all").contains(&"kenari/deepseek-v4".into()));
}

// go: internal/handlers/dashboard/combos_smart_test.go::TestBulkImportAddsToCombo
#[tokio::test]
async fn bulk_import_adds_to_rule_combo() {
    let (_file, state) = state();
    seed_smart_node(&state, "node-kenari", "kenari", "placeholder");
    create_rule_combo(&state, "ds-all", "kenari/deepseek*").await;

    let (status, body) = post(
        &state,
        "/api/models/custom",
        json!({"providerAlias":"kenari","models":[{"id":"deepseek-v4"},{"id":"deepseek-v4-flash"}]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let members = combo_members(&state, "ds-all");
    for want in ["kenari/deepseek-v4", "kenari/deepseek-v4-flash"] {
        assert!(members.contains(&want.into()), "{members:?} lacks {want}");
    }
}

// go: internal/handlers/dashboard/combos_smart_test.go::TestBulkDeleteRemovesFromCombo
#[tokio::test]
async fn bulk_delete_removes_from_rule_combo() {
    let (_file, state) = state();
    seed_smart_node(&state, "node-kenari", "kenari", "deepseek-v4");
    create_rule_combo(&state, "ds-all", "kenari/deepseek*").await;
    assert_eq!(combo_members(&state, "ds-all").len(), 1);

    let (status, body) = call(&state, "DELETE", "/api/providers/kenari/models", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!combo_members(&state, "ds-all").contains(&"kenari/deepseek-v4".into()));
}

// go: internal/handlers/dashboard/combos_smart_test.go::TestDeleteCustomModelRemovesFromCombo
#[tokio::test]
async fn delete_custom_model_removes_from_rule_combo() {
    let (_file, state) = state();
    seed_smart_node(&state, "node-kenari", "kenari", "deepseek-v4");
    create_rule_combo(&state, "ds-all", "kenari/deepseek*").await;

    let (status, body) = call(&state, "DELETE", "/api/models/custom/kenari|deepseek-v4|llm", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!combo_members(&state, "ds-all").contains(&"kenari/deepseek-v4".into()));
}

// go: internal/handlers/dashboard/combos_smart_test.go::TestDisableModelRemovesFromComboAndReEnableRestoresIt
#[tokio::test]
async fn disable_model_prunes_rule_combo_and_reenable_restores_it() {
    let (_file, state) = state();
    seed_smart_node(&state, "node-kenari", "kenari", "deepseek-v4");
    create_rule_combo(&state, "ds-all", "kenari/deepseek*").await;

    let (status, body) = put(&state, "/api/models/disabled/kenari", json!({"disabledModels":["deepseek-v4"]})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!combo_members(&state, "ds-all").contains(&"kenari/deepseek-v4".into()));

    let (status, body) = put(&state, "/api/models/disabled/kenari", json!({"disabledModels":[]})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(combo_members(&state, "ds-all").contains(&"kenari/deepseek-v4".into()));
}

// go: internal/handlers/dashboard/combos_smart_test.go::TestUpdateComboReplacesRules
#[tokio::test]
async fn update_combo_replaces_rules() {
    let (_file, state) = state();
    seed_smart_node(&state, "node-kenari", "kenari", "deepseek-v4");
    seed_smart_node(&state, "node-other", "other", "glm-5");
    create_rule_combo(&state, "mixed", "kenari/*").await;
    let members = combo_members(&state, "mixed");
    assert!(members.contains(&"kenari/deepseek-v4".into()) && !members.contains(&"other/glm-5".into()), "{members:?}");

    let (status, body) = put(&state, "/api/combos/mixed", json!({"matchRules":[{"pattern":"other/*","mode":"glob"}]})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let members = combo_members(&state, "mixed");
    assert!(!members.contains(&"kenari/deepseek-v4".into()), "old rule's model still there: {members:?}");
    assert!(members.contains(&"other/glm-5".into()), "{members:?}");
}

// go: internal/handlers/dashboard/combos_smart_test.go::TestReconcileEndpointPicksUpUnannouncedModel
#[tokio::test]
async fn reconcile_endpoint_picks_up_unannounced_model() {
    let (_file, state) = state();
    seed_smart_node(&state, "node-kenari", "kenari", "placeholder");
    create_rule_combo(&state, "ds-all", "kenari/deepseek*").await;

    exec(
        &state,
        "INSERT INTO kv (scope, key, value) VALUES ('customModels', 'kenari|deepseek-v4|llm', ?)",
        &[&r#"{"providerAlias":"kenari","id":"deepseek-v4","type":"llm"}"#],
    );
    let (status, res) = post(&state, "/api/combos/reconcile", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{res}");
    assert_eq!(res["reconciled"], 1, "{res}");
    assert!(combo_members(&state, "ds-all").contains(&"kenari/deepseek-v4".into()));
}

// go: internal/handlers/dashboard/combos_sync_test.go::TestDeleteCustomModelPrunesPlainCombos
#[tokio::test]
async fn delete_custom_model_prunes_plain_and_weighted_combos() {
    let (_file, state) = state();
    seed_smart_node(&state, "node-kenari", "kenari", "deepseek-v4");
    seed_smart_node(&state, "node-other", "other", "deepseek-v4");
    create_plain_combo(&state, "plain-c", json!(["kenari/deepseek-v4", "other/deepseek-v4", "ag/claude-sonnet-4-6"])).await;
    exec(
        &state,
        r#"INSERT INTO combos (id, name, kind, models, createdAt, updatedAt) VALUES ('weighted-c', 'weighted-c', 'fallback', '[{"model":"kenari/deepseek-v4","weight":3},{"model":"ag/claude-sonnet-4-6","weight":2}]', '2026-01-01', '2026-01-01')"#,
        &[],
    );

    let (status, body) = call(&state, "DELETE", "/api/models/custom/kenari|deepseek-v4|llm", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(combo_members(&state, "plain-c"), ["other/deepseek-v4", "ag/claude-sonnet-4-6"]);
    assert_eq!(combo_models_raw(&state, "weighted-c"), r#"[{"model":"ag/claude-sonnet-4-6","weight":2}]"#);
}

// go: internal/handlers/dashboard/combos_sync_test.go::TestDeleteProviderModelsPrunesPlainCombos
#[tokio::test]
async fn delete_provider_models_prunes_plain_combos() {
    let (_file, state) = state();
    seed_smart_node(&state, "node-kenari", "kenari", "deepseek-v4");
    exec(
        &state,
        r#"INSERT INTO kv (scope, key, value) VALUES ('customModels', 'kenari|deepseek-v4-flash|llm', '{"providerAlias":"kenari","id":"deepseek-v4-flash","type":"llm"}')"#,
        &[],
    );
    create_plain_combo(&state, "plain-bulk", json!(["kenari/deepseek-v4", "kenari/deepseek-v4-flash", "openai/deepseek-v4"])).await;

    let (status, body) = call(&state, "DELETE", "/api/providers/kenari/models", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(combo_members(&state, "plain-bulk"), ["openai/deepseek-v4"]);
}

// go: internal/handlers/dashboard/combos_sync_test.go::TestDeleteProviderNodePrunesPlainCombosViaAPI
#[tokio::test]
async fn delete_provider_node_prunes_plain_combos() {
    let (_file, state) = state();
    seed_smart_node(&state, "node-kenari", "kenari", "deepseek-v4");
    create_plain_combo(&state, "plain-node", json!(["kenari/deepseek-v4", "node-kenari/other-model", "ag/claude-sonnet-4-6"])).await;

    let (status, body) = call(&state, "DELETE", "/api/provider-nodes/node-kenari", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(combo_members(&state, "plain-node"), ["ag/claude-sonnet-4-6"]);
}

// go: internal/handlers/dashboard/combos_sync_test.go::TestDeleteConnectionPrunesCombosOnlyWhenLastRemoved
#[tokio::test]
async fn delete_connection_prunes_combos_only_when_last_removed() {
    let (_file, state) = state();
    for (id, provider) in [
        ("conn-oai-1", "openai"),
        ("conn-oai-2", "openai"),
        ("conn-ds-1", "deepseek"),
        ("conn-oc-1", "opencode"),
    ] {
        exec(
            &state,
            "INSERT INTO providerConnections (id, provider, authType, isActive, data, createdAt, updatedAt) VALUES (?, ?, 'apikey', 1, '{}', '2026-01-01', '2026-01-01')",
            &[&id, &provider],
        );
    }
    create_plain_combo(&state, "plain-conn", json!(["openai/gpt-4o", "deepseek/deepseek-chat", "opencode/gpt-5", "ag/claude-sonnet-4-6"])).await;
    exec(
        &state,
        r#"INSERT INTO combos (id, name, kind, models, createdAt, updatedAt) VALUES ('weighted-conn', 'weighted-conn', 'fallback', '[{"model":"openai/gpt-4o","weight":3},{"model":"opencode/gpt-5","weight":1}]', '2026-01-01', '2026-01-01')"#,
        &[],
    );

    async fn delete_conn(state: &busbar_api::ApiState, id: &str) {
        let (status, body) = call(state, "DELETE", &format!("/api/connections/{id}"), None).await;
        assert_eq!(status, StatusCode::OK, "DELETE {id}: {body}");
    }

    delete_conn(&state, "conn-oai-1").await;
    assert_eq!(
        combo_members(&state, "plain-conn"),
        ["openai/gpt-4o", "deepseek/deepseek-chat", "opencode/gpt-5", "ag/claude-sonnet-4-6"]
    );

    delete_conn(&state, "conn-oai-2").await;
    delete_conn(&state, "conn-ds-1").await;
    delete_conn(&state, "conn-oc-1").await;
    assert_eq!(combo_members(&state, "plain-conn"), ["opencode/gpt-5", "ag/claude-sonnet-4-6"]);
    assert_eq!(combo_models_raw(&state, "weighted-conn"), r#"[{"model":"opencode/gpt-5","weight":1}]"#);
}
