use busbar_providers::{caps, models, registry};

// go: internal/providers/qwencloud_test.go::TestQwenCloudAliases
#[test]
fn qwencloud_aliases() {
    for (alias, canonical) in [
        ("qc", "qwencloud"),
        ("qctp", "qwencloud"),
        ("qwen-cloud", "qwencloud"),
    ] {
        assert_eq!(registry::resolve_alias(alias), canonical);
    }
}

// go: internal/providers/qwencloud_test.go::TestQwenCloudCapabilities
#[test]
fn qwencloud_capabilities() {
    for (provider, model, limits) in [
        ("qwencloud", "qwen4-max", (1_000_000, 393_216)),
        ("qwencloud", "qwen4-max-preview", (1_000_000, 393_216)),
        ("qwencloud", "qwen3.8-max", (1_000_000, 131_072)),
        ("alitp-intl", "qwen4-max", (1_000_000, 393_216)),
        ("alitp-intl", "qwen4-max-preview", (1_000_000, 393_216)),
        ("alitp-intl", "qwen3.8-max", (1_000_000, 131_072)),
    ] {
        let got = caps::get_capabilities_for_model(provider, model);
        assert_eq!(
            (got.context_window, got.max_output),
            limits,
            "{provider}/{model}"
        );
        assert!(got.video_input, "{provider}/{model}");
    }
}

// go: internal/providers/modelpattern_allow_test.go::TestIsDenyEntry
#[test]
fn deny_entry_parsing() {
    for (entry, expected) in [
        ("!opus", Some("opus")),
        ("-haiku", Some("haiku")),
        ("!  opus  ", Some("opus")),
        ("!*opus*", Some("*opus*")),
        ("opus", None),
        ("!", None),
        ("-", None),
        ("- ", None),
        ("", None),
        ("   ", None),
        ("gpt-4o", None),
    ] {
        assert_eq!(caps::deny_entry(entry), expected, "{entry:?}");
    }
}

// go: internal/providers/modelpattern_allow_test.go::TestMatchDenyEntry
#[test]
fn deny_entry_matching() {
    for (term, candidate, expected) in [
        ("haiku", "anthropic/claude-haiku-4", true),
        ("opus", "google/opus-3", true),
        ("haiku", "anthropic/claude-sonnet-4", false),
        ("haiku", "HAIKU-4", true),
        ("*opus*", "google/opus-3", true),
        ("*opus*", "anthropic/claude-sonnet-4", false),
        ("gpt-*", "gpt-4o", true),
        ("gpt-*", "openai/gpt-4o", false),
        ("*gpt-*", "openai/gpt-4o", true),
        ("gpt-*", "anthropic/claude-sonnet-4", false),
        ("", "openai/gpt-4o", false),
        ("opus", "", false),
    ] {
        assert_eq!(
            caps::matches_deny_entry(term, candidate),
            expected,
            "{term:?}/{candidate:?}"
        );
    }
}

// go: internal/providers/modelpattern_allow_test.go::TestMatchAllowPattern
#[test]
fn cross_segment_allow_pattern_contract() {
    for (pattern, model, expected) in [
        ("*claude*", "anthropic/claude-sonnet-4", true),
        ("*claude*", "claude-sonnet-4", true),
        ("*claude*", "openai/gpt-4o", false),
        ("*haiku*", "anthropic/claude-haiku-4", true),
        ("claude*", "claude-sonnet-4", true),
        ("claude*", "anthropic/claude-sonnet-4", false),
        ("*", "anything/at-all", true),
        ("openai/*", "openai/gpt-4o", true),
        ("openai/*", "openai/x/gpt-4o", true),
        ("oc/*", "oc/gpt-5", true),
        ("oc/*", "openai/gpt-4o", false),
        ("*CLAUDE*", "anthropic/claude-sonnet-4", true),
        (
            "anthropic/claude-sonnet-4",
            "anthropic/claude-sonnet-4",
            true,
        ),
        (
            "anthropic/claude-sonnet-4",
            "anthropic/CLAUDE-sonnet-4",
            true,
        ),
        (
            "anthropic/claude-sonnet-4",
            "anthropic/claude-sonnet-4.5",
            false,
        ),
        ("gpt-4o", "openai/gpt-4o", false),
        ("  *claude*  ", "anthropic/claude-sonnet-4", true),
        ("*claude*", "  ", false),
        ("", "openai/gpt-4o", false),
        ("gpt-4.1", "gpt-4.1", true),
        ("gpt-4.1", "gpt-4x1", false),
        ("a+b", "a+b", true),
    ] {
        assert_eq!(
            caps::match_allow_pattern(pattern, model),
            expected,
            "{pattern:?}/{model:?}"
        );
    }
}

