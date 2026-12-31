use busbar_providers::{caps, models, models_list, registry};

// go: internal/providers/totu_ai_provider_test.go::TestTotuProvider_Config
#[test]
fn totu_config_matches() {
    let config = registry::get("totu-ai").expect("totu config");
    assert_eq!(config.base_url, Some("https://totu-ai.com/v1/chat/completions"));
    assert_eq!(config.auth_header, Some("Authorization"));
    assert_eq!(config.auth_scheme, Some(registry::AuthScheme::Bearer));
}

// go: internal/providers/totu_ai_provider_test.go::TestTotuProvider_Registry
#[test]
fn totu_registry_matches() {
    let meta = registry::get_metadata("totu-ai").expect("totu metadata");
    assert_eq!(meta.category, registry::Category::ApiKey);
    assert_eq!(meta.auth_type, Some(registry::AuthType::ApiKey));
    assert_eq!(meta.models_fetcher.expect("fetcher").url, "https://totu-ai.com/v1/models");
    assert!(meta.passthrough_models);
    assert!(!meta.service_kinds.is_empty());
}

// go: internal/providers/totu_ai_provider_test.go::TestTotuProvider_Models
#[test]
fn totu_model_seeds_and_alias_match() {
    for provider in ["totu-ai", "totu"] {
        let catalog = models::provider_models_for(provider).expect("catalog");
        for model in ["openai/gpt-5", "anthropic/claude-opus-4.8", "google/gemini-3.6-flash"] {
            assert!(catalog.iter().any(|entry| entry == model), "{provider}/{model}");
        }
    }
    assert_eq!(registry::resolve_alias("totu"), "totu-ai");
}

// go: internal/providers/totu_ai_provider_test.go::TestTotuProvider_LiveCatalog
#[test]
fn totu_live_catalog_alias_matches() {
    assert_eq!(models_list::models_list_url("totu-ai"), "https://totu-ai.com/v1/models");
    assert_eq!(registry::provider_alias("totu-ai"), "totu-ai");
}

// go: internal/providers/orcarouter_provider_test.go::TestOrcaRouterProvider_Config
#[test]
fn orcarouter_config_matches() {
    let config = registry::get("orcarouter").expect("config");
    assert_eq!(config.base_url, Some("https://api.orcarouter.ai/v1/chat/completions"));
    assert_eq!(config.auth_header, Some("Authorization"));
    assert_eq!(config.auth_scheme, Some(registry::AuthScheme::Bearer));
}

// go: internal/providers/orcarouter_provider_test.go::TestOrcaRouterProvider_Registry
#[test]
fn orcarouter_registry_matches() {
    let meta = registry::get_metadata("orcarouter").expect("metadata");
    assert_eq!(meta.category, registry::Category::ApiKey);
    assert_eq!(meta.auth_type, Some(registry::AuthType::ApiKey));
    assert_eq!(meta.models_fetcher.expect("fetcher").url, "https://api.orcarouter.ai/v1/models");
    assert!(meta.passthrough_models);
    assert!(!meta.service_kinds.is_empty());
}

// go: internal/providers/orcarouter_provider_test.go::TestOrcaRouterProvider_Models
#[test]
fn orcarouter_model_seeds_and_alias_match() {
    for provider in ["orcarouter", "orca"] {
        let catalog = models::provider_models_for(provider).expect("catalog");
        for model in ["openai/gpt-5", "openai/gpt-4o-mini", "anthropic/claude-fable-5", "anthropic/claude-opus-4.8", "google/gemini-3.6-flash", "deepseek/deepseek-chat"] {
            assert!(catalog.iter().any(|entry| entry == model), "{provider}/{model}");
        }
    }
    assert_eq!(registry::resolve_alias("orca"), "orcarouter");
}

// go: internal/providers/orcarouter_provider_test.go::TestOrcaRouterProvider_LiveCatalog
#[test]
fn orcarouter_live_catalog_alias_matches() {
    assert_eq!(models_list::models_list_url("orcarouter"), "https://api.orcarouter.ai/v1/models");
    assert_eq!(registry::provider_alias("orcarouter"), "orcarouter");
}

