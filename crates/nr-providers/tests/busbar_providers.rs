//! The providers generated from Busbar (`scripts/busbar_providers.mjs`) send a chat request exactly as
//! Busbar's own executor does: same URL, same credential header, same static headers.
use nr_providers::registry::{self, AuthScheme};
use serde::Deserialize;

#[derive(Deserialize)]
struct Golden {
    #[serde(rename = "probeKey")]
    probe_key: String,
    providers: Vec<Provider>,
}

#[derive(Deserialize)]
struct Provider {
    id: String,
    url: Option<String>,
    #[serde(rename = "authHeader")]
    auth_header: String,
    #[serde(rename = "authValue")]
    auth_value: String,
    headers: Vec<(String, String)>,
    claude: Option<Lane>,
    responses: Option<Lane>,
    systemone: Option<Systemone>,
}

/// The Messages or Responses endpoint of a provider that serves all three wires (`transports[]`).
#[derive(Deserialize)]
struct Lane {
    url: String,
    #[serde(rename = "authHeader")]
    auth_header: String,
    #[serde(rename = "authValue")]
    auth_value: String,
}

#[derive(Deserialize)]
struct Systemone {
    url: String,
    path: Option<String>,
}

fn golden() -> Golden {
    serde_json::from_str(include_str!("fixtures/busbar_provider_golden.json")).expect("golden fixture")
}

#[test]
fn chat_request_matches_what_busbar_builds() {
    let golden = golden();
    assert!(golden.providers.len() > 100, "fixture lost its providers");
    for expected in &golden.providers {
        let id = &expected.id;
        let config = registry::get(id).unwrap_or_else(|| panic!("{id} is not registered"));
        assert_eq!(config.base_url, expected.url.as_deref(), "{id} url");

        // What nr-chat sends: the configured credential header (Authorization when none), then the static headers.
        let header = config.auth_header.unwrap_or("Authorization");
        let value = match config.auth_scheme.unwrap_or(AuthScheme::Bearer) {
            AuthScheme::Bearer => format!("Bearer {}", golden.probe_key),
            AuthScheme::Raw => golden.probe_key.clone(),
        };
        assert_eq!((header, value.as_str()), (expected.auth_header.as_str(), expected.auth_value.as_str()), "{id} auth");

        let sorted = |mut headers: Vec<(String, String)>| {
            headers.sort_by_key(|(name, _)| name.to_ascii_lowercase());
            headers
        };
        let ours = config.static_headers.iter().map(|(n, v)| ((*n).to_owned(), (*v).to_owned())).collect();
        assert_eq!(sorted(ours), sorted(expected.headers.clone()), "{id} static headers");

        // The lane a client of that wire is served on; its credential header is the lane's own.
        let value = |scheme: Option<AuthScheme>| match scheme.unwrap_or(AuthScheme::Bearer) {
            AuthScheme::Bearer => format!("Bearer {}", golden.probe_key),
            AuthScheme::Raw => golden.probe_key.clone(),
        };
        match &expected.claude {
            Some(lane) => {
                assert_eq!(config.claude_messages_url, Some(lane.url.as_str()), "{id} messages url");
                let header = config.claude_auth_header.or(config.auth_header).unwrap_or("Authorization");
                let scheme = config.claude_auth_scheme.or(config.auth_scheme);
                assert_eq!((header, value(scheme).as_str()), (lane.auth_header.as_str(), lane.auth_value.as_str()), "{id} messages auth");
            }
            None if config.format != Some(registry::ProviderFormat::Claude) => assert!(config.claude_messages_url.is_none(), "{id} messages url"),
            None => {}
        }
        match &expected.responses {
            Some(lane) => {
                assert_eq!(config.responses_url, Some(lane.url.as_str()), "{id} responses url");
                assert_eq!((header, value(config.auth_scheme).as_str()), (lane.auth_header.as_str(), lane.auth_value.as_str()), "{id} responses auth");
            }
            None => assert!(config.responses_url.is_none(), "{id} responses url"),
        }

        match &expected.systemone {
            Some(systemone) => {
                assert_eq!(config.systemone_url, Some(systemone.url.as_str()), "{id} systemone url");
                assert_eq!(config.systemone_path, systemone.path.as_deref(), "{id} systemone path");
            }
            None => assert!(config.systemone_url.is_none(), "{id} systemone url"),
        }
    }
}

#[test]
fn generated_providers_have_metadata_models_and_a_registry_row() {
    for expected in &golden().providers {
        let id = expected.id.as_str();
        assert!(registry::get_metadata(id).is_some_and(|meta| meta.id == id), "{id} metadata");
    }
    // A Go-ported provider keeps its own row.
    assert_eq!(registry::get("deepseek").and_then(|config| config.base_url), Some("https://api.deepseek.com/chat/completions"));
    assert_eq!(registry::resolve_alias("ds"), "deepseek");
}