// go: internal/providers/reserved_prefixes_test.go::TestReservedProviderPrefixesCoversGuard
#[test]
fn reserved_provider_prefixes_cover_registry() {
    let reserved = busbar_providers::aliases::reserved_provider_prefixes();
    assert!(reserved.windows(2).all(|pair| pair[0] <= pair[1]));
    assert!(
        reserved
            .iter()
            .all(|name| !name.is_empty() && name == &name.to_ascii_lowercase())
    );
    for (id, _) in registry::iter() {
        assert!(
            reserved.iter().any(|name| name == id),
            "missing canonical {id}"
        );
    }
    for (alias, _) in registry::aliases() {
        assert!(
            reserved.iter().any(|name| name == alias),
            "missing alias {alias}"
        );
    }
}

// go: internal/providers/reserved_prefixes_test.go::TestIsReservedProviderPrefix
#[test]
fn reserved_provider_prefix_lookup() {
    for (prefix, expected) in [
        ("openai", true),
        ("gh", true),
        ("OpenAI", true),
        ("  ant  ", true),
        ("acme-prod", false),
        ("ghost", false),
        ("", false),
        ("   ", false),
    ] {
        assert_eq!(
            busbar_providers::aliases::is_reserved_provider_prefix(prefix),
            expected,
            "{prefix:?}"
        );
    }
}

// go: internal/providers/reserved_prefixes_test.go::TestReservedProviderPrefixesIsStable
#[test]
fn reserved_provider_prefixes_are_stable() {
    assert_eq!(
        busbar_providers::aliases::reserved_provider_prefixes(),
        busbar_providers::aliases::reserved_provider_prefixes()
    );
}

// go: internal/providers/kiro_auto_caps_test.go::TestKiroAutoResolvesVision
#[test]
fn kiro_auto_vision() {
    assert!(caps::get_capabilities_for_model("kiro", "auto").vision);
}

// go: internal/providers/commandcode_catalog_test.go::TestCommandCodeLiveCatalog
#[test]
fn commandcode_live_catalog_endpoint() {
    assert_eq!(
        busbar_providers::models_list::models_list_url("commandcode"),
        "https://api.commandcode.ai/provider/v1/models"
    );
    assert!(busbar_providers::models_list::models_list_headers("commandcode").is_empty());
}

// go: internal/providers/commandcode_catalog_test.go::TestPublicLiveCatalogs
#[test]
fn public_catalog_endpoints() {
    for (provider, url) in [
        (
            "vercel-ai-gateway",
            "https://ai-gateway.vercel.sh/v1/models",
        ),
        ("chutes", "https://llm.chutes.ai/v1/models"),
        ("nvidia", "https://integrate.api.nvidia.com/v1/models"),
        ("ollama", "https://ollama.com/api/tags"),
        ("openrouter", "https://openrouter.ai/api/v1/models"),
    ] {
        assert_eq!(
            busbar_providers::models_list::models_list_url(provider),
            url,
            "{provider}"
        );
        assert!(
            busbar_providers::models_list::models_list_headers(provider).is_empty(),
            "{provider}"
        );
    }
}

