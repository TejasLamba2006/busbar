use busbar_providers::aliases::{self, ModelAliasResolution};

// go: internal/providers/aliases_test.go::TestResolveModelAlias_DeepSeekV4Pro
#[test]
fn resolve_model_alias_deepseek_v4_pro() {
    for (name, model, want, want_ok) in [
        (
            "max alias",
            "deepseek-v4-pro-max",
            ModelAliasResolution {
                model: "deepseek-v4-pro",
                thinking_type: "enabled",
                reasoning_effort: "max",
            },
            true,
        ),
        (
            "none alias",
            "deepseek-v4-pro-none",
            ModelAliasResolution {
                model: "deepseek-v4-pro",
                thinking_type: "disabled",
                reasoning_effort: "",
            },
            true,
        ),
        (
            "base model",
            "deepseek-v4-pro",
            ModelAliasResolution::default(),
            false,
        ),
        (
            "other model",
            "deepseek-v4-flash",
            ModelAliasResolution::default(),
            false,
        ),
        ("empty model", "", ModelAliasResolution::default(), false),
    ] {
        let got = aliases::resolve_model_alias(model);
        assert_eq!(got.is_some(), want_ok, "{name}");
        assert_eq!(got.unwrap_or_default(), want, "{name}");
    }
}
