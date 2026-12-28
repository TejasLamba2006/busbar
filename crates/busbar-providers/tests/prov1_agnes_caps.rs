use busbar_providers::{caps, models};

// go: internal/providers/agnes_caps_test.go::TestGetCapabilitiesForModel_Agnes30
#[test]
fn agnes_30_capabilities() {
    for model in ["agnes-3.0-pro", "agnes-3.0-flash"] {
        let caps = caps::get_capabilities_for_model("agnes", model);
        assert!(caps.vision, "{model} vision");
        assert!(caps.reasoning, "{model} reasoning");
        assert!(caps.tools, "{model} tools");
        assert_eq!(caps.thinking_format, "openai", "{model} thinking format");
        assert_eq!(
            (caps.context_window, caps.max_output),
            (512_000, 65_536),
            "{model} limits"
        );
    }
}

// go: internal/providers/agnes_caps_test.go::TestGetCapabilitiesForModel_AgnesAliasResolvesSame
#[test]
fn agnes_alias_resolves_same_capabilities() {
    assert_eq!(
        caps::get_capabilities_for_model("agnes-ai", "agnes-3.0-pro"),
        caps::get_capabilities_for_model("agnes", "agnes-3.0-pro")
    );
}

// go: internal/providers/agnes_caps_test.go::TestGetCapabilitiesForModel_Agnes25KeepsDefaults
#[test]
fn agnes_25_keeps_default_capabilities() {
    for model in ["agnes-2.5-flash", "agnes-2.5-pro", "agnes-2.5-pro-beta"] {
        let caps = caps::get_capabilities_for_model("agnes", model);
        assert!(!caps.vision, "{model} must not inherit 3.0 vision");
        assert_eq!(
            (caps.context_window, caps.max_output),
            (0, 0),
            "{model} limits"
        );
    }
}

// go: internal/providers/agnes_caps_test.go::TestAgnesCatalogSeeds
#[test]
fn agnes_catalog_seeds() {
    let catalog = models::provider_models_for("agnes").expect("agnes catalog");
    for model in [
        "agnes-2.5-flash",
        "agnes-2.5-pro",
        "agnes-2.5-pro-beta",
        "agnes-3.0-flash",
        "agnes-3.0-pro",
    ] {
        assert!(
            catalog.iter().any(|candidate| candidate == model),
            "agnes missing {model}"
        );
    }
    assert!(!catalog.iter().any(|model| model == "agnes-30-pro"));
}
