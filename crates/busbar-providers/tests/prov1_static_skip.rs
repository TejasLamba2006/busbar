use busbar_providers::caps;
use busbar_providers::custom_caps;

// go: internal/providers/capabilities_static_skip_test.go::TestSetCustomModelCapsRefusesStaticCatalogIDs
#[test]
fn set_custom_model_caps_refuses_static_catalog_ids() {
    for (provider, model, expected) in [
        ("opencode-zen", "mimo-v2.6-flash-free", false),
        ("ocz", "mimo-v2.6-flash-free", false),
        ("opencode-zen", "opencode-zen/mimo-v2.6-flash-free", false),
        ("opencode-zen", "zen-custom-model", true),
        ("node-nara", "mimo-v2.6-flash-free", true),
    ] {
        custom_caps::clear_custom_model_caps();
        custom_caps::set_custom_model_caps(
            provider,
            model,
            caps::Capabilities {
                context_window: 4096,
                max_output: 1024,
                ..caps::Capabilities::default()
            },
        );
        assert_eq!(
            custom_caps::get_custom_model_caps(provider, model).is_some(),
            expected,
            "{provider}/{model}"
        );
    }
    custom_caps::clear_custom_model_caps();
}

// go: internal/providers/capabilities_static_skip_test.go::TestStaticCatalogIDKeepsItsLimitsAfterAPublishAttempt
#[test]
fn static_catalog_id_keeps_limits_after_publish_attempt() {
    custom_caps::clear_custom_model_caps();
    let before = caps::get_capabilities_detail_for_model("opencode-zen", "mimo-v2.6-flash-free");
    assert_ne!(before.context_window, 4096);
    custom_caps::set_custom_model_caps(
        "opencode-zen",
        "mimo-v2.6-flash-free",
        caps::Capabilities {
            context_window: 4096,
            max_output: 1024,
            ..caps::Capabilities::default()
        },
    );
    let after = caps::get_capabilities_detail_for_model("opencode-zen", "mimo-v2.6-flash-free");
    assert_eq!(
        (after.context_window, after.max_output),
        (before.context_window, before.max_output)
    );
    custom_caps::clear_custom_model_caps();
}