// go: internal/providers/nodecode_provider_test.go::TestNodecodeProvider_Config
#[test]
fn nodecode_config_matches() {
    let config = registry::get("nodecode").expect("config");
    assert_eq!(config.base_url, Some("https://api.nodecode.ai/v1/chat/completions"));
    assert_eq!(config.auth_header, Some("Authorization"));
    assert_eq!(config.auth_scheme, Some(registry::AuthScheme::Bearer));
}

// go: internal/providers/nodecode_provider_test.go::TestNodecodeProvider_Registry
#[test]
fn nodecode_registry_matches() {
    let meta = registry::get_metadata("nodecode").expect("metadata");
    assert_eq!(meta.category, registry::Category::ApiKey);
    assert_eq!(meta.auth_type, Some(registry::AuthType::ApiKey));
    assert_eq!(meta.website, Some("https://nodecode.ai/cyber"));
    assert_eq!(meta.models_fetcher.expect("fetcher").url, "https://api.nodecode.ai/v1/models");
    assert!(meta.passthrough_models);
    assert!(!meta.service_kinds.is_empty());
}

// go: internal/providers/nodecode_provider_test.go::TestNodecodeProvider_Models
#[test]
fn nodecode_model_seed_matches() {
    assert!(models::provider_models_for("nodecode").unwrap().iter().any(|model| model == "nodecode-cyber-v1"));
}

// go: internal/providers/nodecode_provider_test.go::TestNodecodeProvider_LiveCatalog
#[test]
fn nodecode_live_catalog_matches() {
    assert_eq!(models_list::models_list_url("nodecode"), "https://api.nodecode.ai/v1/models");
    assert_eq!(registry::provider_alias("nodecode"), "nodecode");
}

// go: internal/providers/hcnsec_provider_test.go::TestHCNSecProvider_Config
#[test]
fn hcnsec_config_matches() {
    let config = registry::get("hcnsec").expect("config");
    assert_eq!(config.base_url, Some("https://api.hcnsec.cn/v1/chat/completions"));
    assert_eq!(config.auth_header, Some("Authorization"));
    assert_eq!(config.auth_scheme, Some(registry::AuthScheme::Bearer));
    assert_eq!(registry::thinking_format_for("hcnsec"), "openai");
}

// go: internal/providers/hcnsec_provider_test.go::TestHCNSecProvider_Aliases
#[test]
fn hcnsec_alias_matches() {
    assert_eq!(registry::resolve_alias("hc"), "hcnsec");
    assert_eq!(registry::provider_alias("hcnsec"), "hc");
}

// go: internal/providers/hcnsec_provider_test.go::TestHCNSecProvider_Models
#[test]
fn hcnsec_model_catalog_size_matches() {
    assert_eq!(models::provider_models_for("hcnsec").unwrap().len(), 19);
    assert_eq!(models::provider_models_for("hc").unwrap().len(), 19);
}

// go: internal/providers/hcnsec_provider_test.go::TestHCNSecProvider_Capabilities
#[test]
fn hcnsec_model_kinds_and_capabilities_match() {
    let deepseek = caps::get_capabilities_for_model("hcnsec", "DeepSeek-V4-Flash");
    assert!(deepseek.vision && deepseek.tools);
    for (model, kind) in [("Qwen3-Embedding-8B", "embedding"), ("stepaudio-2.5-asr", "stt"), ("stepaudio-2.5-tts", "tts")] {
        assert_eq!(models::provider_model_kind("hcnsec", model), Some(kind), "{model}");
    }
    let glm = caps::get_capabilities_for_model("hcnsec", "glm-5.3");
    assert_eq!((glm.context_window, glm.max_output), (1_000_000, 131_072));
    let qwen = caps::get_capabilities_for_model("hcnsec", "Qwen3.8-27B");
    assert_eq!((qwen.context_window, qwen.max_output), (200_000, 65_536));
}

