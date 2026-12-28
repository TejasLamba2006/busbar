//! Go `model_inventory_test.go`: the Models page's view of what `/v1/models` publishes.

use serde_json::{Value, json};

use crate::admin::test_support::test_state;

fn connect(state: &crate::ApiState, id: &str, provider: &str, data: Value) {
    state
        .repo
        .create_provider_connection(id, provider, "apikey", provider, Some(1), data.as_object().unwrap())
        .unwrap();
}

fn inventory(state: &crate::ApiState) -> Vec<Value> {
    serde_json::to_value(busbar_chat::model_list::model_inventory(&state.chat))
        .unwrap()
        .as_array()
        .unwrap()
        .clone()
}

fn provider<'a>(inventory: &'a [Value], key: &str) -> &'a Value {
    inventory
        .iter()
        .find(|provider| provider["provider"] == key)
        .unwrap_or_else(|| panic!("provider {key:?} missing from inventory: {inventory:?}"))
}

fn entry<'a>(provider: &'a Value, id: &str) -> Option<&'a Value> {
    provider["models"].as_array().unwrap().iter().find(|model| model["id"] == id)
}

// go: internal/handlers/chat/model_inventory_test.go::TestModelInventory_ReportsDisabledStateAndCustomRows
#[test]
fn inventory_reports_disabled_state_and_custom_rows() {
    let (_file, state) = test_state();
    connect(&state, "conn-ds", "deepseek", json!({"apiKey": "sk-test"}));
    // The provider page stores the list under the registry alias ("ds").
    state.repo.set_kv("disabledModels", "ds", r#"["deepseek-chat"]"#).unwrap();
    state
        .repo
        .set_kv(
            "customModels",
            "ds|house-model|llm",
            r#"{"providerAlias":"ds","id":"house-model","type":"llm","name":"House Model"}"#,
        )
        .unwrap();

    let inventory = inventory(&state);
    let ds = provider(&inventory, "ds");
    assert_eq!((ds["connected"].clone(), ds["active"].clone()), (json!(true), json!(true)));
    assert_eq!(entry(ds, "deepseek-chat").unwrap()["disabled"], true);
    assert_eq!(entry(ds, "deepseek-reasoner").unwrap()["disabled"], false);
    let custom = entry(ds, "house-model").unwrap();
    assert_eq!((custom["custom"].clone(), custom["name"].clone()), (json!(true), json!("House Model")));
}

// go: internal/handlers/chat/model_inventory_test.go::TestModelInventory_DisabledIDSurvivesAnAbsentCatalogEntry
#[test]
fn disabled_id_absent_from_the_catalog_stays_listed() {
    let (_file, state) = test_state();
    connect(&state, "conn-ds", "deepseek", json!({"apiKey": "sk-test"}));
    state.repo.set_kv("disabledModels", "ds", r#"["live-only-model"]"#).unwrap();

    let inventory = inventory(&state);
    let listed = entry(provider(&inventory, "ds"), "live-only-model").expect("listed so it can be switched back on");
    assert_eq!(listed["disabled"], true);
}

// go: internal/handlers/chat/model_inventory_test.go::TestModelInventory_IncludesCombos
#[test]
fn combos_are_a_first_group_and_web_combos_are_left_out() {
    let (_file, state) = test_state();
    for (name, kind, models) in [
        ("combo-on", None, r#"["ds/deepseek-chat"]"#),
        ("combo-off", Some("llm"), r#"["ds/deepseek-reasoner"]"#),
        ("combo-web", Some("webSearch"), "[]"),
    ] {
        state.repo.create_combo(name, name, kind, models, "", "").unwrap();
    }
    state.repo.set_kv("disabledModels", "combos", r#"["combo-off"]"#).unwrap();

    let inventory = inventory(&state);
    let group = provider(&inventory, "combos");
    assert_eq!((group["kind"].clone(), group["label"].clone()), (json!("combos"), json!("Combos")));
    assert_eq!(inventory[0]["provider"], "combos", "combos sort first like /v1/models");
    assert_eq!(entry(group, "combo-on").unwrap()["disabled"], false);
    assert_eq!(entry(group, "combo-off").unwrap()["disabled"], true);
    assert!(entry(group, "combo-web").is_none(), "webSearch combos live under /v1/models/web: {group:?}");
}

// go: internal/handlers/chat/model_inventory_test.go::TestModelInventory_PinnedEnabledModelsReplaceTheCatalog
#[test]
fn pinned_enabled_models_replace_the_catalog() {
    let (_file, state) = test_state();
    connect(
        &state,
        "conn-ds",
        "deepseek",
        json!({"apiKey": "sk-test", "providerSpecificData": {"enabledModels": ["deepseek-chat"]}}),
    );

    let inventory = inventory(&state);
    let models = provider(&inventory, "ds")["models"].as_array().unwrap();
    assert_eq!(models.len(), 1, "a pinned connection publishes only its pin: {models:?}");
    assert_eq!(models[0]["id"], "deepseek-chat");
}

// go: internal/handlers/chat/model_inventory_test.go::TestModelInventory_StorageAliasDiffersFromPublishedPrefix
#[test]
fn disabled_list_filed_under_the_published_prefix_is_found_under_the_storage_alias() {
    let (_file, state) = test_state();
    state
        .repo
        .create_provider_connection("conn-fb", "freebuff", "oauth", "Freebuff", Some(1), &serde_json::Map::new())
        .unwrap();
    // Filed under the published prefix rather than the storage alias "fb".
    state.repo.set_kv("disabledModels", "freebuff", r#"["fb-model"]"#).unwrap();

    let inventory = inventory(&state);
    let fb = provider(&inventory, "fb");
    assert_eq!(fb["id"], "freebuff");
    assert_eq!(entry(fb, "fb-model").unwrap()["disabled"], true);
}
