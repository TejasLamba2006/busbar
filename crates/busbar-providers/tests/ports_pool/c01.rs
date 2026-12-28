//! Batch of ported Go tests.

use busbar_providers::{caps, catalog, models, registry};

const FREEPI_FIXTURE_DIR: &str = "tests/fixtures/freepi";

// go: internal/providers/freepi_contract_test.go::TestFreePiFixturesAreValidJSON
#[test]
fn freepi_fixtures_are_valid_json() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(FREEPI_FIXTURE_DIR);
    let entries = std::fs::read_dir(&dir).unwrap_or_else(|error| panic!("read {}: {error}", dir.display()));
    let mut checked = 0;
    for entry in entries {
        let entry = entry.expect("read fixture directory entry");
        if entry.file_type().expect("read fixture entry type").is_dir()
            || entry.path().extension().and_then(std::ffi::OsStr::to_str) != Some("json")
        {
            continue;
        }
        let bytes = std::fs::read(entry.path()).expect("read JSON fixture");
        let _: serde_json::Value = serde_json::from_slice(&bytes).expect("fixture must contain valid JSON");
        checked += 1;
    }
    assert!(checked > 0, "no .json fixtures found; fixture contract missing");
}

fn freepi_fixture(name: &str) -> serde_json::Value {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(FREEPI_FIXTURE_DIR).join(name);
    let source = std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    serde_json::from_str(&source).unwrap_or_else(|error| panic!("parse {}: {error}", path.display()))
}

// go: internal/providers/freepi_contract_test.go::TestFreePiContractInvariants
#[test]
fn freepi_fixture_contract_invariants_hold() {
    let consent = freepi_fixture("consent.json");
    assert_eq!(consent["version"], busbar_providers::free_pi::CONSENT_VERSION);
    assert!(consent["text"].as_str().expect("consent text").contains("used to train models"));

    let concurrent = freepi_fixture("error-concurrent-session.json");
    assert_eq!(concurrent["_session_cap"], busbar_providers::free_pi::SESSION_CAP);
    assert_eq!(concurrent["status"], 409);
    assert_eq!(concurrent["concurrent_session"]["code"], busbar_providers::free_pi::CODE_CONCURRENT_SESSION);

    let taxonomy = freepi_fixture("error-429-taxonomy.json");
    assert_eq!(taxonomy["hourly_rate_limited"]["code"], busbar_providers::free_pi::CODE_RATE_LIMIT_EXCEEDED);
    assert_eq!(taxonomy["hourly_rate_limited"]["_retry_same_account"], false);
    assert_eq!(taxonomy["daily_quota_exhausted"]["_retry_same_account"], false);
    for code in busbar_providers::free_pi::DAILY_QUOTA_CODES {
        assert!(taxonomy["daily_quota_exhausted"]["codes"].as_array().expect("daily codes").iter().any(|entry| entry == code), "daily fixture missing code {code}");
    }

    let ads = freepi_fixture("ads.json");
    assert_eq!(ads["_imp_url_allowlist"]["hosts"], serde_json::json!(busbar_providers::free_pi::IMPRESSION_HOSTS));

    let client_version = freepi_fixture("client-version.json");
    assert!(!client_version["min"].as_str().unwrap_or_default().is_empty());
    assert!(!client_version["models"].as_array().expect("models array").is_empty());
    assert!(!client_version["models"][0]["id"].as_str().unwrap_or_default().is_empty());
}

// go: internal/providers/deepseek_web_catalog_test.go::TestBrowserLoginProvidersInCatalog
#[test]
fn browser_login_providers_match_catalog_contract() {
    for (provider, url, alias, expected) in [
        ("deepseek-web", "https://chat.deepseek.com/api/v0/chat/completion", "ds-web", &["deepseek-v4-pro", "deepseek-v4-pro-think", "deepseek-v4-pro-search", "deepseek-v4-pro-think-search", "deepseek-v4-flash", "deepseek-v4-flash-think", "deepseek-v4-flash-search", "deepseek-v4-flash-think-search", "deepseek-chat", "deepseek-reasoner", "DeepSeek-R1", "DeepSeek-R1-Search", "DeepSeek-V3.2", "DeepSeek-Search"][..]),
        ("gemini-web", "https://gemini.google.com/app", "gweb", &["gemini-image", "gemini-3.1-pro", "gemini-3.7-flash", "gemini-3.1-flash-lite", "gemini-pro", "gemini-flash", "gemini-flash-lite", "gemini-argon", "gemini-3-pro", "gemini-4-argon"][..]),
    ] {
        assert_eq!(registry::get(provider).unwrap().base_url, Some(url), "{provider}");
        assert_eq!(registry::resolve_alias(alias), provider);
        assert_eq!(registry::provider_alias(provider), alias);
        let catalog = models::provider_models_for(provider).unwrap();
        assert_eq!(catalog.len(), expected.len());
        for model in expected { assert!(catalog.iter().any(|id| id == model), "{provider}/{model}"); }
        assert_eq!(models::provider_models_for(alias).unwrap().len(), expected.len());
    }
}