// go: internal/providers/google_ai_plan_test.go::TestGoogleAiPlanRegistered
#[test]
fn google_ai_plan_metadata_matches() {
    let meta = registry::get_metadata("google-ai-plan").expect("metadata");
    assert_eq!(meta.name, "Google AI Ultra");
    assert_eq!(meta.alias, "gaip");
    assert_eq!(meta.category, registry::Category::OAuth);
    assert!(meta.usage);
    assert_eq!(meta.website, Some("https://ai.dev/connect"));
    assert_eq!(meta.notice.and_then(|notice| notice.signup_url), Some("https://ai.dev/ultra"));
    assert_eq!(registry::provider_alias("google-ai-plan"), "gaip");
    assert_eq!(registry::resolve_alias("gaip"), "google-ai-plan");
}

// go: internal/providers/google_ai_plan_test.go::TestGoogleAiPlanTransport
#[test]
fn google_ai_plan_transport_matches() {
    let config = registry::get("google-ai-plan").expect("config");
    assert_eq!(config.base_url, Some("https://generativelanguage.googleapis.com/v1beta"));
    assert_eq!(config.auth_header, Some("Authorization"));
    assert_eq!(config.auth_scheme, Some(registry::AuthScheme::Bearer));
    assert!(config.static_headers.contains(&("User-Agent", "opencode/2.5.1")));
}

// go: internal/providers/google_ai_plan_test.go::TestGoogleAiPlanModels
#[test]
fn google_ai_plan_models_match_on_alias() {
    for provider in ["google-ai-plan", "gaip"] {
        let catalog = models::provider_models_for(provider).expect("catalog");
        for model in ["gemini-4-hydrogen", "gemini-4-neon", "gemini-4-carbon", "gemini-3.5-flash-lite", "gemini-flash-lite-latest"] {
            assert!(catalog.iter().any(|entry| entry == model), "{provider}/{model}");
        }
    }
}

// go: internal/providers/google_ai_plan_test.go::TestGoogleAiPlanFlashLiteCaps
#[test]
fn google_ai_plan_flash_lite_capabilities_match() {
    let found = caps::get_capabilities_for_model("google-ai-plan", "gemini-flash-lite-latest");
    assert!(found.vision && found.audio_input && found.video_input && found.reasoning && found.search);
    assert_eq!(found.thinking_format, "gemini-level");
    assert!(!found.can_disable_thinking());
    let detail = caps::get_capabilities_detail_for_model("google-ai-plan", "gemini-flash-lite-latest");
    assert_eq!((detail.context_window, detail.max_output), (1_048_576, 65_536));
}

// go: internal/providers/xmtp_kinds_test.go::TestXiaomiTokenPlanModelKinds
#[test]
fn xiaomi_token_plan_model_kinds_match_alias() {
    for provider in ["xiaomi-tokenplan", "xmtp"] {
        for (model, kind) in [("mimo-v2.5-asr", "stt"), ("mimo-v2.5-tts", "tts"), ("mimo-v2.5-tts-voiceclone", "tts"), ("mimo-v2.5-tts-voicedesign", "tts")] {
            assert_eq!(models::provider_model_kind(provider, model), Some(kind), "{provider}/{model}");
        }
    }
}

// go: internal/providers/specstream_test.go::TestSpecStreamIsDiscoverableAsAWebSearchProvider
#[test]
fn specstream_is_discoverable_as_web_search() {
    let meta = registry::get_metadata("specstream").expect("metadata");
    assert_eq!(meta.service_kinds, [registry::ServiceKind::WebSearch]);
    let config = registry::get("specstream").expect("config");
    assert_eq!(config.search_url, Some("https://api.specstream.ai/v1/web-search"));
    assert_eq!(config.search_method, Some(registry::HttpMethod::Get));
    assert_eq!(config.auth_scheme, Some(registry::AuthScheme::Bearer));
    assert_eq!(config.auth_header, Some("Authorization"));
}