#[test]
fn claude_wire_providers_name_their_messages_endpoint() {
    for id in ["kimi-coding-apikey", "lumosel", "tabitoken", "zai"] {
        let config = registry::get(id).unwrap_or_else(|| panic!("{id} is not registered"));
        assert_eq!(config.format, Some(registry::ProviderFormat::Claude), "{id}");
        assert_eq!(config.claude_messages_url, config.base_url, "{id}");
        assert_eq!(config.auth_header, Some("x-api-key"), "{id}");
    }
}

#[test]
fn generated_models_reach_the_catalog() {
    let models = nr_providers::models::provider_models_for("nano-gpt").expect("nano-gpt models");
    assert!(models.iter().any(|model| model == "gpt-4o-mini"));
    assert_eq!(nr_providers::models::provider_model_kind("nano-gpt", "typesafe/jev-1.13"), Some("systemone"));
    assert_eq!(nr_providers::models::provider_models_for("ts"), nr_providers::models::provider_models_for("typesafe"));
}

#[test]
fn providers_with_their_own_executor_keep_a_registry_row() {
    for id in ["agentrouter", "opendesign-go", "perch", "utim"] {
        assert!(registry::get(id).is_some(), "{id}");
    }
    assert!(registry::get("utim").is_some_and(|config| config.no_auth));
    assert_eq!(registry::resolve_alias("pc"), "perch");
    assert_eq!(registry::resolve_alias("ut"), "utim");
    // Busbar serves these from a real browser page, which Rust cannot drive.
    for id in ["qwen-web", "muse-web", "chatgpt-web"] {
        assert!(registry::get(id).is_none(), "{id} would be registered without an executor");
    }
}

#[test]
fn model_wires_and_upstream_ids_come_from_busbar() {
    use nr_providers::models::{WireFormat, get_model_formats, provider_model_upstream_id};
    let formats = get_model_formats("agentrouter", "gpt-6-astra").expect("declared wires");
    assert_eq!(formats.target_format, WireFormat::OpenAiResponses);
    assert!(!formats.supports_format(WireFormat::OpenAi));
    assert_eq!(get_model_formats("agentrouter", "claude-opus-5").map(|f| f.target_format), Some(WireFormat::Claude));
    assert!(get_model_formats("agentrouter", "some-new-model").is_none());
    assert_eq!(provider_model_upstream_id("perch", "claude-opus-5.5"), "anthropic-claude-opus-5-5");
    assert_eq!(provider_model_upstream_id("perch", "promo-model"), "promo-model");
    assert_eq!(provider_model_upstream_id("pc", "hy4-flash-starter"), "opencode-hy4-flash-free");
}

#[test]
fn sarvam_serves_speech_to_text() {
    let config = registry::get("sarvam").expect("sarvam");
    assert_eq!(config.stt_url, Some("https://api.sarvam.ai/speech-to-text"));
    assert!(registry::get_metadata("sarvam").is_some_and(|meta| meta.service_kinds.contains(&registry::ServiceKind::Stt)));
    assert_eq!(nr_providers::models::provider_model_kind("sarvam", "saarika:v2.5"), Some("stt"));
}

// Busbar 1.0.80: Agentastic and FreePi limits, thinking options and reserved prefixes.
#[test]
fn agentastic_and_free_pi_capabilities() {
    use nr_providers::caps::{get_capabilities_detail_for_model, get_thinking_levels};
    let opus = get_capabilities_detail_for_model("ast", "agentastic:opus");
    assert!(opus.reasoning && opus.thinking_format.as_deref() == Some("openai"));
    assert_eq!((opus.context_window, opus.max_output), (1_000_000, 128_000));
    let mimo = get_capabilities_detail_for_model("agentastic", "agentastic:xiaomi/mimo-v2.6-pro");
    assert_eq!((mimo.context_window, mimo.max_output), (1_048_576, 131_072));
    assert_eq!(get_thinking_levels("agentastic", "agentastic:opus"), ["none", "low", "medium", "high", "xhigh", "max"]);
    for (model, window) in [("particle", 850_000), ("deepseek-v4.1-flash-abliterated", 850_000), ("gpt-oss-20b", 131_072), ("brand-new", 262_144)] {
        let caps = get_capabilities_detail_for_model("fp", model);
        assert_eq!((caps.context_window, caps.max_output), (window, 32_768), "{model}");
    }
    for prefix in ["ast", "agentastic", "Agentastic-AI"] {
        assert!(nr_providers::aliases::is_reserved_provider_prefix(prefix), "{prefix}");
    }
}
