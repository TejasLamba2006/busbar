use busbar_providers::{caps, models};

// go: internal/providers/capabilities_opencode_acp_test.go::TestOpenCodeACPCapabilitiesResolveToPublishedWindows
#[test]
fn opencode_acp_capabilities_resolve_to_published_windows() {
    for (model, context, output) in [
        ("big-pickle", 200_000, 32_000),
        ("deepseek-v4.1-flash-free", 200_000, 32_000),
        ("flint-v1.1-free", 262_144, 262_144),
        ("hy4-flash-free", 1_048_576, 65_536),
        ("iceman-free", 262_144, 131_072),
        ("mimo-v2.6-flash-free", 200_000, 32_000),
        ("muse-ember-1.1-free", 1_048_576, 270_000),
        ("nemotron-3.5-lightning-free", 262_144, 262_144),
        ("nemotron-3.5-super-vl-free", 1_048_576, 131_072),
        ("seaglass-alpha-free", 1_048_576, 131_072),
        ("subq-savant-1.4-free", 4_194_304, 4_194_304),
        ("tidepool-alpha-free", 1_048_576, 131_072),
    ] {
        let detail = caps::get_capabilities_detail_for_model("opencode-acp", model);
        assert_eq!(
            (detail.context_window, detail.max_output),
            (context, output),
            "{model}"
        );
    }
}

// go: internal/providers/capabilities_opencode_acp_test.go::TestOpenCodeACPCatalogHasNoFloorWindows
#[test]
fn opencode_acp_catalog_has_no_floor_windows() {
    for model in models::provider_models_for("opencode-acp").unwrap() {
        let context = caps::get_capabilities_detail_for_model("opencode-acp", model).context_window;
        assert!(context > 128_000, "{model} context window {context}");
    }
}
