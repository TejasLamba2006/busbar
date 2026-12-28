use busbar_providers::{models, models_list, registry};

// go: internal/providers/atlara_provider_test.go::TestAtlaraProvider_Config
#[test]
fn go_atlara_provider_config() {
    let config = registry::get("atlara").expect("atlara config");
    assert_eq!(
        config.base_url,
        Some("https://api.atlara.ai/v1/chat/completions")
    );
    assert_eq!(config.auth_header, Some("Authorization"));
    assert_eq!(config.auth_scheme, Some(registry::AuthScheme::Bearer));
}

// go: internal/providers/atlara_provider_test.go::TestAtlaraProvider_Registry
#[test]
fn go_atlara_provider_registry() {
    let metadata = registry::get_metadata("atlara").expect("atlara metadata");
    assert_eq!(metadata.category, registry::Category::ApiKey);
    assert_eq!(metadata.auth_type, Some(registry::AuthType::ApiKey));
    assert_eq!(metadata.website, Some("https://atlara.ai"));
    assert_eq!(
        metadata.models_fetcher,
        Some(registry::Fetcher {
            url: "https://api.atlara.ai/v1/models",
            kind: registry::FetcherKind::Openai,
        })
    );
    assert!(metadata.passthrough_models);
    assert!(!metadata.service_kinds.is_empty());
}

// go: internal/providers/atlara_provider_test.go::TestAtlaraProvider_Models
#[test]
fn go_atlara_provider_models() {
    let catalog = models::provider_models_for("atlara").expect("atlara model catalog");
    for model in ["DeepSeek-V4.1-Flash", "GLM-5.3"] {
        assert!(
            catalog.iter().any(|entry| entry == model),
            "missing {model}"
        );
    }
}

// go: internal/providers/atlara_provider_test.go::TestAtlaraProvider_LiveCatalog
#[test]
fn go_atlara_provider_live_catalog() {
    assert_eq!(
        models_list::models_list_url("atlara"),
        "https://api.atlara.ai/v1/models"
    );
    assert_eq!(registry::provider_alias("atlara"), "atlara");
}
