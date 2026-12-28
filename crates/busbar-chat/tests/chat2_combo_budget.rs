mod common;

use common::fixture;
use busbar_chat::resolution::resolve_model;

// go: internal/handlers/chat/combo_budget_test.go::TestSingleModelFromComboResolvesRegistryProvider
#[test]
fn combo_member_resolves_registry_provider_to_unprefixed_model() {
    let f = fixture();
    f.combo("registry-member", &["deepseek/deepseek-chat"], "fallback");
    let target = resolve_model(&f.state, "deepseek/deepseek-chat").expect("registry model");
    assert_eq!(
        (target.provider.as_str(), target.model.as_str()),
        ("deepseek", "deepseek-chat")
    );
    assert!(target.combo_models.is_empty());
}

// go: internal/handlers/chat/combo_budget_test.go::TestSingleModelFromComboNestedComboName
#[test]
fn nested_combo_member_resolves_to_first_concrete_model() {
    let f = fixture();
    f.combo("inner", &["deepseek/deepseek-chat"], "fallback");
    f.combo("outer", &["inner"], "fallback");
    let target = resolve_model(&f.state, "outer").expect("nested combo");
    assert_eq!(
        (target.provider.as_str(), target.model.as_str()),
        ("deepseek", "deepseek-chat")
    );
    assert_eq!(target.combo_models, ["deepseek/deepseek-chat"]);
}

// go: internal/handlers/chat/combo_budget_test.go::TestSingleModelFromComboSplitsUnknownProvider
#[test]
fn unknown_provider_combo_member_keeps_provider_model_split() {
    let f = fixture();
    let target =
        resolve_model(&f.state, "no-such-provider/no-such-model").expect("literal provider model");
    assert_eq!(
        (target.provider.as_str(), target.model.as_str()),
        ("no-such-provider", "no-such-model")
    );
}

// go: internal/handlers/chat/combo_budget_test.go::TestSingleModelFromComboFallsBackToComboInfo
#[test]
fn direct_combo_info_resolves_to_plain_model_target() {
    let f = fixture();
    let target = resolve_model(&f.state, "deepseek/deepseek-chat").expect("plain target");
    assert_eq!(
        (target.provider.as_str(), target.model.as_str()),
        ("deepseek", "deepseek-chat")
    );
    assert!(target.combo_models.is_empty());
    assert!(target.strategy.is_empty());
}