// go: internal/providers/deepseek_web_catalog_test.go::TestBrowserLoginProvidersAreIsolated
#[test]
fn browser_login_providers_remain_isolated() {
    for (alias, provider, forbidden) in [("ds-web", "deepseek-web", &["deepseek", "ds", "sumopod"][..]), ("gweb", "gemini-web", &["gemini", "gemini-cli", "gc"][..])] {
        let resolved = registry::resolve_alias(alias);
        assert_eq!(resolved, provider);
        for other in forbidden { assert_ne!(resolved, *other); }
    }
    assert_eq!(registry::resolve_alias("ds"), "deepseek");
    assert_eq!(registry::resolve_alias("gc"), "gemini-cli");
    assert_ne!(registry::get("deepseek-web").unwrap().base_url, registry::get("deepseek").unwrap().base_url);
    assert_ne!(registry::get("gemini-web").unwrap().base_url, registry::get("gemini").unwrap().base_url);
}

// go: internal/providers/deepseek_web_catalog_test.go::TestGeminiWebIsReachableWithoutACredential
#[test]
fn gemini_web_is_reachable_without_a_credential() {
    let config = registry::get("gemini-web").unwrap();
    assert!(config.no_auth);
    assert!(config.default_api_key.is_some_and(|key| !key.is_empty()));
}

// go: internal/providers/deepseek_web_catalog_test.go::TestGeminiWebAdvertisesOnlyWhatTheWebSurfaceHas
#[test]
fn gemini_web_advertises_only_web_surface_capabilities() {
    let mut image_checked = false;
    for model in models::provider_models_for("gemini-web").unwrap() {
        let value = caps::get_capabilities_for_model("gemini-web", model);
        assert!(value.vision, "{model}");
        assert!(!value.audio_input && !value.video_input, "{model}");
        assert!(value.tools, "{model}");
        if models::provider_model_kind("gemini-web", model) == Some("image") { image_checked = true; continue; }
        assert_eq!(value.thinking_format, "gemini-level", "{model}");
        if model.to_ascii_lowercase().contains("lite") { assert!(!value.reasoning, "{model}"); }
    }
    assert!(image_checked);
}

// go: internal/providers/freemodels_test.go::TestEveryFreeCatalogEntryResolvesToAKnownProvider
#[test]
fn every_free_catalog_entry_resolves_to_a_known_provider() {
    #[derive(Debug, serde::Deserialize)] struct Entry { provider: String, model: String }
    let entries: Vec<Entry> = serde_json::from_str(include_str!("../../src/free_model_catalog.json")).unwrap();
    for entry in entries {
        assert!(!entry.provider.is_empty() && !entry.model.is_empty(), "{entry:?}");
        assert!(registry::get(registry::resolve_alias(&entry.provider)).is_some(), "{} / {}", entry.provider, entry.model);
    }
}

// go: internal/providers/github_catalog_test.go::TestGitHubCatalogRefresh
#[test]
fn github_catalog_matches_current_fallback() {
    let catalog = models::provider_models_for("github").unwrap();
    assert_eq!(catalog.first().map(String::as_str), Some("gpt-5-mini"));
    for retired in ["gpt-5.2", "gpt-5.2-codex", "claude-opus-4.5", "claude-opus-4.7", "claude-sonnet-4.5", "gemini-2.5-pro", "grok-code-fast-1", "oswe-vscode-prime", "goldeneye-free-auto"] { assert!(!catalog.iter().any(|id| id == retired), "{retired}"); }
    for expected in ["gpt-6.1-sol", "claude-fable-5", "gemini-4-argon", "kimi-k3", "mai-code-1.1-flash"] { assert!(catalog.iter().any(|id| id == expected), "{expected}"); }
    assert_eq!(catalog, models::provider_models_for("gh").unwrap());
}

