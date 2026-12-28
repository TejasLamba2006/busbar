use busbar_providers::{caps, models};

// go: internal/providers/capabilities_grok47_test.go::TestGrok47ContextWindow
#[test]
fn go_grok47_context_window() {
    for provider in ["xai", "grok-cli", "opencode-go", "tokenharbor"] {
        assert_eq!(
            caps::get_capabilities_for_model(provider, "grok-4.7").context_window,
            500_000,
            "{provider}"
        );
    }
    for model in ["grok-4.7", "grok-4.7-build-fast"] {
        assert_eq!(
            caps::get_capabilities_for_model("grok-cli", model).context_window,
            500_000,
            "{model}"
        );
    }
}

// go: internal/providers/capabilities_grok47_test.go::TestGrok47FeatureSet
#[test]
fn go_grok47_feature_set() {
    let caps = caps::get_capabilities_for_model("grok-cli", "grok-4.7");
    assert!(caps.vision && caps.reasoning && caps.search && caps.tools);
    assert_eq!(caps.thinking_format, "openai");
    assert_eq!(caps.max_output, 500_000);
}

// go: internal/providers/capabilities_grok47_test.go::TestGrok47TokenLimits
#[test]
fn go_grok47_token_limits() {
    assert_eq!(caps::get_model_token_limits("grok-4.7"), (500_000, 500_000));
    assert_ne!(caps::get_model_token_limits("grok-4").0, 500_000);
}

// go: internal/providers/capabilities_grok47_test.go::TestGrok47InStaticLists
#[test]
fn go_grok47_in_static_lists() {
    for provider in ["xai", "grok-cli"] {
        assert!(
            models::provider_models_for(provider)
                .unwrap()
                .iter()
                .any(|model| model == "grok-4.7")
        );
    }
}
