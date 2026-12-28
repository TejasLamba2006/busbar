use busbar_providers::{
    catalog::{self, RawCatalog, SyncedCatalog},
    registry,
};

// go: internal/providers/catalog_sync_test.go::TestSyncModelCatalog_Modalities
#[test]
fn sync_model_catalog_modalities() {
    let raw = serde_json::from_str::<RawCatalog>(r#"{"anthropic":{"claude-x":{"modalities":{"input":["text","image","pdf"],"output":["text"]}}}}"#).unwrap();
    let synced = catalog::merge_catalog(&raw, "now".into(), String::new());
    let modalities = synced.models.get("anthropic:claude-x").unwrap();
    assert!(modalities.vision && modalities.pdf);
}

// go: internal/providers/catalog_sync_test.go::TestSyncModelCatalog_ModalitiesArePerProvider
#[test]
fn sync_model_catalog_modalities_are_per_provider() {
    let raw = serde_json::from_str::<RawCatalog>(r#"{"anthropic":{"same":{"modalities":{"input":["text","image"]}}},"openai":{"same":{"modalities":{"input":["text"]}}}}"#).unwrap();
    let synced = catalog::merge_catalog(&raw, "now".into(), String::new());
    assert!(synced.models["anthropic:same"].vision);
    assert!(!synced.models.contains_key("openai:same"));
}

// go: internal/providers/catalog_sync_test.go::TestLoadCatalogFromFile_LegacyBareKeys
#[test]
fn load_catalog_legacy_bare_keys() {
    let raw = serde_json::from_str::<SyncedCatalog>(r#"{"models":{"claude-x":{"vision":true}}}"#)
        .unwrap();
    assert!(raw.models["claude-x"].vision);
    assert!(raw.modalities("any-provider", "claude-x").unwrap().vision);
}

// go: internal/providers/catalog_sync_test.go::TestLoadCatalogFromFile_SyncedAtForms
#[test]
fn load_catalog_synced_at_forms() {
    assert_eq!(
        serde_json::from_str::<SyncedCatalog>(r#"{"syncedAt":"2026-12-20T00:00:00Z"}"#)
            .unwrap()
            .synced_at,
        "2026-12-20T00:00:00Z"
    );
    assert_eq!(
        serde_json::from_str::<SyncedCatalog>(r#"{"syncedAt":1700000000123}"#)
            .unwrap()
            .synced_at,
        "2023-11-14T22:13:20Z"
    );
    assert!(
        serde_json::from_str::<SyncedCatalog>("{}")
            .unwrap()
            .synced_at
            .is_empty()
    );
}

// go: internal/providers/claude_fable_retire_test.go::TestRetiredFable51LeavesTheCatalogs
#[test]
fn retired_fable_51_leaves_the_catalogs() {
    let models = busbar_providers::models::provider_models_for;
    for provider in ["github", "gh", "opencode-zen", "ocz", "commandcode-goat"] {
        let catalog = models(provider).unwrap();
        for id in ["claude-fable-5-1", "claude-fable-5.1"] {
            assert!(!catalog.iter().any(|model| model == id), "{provider}/{id}");
        }
    }
    assert!(
        models("sumopod")
            .unwrap()
            .iter()
            .any(|model| model == "claude-fable-5-1")
    );
}

// go: internal/providers/client_identity_test.go::TestClientIdentitiesMeetUpstreamMinimums
#[test]
fn client_identities_meet_upstream_minimums() {
    for (version, minimum) in [
        (
            registry::GROK_CLI_VERSION,
            registry::GROK_CLI_MINIMUM_VERSION,
        ),
        (registry::CODEX_CLI_VERSION, "0.177.0"),
    ] {
        let version = version
            .split('.')
            .map(|part| part.parse::<u32>().unwrap())
            .collect::<Vec<_>>();
        let minimum = minimum
            .split('.')
            .map(|part| part.parse::<u32>().unwrap())
            .collect::<Vec<_>>();
        assert!(version >= minimum, "{version:?} below {minimum:?}");
    }
}

// go: internal/providers/client_identity_test.go::TestClientIdentityHeadersAreInternallyConsistent
#[test]
fn client_identity_headers_are_internally_consistent() {
    assert_eq!(
        registry::CODEX_CLI_USER_AGENT,
        format!("codex_cli_rs/{}", registry::CODEX_CLI_VERSION)
    );
    assert_eq!(
        registry::CODEX_CLI_VERSION_HEADER,
        registry::CODEX_CLI_VERSION
    );
    assert_eq!(
        registry::GROK_CLI_USER_AGENT,
        format!("grok-shell/{} (linux; x86_64)", registry::GROK_CLI_VERSION)
    );
    assert_eq!(
        registry::GROK_CLI_PAGER_USER_AGENT,
        format!(
            "grok-pager/{} grok-shell/{} (linux; x86_64)",
            registry::GROK_CLI_VERSION,
            registry::GROK_CLI_VERSION
        )
    );
}

// go: internal/providers/client_identity_test.go::TestCodexStaticHeadersCarryVersion
#[test]
fn codex_static_headers_carry_version() {
    let headers = registry::get("codex").unwrap().static_headers;
    assert!(headers.contains(&("User-Agent", registry::CODEX_CLI_USER_AGENT)));
    assert!(headers.contains(&("version", registry::CODEX_CLI_VERSION_HEADER)));
    assert!(headers.contains(&("originator", "codex_cli_rs")));
}

// go: internal/providers/cloudflare_ai_models_test.go::TestCloudflareAIModelsPruneDeprecatedAndAddReplacements
#[test]
fn cloudflare_ai_models_prune_deprecated_and_add_replacements() {
    let retired = [
        "@cf/meta/llama-3.2-1b-instruct",
        "@cf/meta/llama-3.2-3b-instruct",
        "@cf/meta/llama-3.1-8b-instruct-fp8-fast",
        "@cf/meta/llama-3.1-70b-instruct-fp8-fast",
        "@cf/deepseek-ai/deepseek-r1-distill-qwen-32b",
        "@cf/moonshotai/kimi-k2.6",
        "@cf/qwen/qwq-32b",
        "@cf/bytedance/stable-diffusion-xl-lightning",
        "@cf/lykon/dreamshaper-8-lcm",
        "@cf/runwayml/stable-diffusion-v1-5-img2img",
        "@cf/runwayml/stable-diffusion-v1-5-inpainting",
        "@cf/stabilityai/stable-diffusion-xl-base-1.0",
    ];
    let required = [
        "@cf/meta/llama-4-scout-17b-16e-instruct",
        "@cf/deepseek-ai/deepseek-v4.1-flash-1017",
        "@cf/google/gemma-4-26b-a4b-it",
        "@cf/zai-org/glm-5.3",
        "@cf/openai/gpt-oss-120b",
        "@cf/openai/gpt-oss-20b",
        "@cf/qwen/qwen3.8-27b",
    ];
    for provider in ["cf", "cloudflare-ai"] {
        let models = busbar_providers::models::provider_models_for(provider).unwrap();
        for model in retired {
            assert!(
                !models.iter().any(|candidate| candidate == model),
                "{provider}/{model}"
            );
        }
        for model in required {
            assert!(
                models.iter().any(|candidate| candidate == model),
                "{provider}/{model}"
            );
        }
    }
}

// go: internal/providers/codex_gpt55_drop_test.go::TestCodexRegistryDropsGpt55AndImageAndAutoPingAreGpt56
#[test]
fn codex_registry_drops_gpt55_and_image_and_auto_ping_are_gpt56() {
    for provider in ["codex", "cx"] {
        let models = busbar_providers::models::provider_models_for(provider).unwrap();
        for forbidden in [
            "gpt-5.5",
            "gpt-5.5-review",
            "gpt-5.5-image",
            "gpt-5.3-image",
        ] {
            assert!(
                !models.iter().any(|model| model == forbidden),
                "{provider}/{forbidden}"
            );
        }
    }
    assert!(
        busbar_providers::models::CODEX_IMAGES_MAIN_MODEL.starts_with("gpt-5.6-")
            || busbar_providers::models::CODEX_IMAGES_MAIN_MODEL.starts_with("gpt-6-")
    );
    assert!(busbar_providers::models::CODEX_AUTO_PING_MODEL.starts_with("gpt-5.6-"));
    for provider in [
        "bazaarlink",
        "bb",
        "blackbox",
        "bzl",
        "llm7",
        "openai",
        "ocz",
        "opencode-zen",
        "pa",
        "perplexity-agent",
        "tokenrouter",
    ] {
        if let Some(models) = busbar_providers::models::provider_models_for(provider) {
            assert!(
                models
                    .iter()
                    .any(|model| model == "gpt-5.5" || model == "openai/gpt-5.5"),
                "{provider}"
            );
        }
    }
}