// go: internal/providers/registry_models_kiro_opus55_test.go::TestKiroClaudeOpus55Catalog
#[test]
fn kiro_opus55_catalog_and_limits_match() {
    let models = [
        "claude-opus-5.5", "claude-opus-5.5-thinking", "claude-opus-5.5-agentic", "claude-opus-5.5-thinking-agentic",
    ];
    for provider in ["kiro", "kr"] {
        let catalog = models::provider_models_for(provider).expect("catalog");
        for model in models {
            assert!(catalog.iter().any(|entry| entry == model), "{provider}/{model}");
        }
    }
    for model in models {
        let detail = caps::get_capabilities_detail_for_model("kiro", model);
        assert_eq!((detail.context_window, detail.max_output), (1_000_000, 128_000), "{model}");
        assert_eq!(detail.thinking_format.as_deref(), Some("claude-adaptive"), "{model}");
    }
}

// go: internal/providers/registry_models_chatgpt_astra_test.go::TestChatgptPlanListsGpt63Astra
#[test]
fn chatgpt_plan_astra_is_first_with_declared_window() {
    let catalog = models::provider_models_for("chatgpt").expect("catalog");
    assert_eq!(catalog.first().map(String::as_str), Some("gpt-6.3-astra"));
    assert_eq!(caps::get_capabilities_detail_for_model("chatgpt", "gpt-6.3-astra").context_window, 272_000);
}

// go: internal/providers/zz_chatgpt_workbuddy_gap_test.go::TestChatGptPlanProviderKnown
#[test]
fn chatgpt_provider_matches_upstream_contract() {
    let config = registry::get("chatgpt").expect("chatgpt provider");
    assert_eq!(config.base_url, Some("https://api.openai.com/v1/responses"));
    assert_eq!(config.auth_header, Some("Authorization"));
    assert_eq!(config.auth_scheme, Some(busbar_providers::registry::AuthScheme::Bearer));
    assert!(config.static_headers.contains(&("User-Agent", "Busbar")));
    assert_eq!(registry::get_metadata("chatgpt").unwrap().category, busbar_providers::registry::Category::OAuth);
}

// go: internal/providers/zz_chatgpt_workbuddy_gap_test.go::TestWorkBuddyProviderKnown
#[test]
fn workbuddy_provider_matches_upstream_contract() {
    let config = registry::get("workbuddy").expect("workbuddy provider");
    assert_eq!(config.base_url, Some("https://www.workbuddy.ai/v2/chat/completions"));
    assert!(config.static_headers.contains(&("X-IDE-Type", "WorkBuddy")));
    assert_eq!(registry::get_metadata("workbuddy").unwrap().category, busbar_providers::registry::Category::OAuth);
    assert_eq!(
        registry::get_metadata("workbuddy").unwrap().models_fetcher,
        Some(busbar_providers::registry::Fetcher {
            url: "https://www.workbuddy.ai/v3/config",
            kind: busbar_providers::registry::FetcherKind::Openai,
        })
    );
}

// go: internal/providers/zz_chatgpt_workbuddy_gap_test.go::TestChatGptAliasesResolve
#[test]
fn chatgpt_and_workbuddy_aliases_resolve() {
    assert_eq!(registry::resolve_alias("cgt"), "chatgpt");
    assert_eq!(registry::resolve_alias("chatgpt-plan"), "chatgpt");
    assert_eq!(registry::resolve_alias("wb"), "workbuddy");
    assert_eq!(registry::resolve_alias("work-buddy"), "workbuddy");
}

// go: internal/providers/zz_chatgpt_workbuddy_gap_test.go::TestChatGptPlanModelSeeds
#[test]
fn chatgpt_seed_models_match_upstream() {
    let catalog = models::provider_models_for("chatgpt").expect("chatgpt models");
    for expected in ["gpt-6.2-sol", "gpt-6.2-astra", "gpt-6.1-sol", "gpt-6.1-terra", "gpt-6-sol", "gpt-6-astra", "gpt-6-luna", "gpt-5.6-sol", "gpt-5.6-terra", "gpt-5.6-luna"] {
        assert!(catalog.iter().any(|model| model == expected), "missing {expected}");
    }
}

