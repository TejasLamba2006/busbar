use busbar_providers::models::provider_model_kind;

// go: internal/handlers/chat/capacity_adapter_alias_test.go::TestModelSatisfiesHardResolvesProviderAlias
#[test]
fn provider_alias_model_kind_resolves_to_canonical_provider() {
    assert_eq!(provider_model_kind("fish", "s2.1-pro-free"), Some("tts"));
    assert_eq!(provider_model_kind("fish-audio", "s2.1-pro-free"), Some("tts"));
}