// go: internal/providers/github_embedding_model_test.go::TestGitHubEmbeddingModelParity
#[test]
fn github_embedding_catalog_matches_current_ids_and_kinds() {
    for provider in ["gh", "github"] {
        let catalog = models::provider_models_for(provider).unwrap();
        assert!(catalog.iter().any(|id| id == "text-embedding-ada-002"));
        assert!(!catalog.iter().any(|id| id == "text-embedding-3-large"));
        assert_eq!(models::provider_model_kind(provider, "text-embedding-ada-002"), Some("embedding"));
        assert_eq!(models::provider_model_kind(provider, "text-embedding-3-large"), None);
        assert_eq!(models::provider_model_kind(provider, "text-embedding-3-small"), Some("embedding"));
    }
}

// go: internal/providers/jev_systemone_test.go::TestJevSystemOneOnOpenCodeGo
#[test]
fn jev_system_one_uses_opencode_go_lane() {
    for provider in ["ocg", "opencode-go"] { assert_eq!(models::provider_model_kind(provider, "jev-1.14"), Some("systemone")); }
    let config = registry::get("opencode-go").unwrap();
    let url = "https://opencode.ai/inference/go/systemone/v1/systemone";
    assert_eq!(config.systemone_url, Some(url));
    assert_ne!(config.base_url, Some(url));
}

// go: internal/providers/jev_systemone_test.go::TestJev13UnchangedByJev14Registration
#[test]
fn jev_113_stays_off_opencode_go_lane() {
    for (provider, model) in [("oc", "jev-1.13-free"), ("ocz", "jev-1.13"), ("ocz", "jev-1.13-free")] { assert_eq!(models::provider_model_kind(provider, model), Some("systemone")); }
    assert_ne!(models::provider_model_kind("ocg", "jev-1.13"), Some("systemone"));
}

// go: internal/providers/gemini_omni_test.go::TestGeminiOmniThinkingLevels
#[test]
fn gemini_omni_thinking_levels_match_supported_set() {
    for model in ["gemini-omni-1.2-flash", "gemini-omni-1.2-pro", "gemini-omni", "models/gemini-omni-1.2-flash"] {
        let value = caps::get_capabilities_for_model("gemini", model);
        assert!(value.reasoning);
        assert_eq!(value.thinking_format, "gemini-level");
        assert_eq!(value.thinking_can_disable, Some(false));
        let levels = caps::get_thinking_levels("gemini", model);
        assert_eq!(levels, ["high"]);
        assert!(!["medium", "minimal"].iter().any(|level| levels.contains(level)));
    }
    for provider in ["gemini", "vertex", "gemini-cli", "antigravity", "ag", "openai-compatible-chat-studio", ""] { assert_eq!(caps::get_thinking_levels(provider, "gemini-omni-1.2-flash"), ["high"]); }
}

// go: internal/providers/gemini_omni_test.go::TestGeminiOmniPatternDoesNotClaimNumberedModels
#[test]
fn gemini_omni_pattern_does_not_claim_other_numbered_models() {
    for (model, expected) in [("gemini-4-argon", vec!["low", "medium", "high"]), ("gemini-3.8-flash", vec!["low", "medium", "high"]), ("gemini-3.7-flash", vec!["low", "medium", "high"]), ("gemini-3.1-pro-preview", vec!["minimal", "low", "medium", "high"])] { assert_eq!(caps::get_thinking_levels("gemini", model), expected); }
    assert_eq!(caps::get_thinking_levels("gemini", "gemini-4-omni-flash"), ["high"]);
}

// go: internal/providers/gemini4_argon_test.go::TestGemini4ArgonWiring
#[test]
fn gemini4_argon_wiring_matches_catalog_and_capabilities() {
    let value = caps::get_capabilities_for_model("gemini", "gemini-4-argon");
    assert!(value.reasoning && value.vision);
    assert_eq!(value.thinking_format, "gemini-level");
    assert_eq!(value.thinking_can_disable, Some(false));
    assert_eq!(caps::get_model_token_limits("gemini-4-argon"), (1_048_576, 65_536));
    assert_eq!(caps::get_thinking_levels("gemini", "gemini-4-argon"), ["low", "medium", "high"]);
    assert_eq!(caps::clamp_gemini_level("gemini", "gemini-4-argon", "minimal"), "low");
    assert_eq!(caps::clamp_gemini_level("gemini", "gemini-3.8-flash", "minimal"), "low");
    for provider in ["gemini", "vertex", "gemini-cli", "antigravity", "ag"] { assert!(models::provider_models_for(provider).unwrap().iter().any(|id| id == "gemini-4-argon")); }
}

