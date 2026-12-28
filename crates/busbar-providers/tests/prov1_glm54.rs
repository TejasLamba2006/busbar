use busbar_providers::{caps, models};

// go: internal/providers/capabilities_glm54_test.go::TestCatalog_GLM54AndNvidiaMinimaxM31Flash
#[test]
fn go_catalog_glm54_and_nvidia_minimax_m31_flash() {
    for (provider, model) in [
        ("glm", "glm-5.4"),
        ("glm-cn", "glm-5.4"),
        ("nvidia", "minimaxai/minimax-m3.1-flash"),
        ("commandcode", "zai-org/GLM-5.4"),
    ] {
        let catalog = models::provider_models_for(provider).unwrap_or(&[]);
        assert!(
            catalog.iter().any(|entry| entry == model),
            "missing {provider}/{model}"
        );
    }

    for provider in ["glm", "glm-cn"] {
        let got = caps::get_capabilities_detail_for_model(provider, "glm-5.4");
        assert_eq!((got.context_window, got.max_output), (1_000_000, 131_072));
        assert!(got.vision && got.video_input && got.pdf);
        assert_eq!(got.thinking_format.as_deref(), Some("zai"));
        assert!(!got.thinking_can_disable);
    }

    let catch_all = caps::get_capabilities_detail_for_model("glm", "glm-5");
    assert_eq!(catch_all.context_window, 200_000);
    assert!(catch_all.thinking_can_disable);

    let minimax = caps::get_capabilities_detail_for_model("nvidia", "minimaxai/minimax-m3.1-flash");
    assert!(minimax.tools && minimax.vision && minimax.reasoning);
    assert_eq!(minimax.thinking_format.as_deref(), Some("openai"));
    assert!(!minimax.thinking_can_disable);
    assert_eq!(
        (minimax.context_window, minimax.max_output),
        (262_144, 131_072)
    );

    let firecrawl = busbar_providers::registry::get("firecrawl").expect("firecrawl registry entry");
    assert_eq!(
        firecrawl.fetch_url,
        Some("https://api.firecrawl.dev/v2/scrape")
    );
    assert_eq!(firecrawl.base_url, Some("https://api.firecrawl.dev/v2"));
}