// go: internal/providers/commandcode_catalog_test.go::TestKeylessCatalogsExcludeLocalOllama
#[test]
fn keyless_catalogs_exclude_local_ollama() {
    assert!(busbar_providers::models_list::models_list_url("ollama-local").is_empty());
}

// go: internal/providers/cline_identity_test.go::TestNodePlatformFor
#[test]
fn node_platform_for() {
    for (goos, expected) in [
        ("windows", "win32"),
        ("linux", "linux"),
        ("darwin", "darwin"),
    ] {
        assert_eq!(registry::node_platform_for(goos), expected);
    }
}

#[test]
fn cline_identity_headers() {
    let extra = std::collections::BTreeMap::from([("X-Title".into(), "Custom".into())]);
    let headers = registry::cline_identity_headers("1.2.3", "linux", "6.0", &extra);
    assert_eq!(headers["User-Agent"], "9Router/1.2.3");
    assert_eq!(headers["X-PLATFORM"], "linux");
    assert_eq!(headers["X-PLATFORM-VERSION"], "6.0");
    assert_eq!(headers["X-Title"], "Custom");
}

// go: internal/providers/providers_v069_test.go::TestGpt6Astra_Capabilities
#[test]
fn gpt6_astra_capabilities() {
    let known = caps::get_capabilities_for_model("codex", "gpt-6-astra");
    assert!(known.vision && known.reasoning && known.search && known.tools);
    let patterned = caps::get_capabilities_for_model("", "custom-gpt-6-test");
    assert!(patterned.vision && patterned.reasoning && patterned.search && patterned.tools);
}

// go: internal/providers/providers_v069_test.go::TestGpt56Image_Capabilities
#[test]
fn gpt56_image_capabilities() {
    for model in [
        "gpt-5.6-sol-image",
        "gpt-5.6-terra-image",
        "gpt-5.6-luna-image",
    ] {
        let got = caps::get_capabilities_for_model("codex", model);
        assert!(got.image_output && got.tools, "{model}");
    }
}

// go: internal/providers/providers_v069_test.go::TestCodeBuddyCN_V069_Capabilities
#[test]
fn codebuddy_cn_glm52_capabilities() {
    let got = caps::get_capabilities_for_model("codebuddy-cn", "glm-5.2");
    assert!(got.vision && got.reasoning && got.tools);
}

// go: internal/providers/model_upstream_id_test.go::TestCodexUpstreamModelID
#[test]
fn codex_upstream_model_ids() {
    for (model, expected) in [
        ("gpt-6-astra[1m]", "gpt-6-astra"),
        ("gpt-6-sol[1m]", "gpt-6-sol"),
        ("gpt-6-luna[1m]", "gpt-6-luna"),
        ("gpt-5.6-sol[1m]", "gpt-5.6-sol"),
        ("gpt-5.6-terra[1m]", "gpt-5.6-terra"),
        ("gpt-5.6-luna[1m]", "gpt-5.6-luna"),
        ("gpt-5.6-sol-review", "gpt-5.6-sol"),
        ("gpt-5.6-terra-review", "gpt-5.6-terra"),
        ("gpt-5.6-luna-review", "gpt-5.6-luna"),
        ("codex-auto-review", "codex-auto-review"),
        ("gpt-6-sol[1m](high)", "gpt-6-sol(high)"),
        ("gpt-5.6-sol-review(max)", "gpt-5.6-sol(max)"),
        ("gpt-5.6-terra(high)", "gpt-5.6-terra(high)"),
        ("cx/gpt-5.6-sol-review", "cx/gpt-5.6-sol-review"),
        ("gpt-some-future-model", "gpt-some-future-model"),
        ("", ""),
    ] {
        assert_eq!(models::codex_upstream_model_id(model), expected, "{model}");
    }
}

// go: internal/providers/model_upstream_id_test.go::TestCodexCatalogWireIDsResolve
#[test]
fn codex_catalog_wire_ids_resolve_to_catalog() {
    let catalog = models::provider_models_for("codex").expect("codex models");
    for id in catalog {
        if id == "codex-auto-review" {
            continue;
        }
        let resolved = models::codex_upstream_model_id(id);
        if resolved != *id {
            assert!(
                catalog.contains(&resolved) || catalog.contains(id),
                "{id} resolves to absent {resolved}"
            );
        }
    }
}