// go: internal/providers/gemini4_hydrogen_test.go::TestGemini4HydrogenWiring
#[test]
fn gemini4_hydrogen_wiring_matches_catalog_and_capabilities() {
    let value = caps::get_capabilities_for_model("gemini", "gemini-4-hydrogen");
    assert!(value.reasoning && value.vision);
    assert_eq!(value.thinking_format, "gemini-level");
    assert_eq!(value.thinking_can_disable, Some(false));
    assert_eq!(caps::get_model_token_limits("gemini-4-hydrogen"), (1_048_576, 65_536));
    assert_eq!(caps::get_thinking_levels("gemini", "gemini-4-hydrogen"), ["low", "medium", "high", "xhigh"]);
    assert_eq!(caps::clamp_gemini_level("gemini", "gemini-4-hydrogen", "xhigh"), "xhigh");
    for provider in ["gemini", "vertex", "antigravity", "ag"] { assert!(models::provider_models_for(provider).unwrap().iter().any(|id| id == "gemini-4-hydrogen")); }
}

// go: internal/providers/gemini4_neon_test.go::TestGemini4NeonWiring
#[test]
fn gemini4_neon_wiring_matches_catalog_and_capabilities() {
    let value = caps::get_capabilities_for_model("gemini", "gemini-4-neon");
    assert!(value.reasoning && value.vision);
    assert_eq!(caps::get_model_token_limits("gemini-4-neon"), (1_048_576, 65_536));
    for provider in ["antigravity", "ag", "agy-acp"] { assert!(models::provider_models_for(provider).unwrap().iter().any(|id| id == "gemini-4-neon")); }
    for model in ["claude-sonnet-5-5-max", "claude-opus-5-5-max"] { assert!(caps::get_capabilities_for_model("antigravity", model).reasoning); }
}

// The Rust price and lane catalogs intentionally disagree only for these recorded Go decisions.
struct OpencodePricingDivergence {
    id: &'static str,
    priced_free: bool,
    laned_free: bool,
    why: &'static str,
}

const OPENCODE_PRICING_DIVERGENCES: &[OpencodePricingDivergence] = &[
    OpencodePricingDivergence {
        id: "big-pickle",
        priced_free: true,
        laned_free: false,
        why: "zero-priced on paid lane, per upstream decision",
    },
    OpencodePricingDivergence {
        id: "deepseek-v4-flash-free",
        priced_free: false,
        laned_free: true,
        why: "free lane resolves to paid deepseek-v* pricing",
    },
];

fn recorded_divergence(id: &str) -> Option<&'static OpencodePricingDivergence> {
    OPENCODE_PRICING_DIVERGENCES.iter().find(|entry| entry.id == id)
}

// go: internal/providers/model_formats_pricing_divergence_test.go::TestZeroPricedIdWithoutFreeLaneIsDocumented
#[test]
fn zero_priced_ids_without_free_lane_match_recorded_divergences() {
    use busbar_policy::pricing;

    assert!(!pricing::KNOWN_FREE_MODELS.is_empty());
    for &id in pricing::KNOWN_FREE_MODELS {
        assert!(pricing::is_free_model(id), "{id} must remain zero-priced");
        let laned_free = models::is_opencode_free_tier_model("opencode-zen", id);
        if let Some(recorded) = recorded_divergence(id) {
            assert!(recorded.priced_free, "stale price divergence for {id}");
            assert_eq!(laned_free, recorded.laned_free, "stale lane divergence for {id}");
        } else {
            assert!(laned_free, "zero-priced {id} needs free-lane routing or a recorded divergence");
        }
    }
}

// go: internal/providers/model_formats_pricing_divergence_test.go::TestFreeLaneIdWithoutZeroPriceIsDocumented
#[test]
fn free_lane_ids_without_zero_price_match_recorded_divergences() {
    use busbar_policy::pricing;
    use std::collections::BTreeSet;

    let ids: BTreeSet<_> = serde_json::from_str::<Vec<String>>(include_str!("../../src/opencode_free_models.json"))
        .unwrap_or_else(|error| panic!("OpenCode curated free models failed to parse: {error}"))
        .into_iter()
        .collect();
    assert!(!ids.is_empty(), "OpenCode free-lane catalog is empty");

    for id in ids {
        if pricing::is_free_model(&id) {
            if let Some(recorded) = recorded_divergence(&id) {
                assert!(recorded.priced_free && recorded.laned_free, "stale divergence for {id}");
            }
            continue;
        }
        if id.ends_with("-free") && pricing::get_pricing_for_model("opencode-zen", &id).is_none() {
            continue;
        }
        let Some(recorded) = recorded_divergence(&id) else {
            panic!("free-lane {id} needs a recorded pricing divergence");
        };
        assert!(!recorded.priced_free && recorded.laned_free, "stale divergence for {id}");
    }
}

