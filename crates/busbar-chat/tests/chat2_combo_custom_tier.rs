use busbar_chat::combo::capability::reorder_for_request;
use serde_json::json;

// go: internal/handlers/chat/combo_custom_tier_test.go::TestReorderByCapabilities_CustomSeatKeepsItsPosition
#[test]
fn custom_capacity_seats_keep_operator_order() {
    // The last row is Go's "custom seat floats above a known text-only built-in".
    for (models, want) in [
        (
            vec!["bn/deepseek-v4-flash", "openai/gpt-4o"],
            vec!["bn/deepseek-v4-flash", "openai/gpt-4o"],
        ),
        (
            vec!["openai/gpt-4o", "bn/deepseek-v4-flash"],
            vec!["openai/gpt-4o", "bn/deepseek-v4-flash"],
        ),
        (
            vec!["deepseek/deepseek-chat", "bn/deepseek-v4-flash"],
            vec!["bn/deepseek-v4-flash", "deepseek/deepseek-chat"],
        ),
    ] {
        let input = models
            .iter()
            .map(|model| (*model).to_owned())
            .collect::<Vec<_>>();
        let (ordered, _) = busbar_chat::combo::capability::capacity_adapter_for_settings_with(
            &input,
            &json!({"messages":[{"role":"user","content":[{"type":"image_url","image_url":{"url":"https://x"}}]}],"tools":[{"type":"function","function":{"name":"tool"}}]}),
            &json!({"capacityAdapter":{"vision":{"enabled":false},"pdf":{"enabled":false},"audioInput":{"enabled":false},"videoInput":{"enabled":false}}}),
            None,
            &|entry| entry.starts_with("bn/"),
        );
        assert_eq!(&ordered[..input.len()], want.as_slice());
    }
    let registry = ["deepseek/deepseek-chat", "openai/gpt-4o"].map(str::to_owned);
    assert_eq!(
        reorder_for_request(
            &registry,
            &json!({"messages":[{"role":"user","content":[{"type":"image_url","image_url":{"url":"https://x"}}]}]}),
            &|_| false,
        ),
        ["openai/gpt-4o", "deepseek/deepseek-chat"]
    );
}

// go: internal/handlers/chat/combo_custom_tier_test.go::TestReorderByCapabilities_CustomNodeIDSpellingViaWrapper
#[test]
fn custom_node_id_seat_keeps_position_in_capability_reorder() {
    let models = [
        "openai-compatible-chat-bn/deepseek-v4-flash",
        "openai/gpt-4o",
    ]
    .map(str::to_owned);
    let (ordered, _) = busbar_chat::combo::capability::capacity_adapter_for_settings_with(
        &models,
        &json!({"messages":[{"role":"user","content":[{"type":"image_url","image_url":{"url":"https://x"}}]}],"tools":[{"type":"function","function":{"name":"tool"}}]}),
        &json!({}),
        None,
        &|entry| entry.starts_with("openai-compatible-chat-bn/"),
    );
    assert_eq!(&ordered[..models.len()], models.as_slice());
}

// go: internal/handlers/chat/combo_custom_tier_test.go::TestModelSatisfiesHardMapped_CustomCapsUnderNodeID
#[test]
fn declared_node_capabilities_satisfy_mapped_custom_seat() {
    let models = ["bn/some-custom-model".to_owned()];
    let (adapted, _) = busbar_chat::combo::capability::capacity_adapter_for_settings_with(
        &models,
        &json!({"messages":[{"role":"user","content":[{"type":"image_url","image_url":{"url":"https://x"}}]}]}),
        &json!({"capacityAdapter":{"vision":{"enabled":false}}}),
        None,
        &|entry| entry.starts_with("bn/"),
    );
    assert_eq!(adapted, models);
}
