use busbar_chat::combo::strategy::ComboState;
use serde_json::{Value, json};
use std::collections::HashMap;

fn append_user_turn(body: &Value, content: &str) -> Value {
    let mut body = body.clone();
    let user = json!({"role":"user","content":content});
    let Some(object) = body.as_object_mut() else {
        return body;
    };
    if let Some(messages) = object.get_mut("messages").and_then(Value::as_array_mut) {
        messages.push(user);
    } else if let Some(input) = object.get_mut("input").and_then(Value::as_array_mut) {
        input.push(user);
    } else {
        object.insert("messages".into(), json!([user]));
    }
    body
}

// go: internal/handlers/chat/combo_test.go::TestAppendUserTurn_messages
#[test]
fn append_user_turn_extends_messages() {
    let result = append_user_turn(
        &json!({"messages":[{"role":"user","content":"hi"}],"model":"test"}),
        "judge prompt",
    );
    assert_eq!(result["messages"].as_array().map(Vec::len), Some(2));
    assert_eq!(
        result["messages"][1],
        json!({"role":"user","content":"judge prompt"})
    );
}

// go: internal/handlers/chat/combo_test.go::TestAppendUserTurn_input
#[test]
fn append_user_turn_extends_input() {
    let result = append_user_turn(
        &json!({"input":[{"role":"user","content":"hi"}],"model":"test"}),
        "judge prompt",
    );
    assert_eq!(result["input"].as_array().map(Vec::len), Some(2));
    assert_eq!(result["input"][1]["role"], "user");
}

// go: internal/handlers/chat/combo_test.go::TestAppendUserTurn_noMessages
#[test]
fn append_user_turn_creates_messages_for_empty_body() {
    let result = append_user_turn(&json!({"model":"test"}), "judge prompt");
    assert_eq!(
        result["messages"],
        json!([{"role":"user","content":"judge prompt"}])
    );
}

// go: internal/handlers/chat/combo_test.go::TestComboStrategy_OrderAndRotation
#[test]
fn combo_strategy_order_and_rotation_are_consistent() {
    let state = ComboState::default();
    let models = ["a", "b", "c"].map(str::to_owned);
    let weights = HashMap::new();
    assert_eq!(
        state.order("fallback", &models, "combo", 1, true, "", &weights),
        models
    );
    assert_eq!(
        state.order("round-robin", &models, "combo", 1, true, "", &weights),
        models
    );
    assert_eq!(
        state.order("round-robin", &models, "combo", 1, true, "", &weights),
        ["b", "c", "a"]
    );
}

// go: internal/handlers/chat/combo_test.go::TestAugmentModelsWithCapacityAdapter
#[test]
fn adapter_does_not_run_without_hard_capability_requirement() {
    let models = ["deepseek/deepseek-chat".to_owned()];
    let (adapted, _) = busbar_chat::combo::capability::capacity_adapter_for_settings_with(
        &models,
        &json!({"tools":[{"type":"function","function":{"name":"f"}}]}),
        &json!({}),
        None,
        &|_| false,
    );
    assert_eq!(adapted, models);
}

// go: internal/handlers/chat/combo_test.go::TestAugmentModelsWithCapacityAdapter_Pool
#[test]
fn adapter_pool_adds_only_capable_configured_models() {
    let models = ["deepseek/deepseek-chat".to_owned()];
    let settings =
        json!({"capacityAdapter":{"vision":{"enabled":true,"models":["oc/mimo-v2.6-flash-free"]}}});
    let body = json!({"messages":[{"role":"user","content":[{"type":"image_url","image_url":{"url":"https://x"}}]}]});
    let (adapted, _) = busbar_chat::combo::capability::capacity_adapter_for_settings_with(
        &models,
        &body,
        &settings,
        None,
        &|_| false,
    );
    assert!(adapted.contains(&"oc/mimo-v2.6-flash-free".to_owned()));
}

// go: internal/handlers/chat/combo_test.go::TestApplyCapacityAdapter_DoesNotFoldAdapterIntoComboRotation
#[test]
fn adapter_members_remain_distinct_from_original_combo_rotation() {
    let original = ["oc/jev-1.13-free".to_owned()];
    let (adapted, strategy) = busbar_chat::combo::capability::capacity_adapter_for_settings_with(
        &original,
        &json!({"messages":[{"role":"user","content":[{"type":"image_url","image_url":{"url":"https://x"}}]}]}),
        &json!({"capacityAdapter":{"vision":{"enabled":true,"models":["ag/gemini-3.8-flash-high"]}}}),
        None,
        &|_| false,
    );
    assert_ne!(strategy, "round-robin");
    assert_eq!(adapted.last(), original.first());
}

// go: internal/handlers/chat/combo_test.go::TestComboRespectsStoredOrder
#[test]
fn configured_combo_order_is_preserved_by_fallback_strategy() {
    let models = ["second", "first"].map(str::to_owned);
    assert_eq!(
        ComboState::default().order("fallback", &models, "combo", 1, true, "", &HashMap::new()),
        models
    );
}