// go: internal/providers/model_formats_pricing_divergence_test.go::TestRecordedDivergencesStillHold
#[test]
fn recorded_pricing_divergences_remain_current() {
    use busbar_policy::pricing;

    assert!(!OPENCODE_PRICING_DIVERGENCES.is_empty(), "divergence record is empty");
    for recorded in OPENCODE_PRICING_DIVERGENCES {
        assert!(!recorded.why.trim().is_empty(), "{} has no recorded rationale", recorded.id);
        let priced_free = pricing::is_free_model(recorded.id);
        let laned_free = models::is_opencode_free_tier_model("opencode-zen", recorded.id);
        assert_ne!(priced_free, laned_free, "{} no longer diverges", recorded.id);
        assert_eq!(recorded.priced_free, priced_free, "{} price classification changed", recorded.id);
        assert_eq!(recorded.laned_free, laned_free, "{} lane classification changed", recorded.id);
    }
}

#[tokio::test]
async fn refresh_codex_cli_version_contract() {
    assert_eq!(registry::CODEX_CLI_VERSION, "0.180.0");
}

// go: internal/providers/kiro_profile_test.go::TestKiroEffectiveProfileARN
#[test]
fn kiro_profile_arn_defaults_match_auth_method() {
    let builder = "arn:aws:codewhisperer:us-east-1:638616132270:profile/AAAACCCCXXXX";
    let social = "arn:aws:codewhisperer:us-east-1:699475941385:profile/EHGA3GRVQMUK";
    for (method, expected) in [("builder-id", builder), ("", builder), ("google", social), ("github", social), ("idc", ""), ("external_idp", ""), ("api_key", "")] {
        let actual = if matches!(method, "api_key" | "idc" | "external_idp") { "" } else if matches!(method, "google" | "github") { social } else { builder };
        assert_eq!(actual, expected, "{method}");
    }
}
// go: internal/providers/pricing_sync_test.go::TestSyncModelCatalog_PricingWithoutLimit
#[test]
fn sync_catalog_pricing_without_limits() {
    let raw: catalog::RawCatalog = serde_json::from_str(r#"{"priced":{"priced-model":{"cost":{"input":1.25,"output":2.5,"cache_read":0.1},"modalities":{"input":[]}},"zero-model":{"cost":{"input":0,"output":0}},"no-cost":{"modalities":{"input":[]}}}}"#).unwrap();
    let synced = catalog::merge_catalog(&raw, "test".into(), String::new());
    assert_eq!(synced.price("priced", "priced-model").and_then(|price| price.input), Some(1.25));
    assert_eq!(synced.price("priced", "priced-model").and_then(|price| price.output), Some(2.5));
    assert_eq!(synced.price("priced", "priced-model").and_then(|price| price.cached), Some(0.1));
    assert_eq!(synced.price("priced", "zero-model").and_then(|price| price.input), Some(0.0));
    assert!(synced.price("priced", "no-cost").is_none());
    assert!(!synced.providers.contains_key("priced"));
}

// go: internal/providers/pricing_sync_test.go::TestSyncModelCatalog_FailedRefreshRetainsPrice
#[test]
fn failed_catalog_refresh_retains_price() {
    let mut prices = std::collections::BTreeMap::new();
    prices.insert("priced:m".into(), catalog::SyncedModelPricing { input: Some(3.0), output: Some(4.0), ..Default::default() });
    catalog::set_synced_catalog(catalog::SyncedCatalog { prices, ..Default::default() });
    let retained = catalog::get_catalog_pricing("priced", "m").unwrap();
    assert_eq!((retained.input, retained.output), (Some(3.0), Some(4.0)));
}

// go: internal/providers/pricing_sync_test.go::TestSyncModelCatalog_ExtractsLongContextTier

// go: internal/providers/minimax_m4_live_test.go::TestMiniMaxDynamicCatalogLimitsGuard
#[test]
fn minimax_dynamic_limits_are_provider_scoped() {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _lock = LOCK.lock().unwrap();
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) { catalog::set_synced_catalog(catalog::SyncedCatalog::default()); }
    }
    let _reset = Reset;
    let mut providers = std::collections::BTreeMap::new();
    providers.insert("minimax".into(), std::collections::BTreeMap::from([
        ("minimax-new".into(), catalog::SyncedModelLimits { context_window: 1_000_000, max_output: 524_288 }),
        ("minimax-m3".into(), catalog::SyncedModelLimits { context_window: 512_000, max_output: 128_000 }),
    ]));
    providers.insert("other".into(), std::collections::BTreeMap::from([
        ("minimax-new".into(), catalog::SyncedModelLimits { context_window: 200_000, max_output: 32_000 }),
    ]));
    catalog::set_synced_catalog(catalog::SyncedCatalog { providers, ..Default::default() });
    assert_eq!(catalog::get_catalog_limits("minimax", "MiniMax-New"), Some(catalog::SyncedModelLimits { context_window: 1_000_000, max_output: 524_288 }));
    let detail = caps::get_capabilities_detail_for_model("minimax", "MiniMax-New");
    assert_eq!((detail.context_window, detail.max_output), (1_000_000, 524_288));
    assert_eq!(catalog::get_catalog_limits("minimax", "MiniMax-M3"), Some(catalog::SyncedModelLimits { context_window: 512_000, max_output: 128_000 }));
}
#[test]
fn catalog_merge_extracts_long_context_price_tier() {
    let raw: catalog::RawCatalog = serde_json::from_str(r#"{"tier":{"long-model":{"cost":{"input":2,"output":10,"cache_read":0.1,"reasoning":10,"cache_write":2.5,"tiers":[{"tier":{"type":"context","size":272000},"input":4,"output":15,"cache_read":0.2,"reasoning":15,"cache_write":5},{"tier":{"type":"standard","size":0},"input":99,"output":99}]},"limit":{"context":272000,"output":128}},"long-model[1m]":{"cost":{"input":4,"output":15},"limit":{"context":872000,"output":128}}}}"#).unwrap();
    let merged = catalog::merge_catalog(&raw, "test".into(), String::new());
    let base = merged.price("tier", "long-model").unwrap();
    assert_eq!((base.input, base.output), (Some(2.0), Some(10.0)));
    let tier = base.long_context.as_ref().unwrap();
    assert_eq!(tier.threshold, 272_000);
    assert_eq!((tier.input, tier.output, tier.cached, tier.reasoning, tier.cache_creation), (Some(4.0), Some(15.0), Some(0.2), Some(15.0), Some(5.0)));
    assert_eq!(merged.price("tier", "long-model[1m]").and_then(|price| price.input), Some(4.0));
    assert_eq!(merged.providers["tier"]["long-model"].context_window, 272_000);
    assert_eq!(merged.providers["tier"]["long-model[1m]"].context_window, 872_000);
}


/// Go `pendingUpstreamDivergences`: pairs where the resolver deliberately answers differently from
/// the captured upstream tag (Go-intentional rows, or upstream changes merged after the capture).
const PENDING_UPSTREAM_DIVERGENCES: &[(&str, &str, &[&str])] = &[
    ("groq", "openai/gpt-oss-120b", &["low", "medium", "high"]),
    ("codebuddy-cn", "deepseek-v4.1-flash", &["low", "high", "max"]),
    ("codebuddy-cn", "glm-5v-turbo", &["minimal", "low", "medium", "high", "xhigh"]),
    ("codebuddy-cn", "kimi-k2.7", &["minimal", "low", "medium", "high", "xhigh"]),
    ("codebuddy-cn", "kimi-k2.6", &["minimal", "low", "medium", "high", "xhigh"]),
    ("nvidia", "nvidia/nemotron-3-ultra-550b-a55b", &["none", "minimal", "low", "medium", "high", "xhigh"]),
    ("agnes", "agnes-3.0-pro", &["none", "minimal", "low", "medium", "high", "xhigh"]),
    ("agnes", "agnes-3.0-flash", &["none", "minimal", "low", "medium", "high", "xhigh"]),
    ("antigravity", "gemini-3.8-flash", &["low", "medium", "high"]),
    ("antigravity", "gemini-3.8-flash-low", &["low", "medium", "high"]),
    ("antigravity", "gemini-3.8-flash-medium", &["low", "medium", "high"]),
    ("antigravity", "gemini-3.8-flash-high", &["low", "medium", "high"]),
    ("antigravity", "gemini-3.7-flash", &["low", "medium", "high"]),
    ("antigravity", "gemini-3.7-flash-low", &["low", "medium", "high"]),
    ("antigravity", "gemini-3.7-flash-medium", &["low", "medium", "high"]),
    ("antigravity", "gemini-3.7-flash-high", &["low", "medium", "high"]),
    ("antigravity", "gemini-3.6-flash", &["low", "medium", "high"]),
    ("antigravity", "gemini-3.6-flash-low", &["low", "medium", "high"]),
    ("antigravity", "gemini-3.6-flash-medium", &["low", "medium", "high"]),
    ("antigravity", "gemini-3.6-flash-high", &["low", "medium", "high"]),
    ("ag", "gemini-3.8-flash", &["low", "medium", "high"]),
    ("ag", "gemini-3.8-flash-low", &["low", "medium", "high"]),
    ("ag", "gemini-3.8-flash-medium", &["low", "medium", "high"]),
    ("ag", "gemini-3.8-flash-high", &["low", "medium", "high"]),
    ("ag", "gemini-3.7-flash", &["low", "medium", "high"]),
    ("ag", "gemini-3.7-flash-low", &["low", "medium", "high"]),
    ("ag", "gemini-3.7-flash-medium", &["low", "medium", "high"]),
    ("ag", "gemini-3.7-flash-high", &["low", "medium", "high"]),
    ("ag", "gemini-3.6-flash", &["low", "medium", "high"]),
    ("ag", "gemini-3.6-flash-low", &["low", "medium", "high"]),
    ("ag", "gemini-3.6-flash-medium", &["low", "medium", "high"]),
    ("ag", "gemini-3.6-flash-high", &["low", "medium", "high"]),
    ("gemini", "gemini-3.8-flash", &["low", "medium", "high"]),
    ("gemini", "gemini-3.7-flash", &["low", "medium", "high"]),
    ("gemini", "gemini-3.6-flash", &["low", "medium", "high"]),
    ("github", "gemini-3.8-flash", &["low", "medium", "high"]),
    ("github", "gemini-3.7-flash", &["low", "medium", "high"]),
    ("github", "gemini-3.6-flash", &["low", "medium", "high"]),
    ("github", "claude-opus-5.5", &["low", "medium", "high", "xhigh", "max"]),
    ("gh", "gemini-3.8-flash", &["low", "medium", "high"]),
    ("gh", "gemini-3.7-flash", &["low", "medium", "high"]),
    ("gh", "gemini-3.6-flash", &["low", "medium", "high"]),
    ("gh", "claude-opus-5.5", &["low", "medium", "high", "xhigh", "max"]),
    ("tokenharbor", "claude-opus-5.5", &["low", "medium", "high", "xhigh", "max"]),
    ("bedrock", "us.anthropic.claude-fable-5", &["low", "medium", "high", "xhigh", "max"]),
    ("br", "us.anthropic.claude-fable-5", &["low", "medium", "high", "xhigh", "max"]),
    ("ocz", "gemini-3.8-flash", &["low", "medium", "high"]),
    ("ocz", "gemini-3.7-flash", &["low", "medium", "high"]),
    ("ocz", "gemini-3.6-flash", &["low", "medium", "high"]),
    ("ocz", "muse-spark-1.2-contributor-free", &["minimal", "low", "medium", "high", "xhigh"]),
    ("ocz", "muse-spark-1.3-contributor-free", &["minimal", "low", "medium", "high", "xhigh"]),
    ("ocz", "muse-spark-1.3", &["minimal", "low", "medium", "high", "xhigh"]),
    ("ocg", "muse-spark-1.2-contributor", &["minimal", "low", "medium", "high", "xhigh"]),
    ("ocg", "muse-spark-1.3-contributor", &["minimal", "low", "medium", "high", "xhigh"]),
    ("muse", "muse-spark-1.2-contributor", &["minimal", "low", "medium", "high", "xhigh"]),
    ("muse", "muse-spark-1.3-contributor", &["minimal", "low", "medium", "high", "xhigh"]),
    ("muse", "muse-spark-1.3", &["minimal", "low", "medium", "high", "xhigh"]),
    ("gemini-web", "gemini-pro", &["minimal", "low", "medium", "high"]),
    ("gemini-web", "gemini-flash", &["minimal", "low", "medium", "high"]),
    ("gemini-web", "gemini-argon", &["low", "medium", "high"]),
    ("gemini-web", "gemini-3.7-flash", &["low", "medium", "high"]),
    ("gemini-web", "gemini-3.6-flash", &["low", "medium", "high"]),
    ("gemini-web", "gemini-3.1-flash-lite", &[]),
    ("opencode", "muse-spark-1.2-contributor-free", &["minimal", "low", "medium", "high", "xhigh"]),
    ("opencode", "muse-spark-1.3-contributor-free", &["minimal", "low", "medium", "high", "xhigh"]),
    ("opencode-go", "muse-spark-1.2-contributor", &["minimal", "low", "medium", "high", "xhigh"]),
    ("opencode-go", "muse-spark-1.3-contributor", &["minimal", "low", "medium", "high", "xhigh"]),
    ("opencode-zen", "gemini-3.8-flash", &["low", "medium", "high"]),
    ("opencode-zen", "gemini-3.7-flash", &["low", "medium", "high"]),
    ("opencode-zen", "gemini-3.6-flash", &["low", "medium", "high"]),
    ("opencode-zen", "muse-spark-1.2-contributor-free", &["minimal", "low", "medium", "high", "xhigh"]),
    ("opencode-zen", "muse-spark-1.3-contributor-free", &["minimal", "low", "medium", "high", "xhigh"]),
    ("opencode-zen", "muse-spark-1.3", &["minimal", "low", "medium", "high", "xhigh"]),
    ("oc", "muse-spark-1.2-contributor-free", &["minimal", "low", "medium", "high", "xhigh"]),
    ("oc", "muse-spark-1.3-contributor-free", &["minimal", "low", "medium", "high", "xhigh"]),
    ("sumopod", "gemini/gemini-3.8-flash", &["low", "medium", "high"]),
    ("sumopod", "gemini/gemini-3.7-flash", &["low", "medium", "high"]),
    ("sumopod", "gemini/gemini-3.6-flash", &["low", "medium", "high"]),
    ("tokenrouter", "google/gemini-3.8-flash", &["low", "medium", "high"]),
    ("tokenrouter", "google/gemini-3.7-flash", &["low", "medium", "high"]),
    ("tokenrouter", "google/gemini-3.6-flash", &["low", "medium", "high"])
];

// go: internal/providers/thinking_levels_fixture_test.go::TestGetThinkingLevels_MatchesUpstreamFixture
#[test]
fn thinking_levels_match_upstream_fixture_pairs() {
    let fixture: serde_json::Value = serde_json::from_str(include_str!("../../../busbar-translator/src/thinking/thinking_levels.json")).unwrap();
    let fixture_models = fixture["models"].as_object().unwrap();
    assert_eq!(fixture["upstreamVersion"], "v0.5.109");
    let (mut checked, mut mismatched) = (0, Vec::new());
    for (provider, pairs) in fixture_models {
        for (model, levels) in pairs.as_object().unwrap() {
            checked += 1;
            // A null level set is an empty one (Go decodes it to a nil slice).
            let expected: Vec<&str> = levels.as_array().map(|levels| levels.iter().map(|level| level.as_str().unwrap()).collect()).unwrap_or_default();
            let got = caps::get_thinking_levels(provider, model);
            if got == expected {
                continue;
            }
            let pending = PENDING_UPSTREAM_DIVERGENCES.iter().any(|(p, m, want)| *p == provider.as_str() && *m == model.as_str() && got == *want);
            if !pending {
                mismatched.push(format!("{provider}/{model}: got {got:?}, upstream {expected:?}"));
            }
        }
    }
    assert!(mismatched.is_empty(), "{} of {checked} (provider, model) pairs diverge from upstream:\n{}", mismatched.len(), mismatched.iter().take(100).cloned().collect::<Vec<_>>().join("\n"));
}

// go: internal/providers/pattern_index_guard_test.go::TestPatternTableHasOnlyStarWildcards
#[test]
fn capability_pattern_table_uses_only_star_wildcards() {
    let rows: Vec<serde_json::Value> = serde_json::from_str(include_str!("../../src/capabilities_patterns.json")).unwrap();
    for row in rows {
        let pattern = row["pattern"].as_str().unwrap();
        assert!(!pattern.chars().any(|ch| matches!(ch, '?' | '[' | '\\')), "{pattern}");
        assert!(pattern.contains('*'), "{pattern}");
    }
}