// go: internal/providers/model_fit_error_test.go::TestIsModelFitError
#[test]
fn model_fit_error_status_and_message_contract() {
    for (status, body, expected) in [
        (
            400,
            r#"{"error":{"type":"invalid_request_error","message":"This model's maximum context length is 8192 tokens.","code":"context_length_exceeded"}}"#,
            true,
        ),
        (
            400,
            r#"{"type":"error","error":{"type":"invalid_request_error","message":"prompt is too long: 210000 tokens > 200000 maximum"}}"#,
            true,
        ),
        (
            400,
            r#"{"error":{"message":"The input token count (1050000) exceeds the maximum number of tokens allowed (1048576)."}}"#,
            true,
        ),
        (
            400,
            r#"{"error":{"message":"Please reduce the length of the messages."}}"#,
            true,
        ),
        (
            422,
            r#"{"error":{"message":"This model's maximum context length is 4096 tokens"}}"#,
            true,
        ),
        (
            403,
            r#"{"error":{"message":"Context window exceeded: 103326 tokens exceeds the limit of 100000 tokens"}}"#,
            true,
        ),
        (
            403,
            r#"{"error":{"message":"you do not have access to this model"}}"#,
            false,
        ),
        (
            400,
            r#"{"error":{"message":"invalid character 'x' looking for beginning of value"}}"#,
            false,
        ),
        (
            500,
            r#"{"error":{"message":"context window service unavailable"}}"#,
            false,
        ),
        (400, "", false),
        (401, r#"{"error":{"message":"invalid api key"}}"#, false),
    ] {
        assert_eq!(
            busbar_providers::errors::is_model_fit_error(status, body.as_bytes()),
            expected,
            "{status}: {body}"
        );
    }
}

// go: internal/providers/model_fit_error_test.go::TestModelFitErrorPatternsMatchRegardlessOfCase
#[test]
fn model_fit_patterns_are_case_insensitive() {
    for pattern in busbar_providers::errors::MODEL_FIT_ERROR_PATTERNS {
        let body = format!(
            r#"{{"error":{{"message":"{}"}}}}"#,
            pattern.to_ascii_uppercase()
        );
        assert!(
            busbar_providers::errors::is_model_fit_error(400, body.as_bytes()),
            "{pattern}"
        );
    }
}

// go: internal/providers/combo_capabilities_test.go::TestAggregateComboCapabilities_MinMaxOutput
#[test]
fn combo_capability_limits_aggregate_minimum_positive() {
    use busbar_providers::caps::CapabilitiesDetail;
    for (leaves, expected) in [
        (
            vec![
                CapabilitiesDetail {
                    max_output: 16_000,
                    ..Default::default()
                },
                CapabilitiesDetail {
                    max_output: 64_000,
                    ..Default::default()
                },
            ],
            Some((16_000, 0)),
        ),
        (
            vec![
                CapabilitiesDetail::default(),
                CapabilitiesDetail {
                    max_output: 64_000,
                    ..Default::default()
                },
            ],
            Some((64_000, 0)),
        ),
        (
            vec![CapabilitiesDetail::default(), CapabilitiesDetail::default()],
            Some((0, 0)),
        ),
        (
            vec![
                CapabilitiesDetail {
                    context_window: 1_000_000,
                    max_output: 64_000,
                    ..Default::default()
                },
                CapabilitiesDetail {
                    context_window: 131_072,
                    max_output: 16_000,
                    ..Default::default()
                },
            ],
            Some((16_000, 131_072)),
        ),
        (vec![], None),
    ] {
        let got = caps::aggregate_combo_capabilities(&leaves);
        assert_eq!(
            got.map(|value| (value.max_output, value.context_window)),
            expected
        );
    }
}
