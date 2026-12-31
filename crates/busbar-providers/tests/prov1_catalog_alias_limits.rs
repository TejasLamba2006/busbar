use busbar_providers::{caps, catalog, models};

// go: internal/providers/capabilities_upstream_test.go::TestTokenHarborFreeTierSeeds
#[test]
fn token_harbor_free_tier_seeds() {
    let seeds = models::provider_models_for("tokenharbor").unwrap();
    let free = [
        "mimo-v2.6-flash:free",
        "mimo-v2.5:free",
        "qwen3.8-flash:free",
        "deepseek-v4.1-flash:free",
        "deepseek-v4-flash:free",
    ];
    for id in free.into_iter().chain([
        "claude-opus-5.5",
        "claude-sonnet-5",
        "gpt-6-astra",
        "gpt-6-sol",
        "grok-4.7",
    ]) {
        assert!(seeds.iter().any(|seed| seed == id), "missing {id}");
    }
    let unique = seeds.iter().collect::<std::collections::BTreeSet<_>>();
    assert_eq!(unique.len(), seeds.len(), "duplicate seed IDs");
    for id in free {
        assert_ne!(caps::get_model_token_limits(id), (128_000, 4096), "{id}");
    }
}

// go: internal/providers/capabilities_upstream_test.go::TestTokenHarborFreeSuffixKeepsCapabilities
#[test]
fn token_harbor_free_suffix_keeps_capabilities() {
    for (suffixed, bare) in [
        ("deepseek-v4.1-flash:free", "deepseek-v4.1-flash"),
        ("deepseek-v4-flash:free", "deepseek-v4-flash"),
        ("qwen3.8-flash:free", "qwen3.8-flash"),
        ("mimo-v2.6-flash:free", "mimo-v2.6-flash"),
        ("mimo-v2.5:free", "mimo-v2.5"),
    ] {
        let with = caps::get_capabilities_for_model("tokenharbor", suffixed);
        let without = caps::get_capabilities_for_model("tokenharbor", bare);
        assert_eq!(
            (with.vision, with.reasoning, with.thinking_format.as_str()),
            (
                without.vision,
                without.reasoning,
                without.thinking_format.as_str()
            ),
            "{suffixed}"
        );
    }
}

// go: internal/providers/capabilities_upstream_test.go::TestTokenHarborFreeDeepseekIsNotUnknown
#[test]
fn token_harbor_free_deepseek_is_not_unknown() {
    let got = caps::get_capabilities_for_model("tokenharbor", "deepseek-v4.1-flash:free");
    assert!(got.reasoning && got.vision);
    assert_eq!(got.thinking_format, "deepseek");
}

// go: internal/providers/catalog_alias_limits_test.go::TestCatalogProviderKeys_AliasAndCanonicalShareEntries
#[test]
fn go_catalog_provider_keys_alias_and_canonical_share_entries() {
    for provider in ["oc", "opencode"] {
        let keys = catalog::catalog_provider_keys(provider);
        for expected in ["oc", "opencode"] {
            assert!(
                keys.iter().any(|key| key == expected),
                "{provider} keys {keys:?} lack {expected}"
            );
        }
    }
}

// go: internal/providers/catalog_alias_limits_test.go::TestCatalogLimits_AliasResolvesToCanonicalProvider
#[test]
fn go_catalog_limits_alias_resolves_to_canonical_provider() {
    let before = caps::get_capabilities_detail_for_model("opencode", "deepseek-v4.1-flash-free");
    let alias = caps::get_capabilities_detail_for_model("oc", "deepseek-v4.1-flash-free");
    assert_eq!(
        (alias.context_window, alias.max_output),
        (before.context_window, before.max_output)
    );
}

#[test]
fn a_limit_the_provider_publishes_cuts_the_default_claude_limit() {
    use busbar_providers::{caps::default_claude_max_tokens, live_limits::register_live_provider_token_limits};
    let model = "a-model-of-my-own";
    assert_eq!(default_claude_max_tokens("limit-test", model), 64_000);
    for (published, expected) in [(16_000, 16_000), (0, 64_000), (128_000, 64_000)] {
        register_live_provider_token_limits("limit-test", [(model.to_owned(), (200_000, published))].into());
        assert_eq!(default_claude_max_tokens("limit-test", model), expected);
    }
}