// go: internal/providers/opencode_console_authmodes_test.go::TestOpencodeConsoleAuthModes
#[test]
fn opencode_console_modes_keep_api_key_and_oauth_signin() {
    for provider in ["opencode-go", "opencode-zen"] {
        let meta = registry::get_metadata(provider).expect("metadata");
        assert_eq!(meta.category, busbar_providers::registry::Category::ApiKey);
        assert!(meta.auth_modes.contains(&busbar_providers::registry::AuthMode::OAuth));
        assert!(meta.auth_modes.contains(&busbar_providers::registry::AuthMode::ApiKey));
        assert!(meta.notice.unwrap().text.unwrap().contains("OpenCode Console"));
    }
}

// go: internal/providers/web_catalog_parity_test.go::TestDashboardCatalogListsEveryRoutedModel
#[test]
fn dashboard_catalog_lists_every_routed_model() {
    let source = include_str!("../../../web/src/lib/models.ts");
    let aliases = [
        ("antigravity", "ag"),
        ("gemini-cli", "gc"),
        ("opencode-go", "opencode-go"),
        ("codebuddy-cn", "cbcn"),
    ];
    let mut checked = 0;
    for (provider, models) in models::provider_model_entries() {
        let key = aliases.iter().find(|(id, _)| *id == provider).map_or(provider, |(_, key)| *key);
        let listed = dashboard_catalog_ids(source, key);
        if listed.is_empty() {
            continue;
        }
        checked += 1;
        for model in models {
            assert!(listed.contains(model.as_str()), "provider {provider} model {model} missing from dashboard {key}");
        }
    }
    assert!(checked > 0, "no provider has a dashboard catalog block");
}

fn dashboard_catalog_ids(source: &str, key: &str) -> std::collections::BTreeSet<String> {
    let block = dashboard_catalog_block(source, key);
    let ids = regex::Regex::new(r#""id":\s*"([^"]+)""#).expect("regex");
    ids.captures_iter(block).map(|capture| capture[1].to_owned()).collect()
}

fn dashboard_catalog_block<'a>(source: &'a str, key: &str) -> &'a str {
    let header = regex::Regex::new(&format!(r#"(?m)^  "{}": \["#, regex::escape(key))).expect("regex");
    let Some(found) = header.find(source) else { return "" };
    let start = found.end();
    let bytes = source.as_bytes();
    let mut depth = 0;
    for (offset, byte) in bytes[start - 1..].iter().enumerate() {
        match byte {
            b'[' => depth += 1,
            b']' => {
                depth -= 1;
                if depth == 0 { return &source[start..start - 1 + offset]; }
            }
            _ => {}
        }
    }
    ""
}

// go: internal/providers/registry_deeprelay_catalog_test.go::TestDeeprelayChatCatalogWindows
#[test]
fn deeprelay_seed_models_keep_upstream_windows() {
    for (model, window, output) in [
        ("deeprelay/kimi-k3.1-pro", 1_048_576, 131_072),
        ("deeprelay/glm-5.3-flash", 1_000_000, 131_072),
        ("deeprelay/glm-5.2", 1_000_000, 131_072),
        ("deeprelay/qwen3.8-max", 1_000_000, 65_536),
        ("deeprelay/qwen3.8-flash", 1_000_000, 65_536),
        ("deeprelay/qwen3.7-max", 1_000_000, 65_536),
        ("deeprelay/qwen3.7-plus", 1_000_000, 65_536),
        ("deeprelay/qwen3.5-9b", 1_000_000, 65_536),
        ("deeprelay/minimax-m3.1-flash", 1_000_000, 131_072),
        ("deeprelay/muse-spark-open-816b-a42b", 1_048_576, 131_072),
        ("deeprelay/gpt-oss-120b", 131_072, 4096),
        ("deeprelay/muse-glimmer-30b", 128_000, 4096),
    ] {
        let detail = caps::get_capabilities_detail_for_model("deeprelay", model);
        assert_eq!((detail.context_window, detail.max_output), (window, output), "{model}");
    }
}
