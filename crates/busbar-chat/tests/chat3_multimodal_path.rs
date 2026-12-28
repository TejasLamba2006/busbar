#[test]
// go: internal/handlers/chat/multimodal_test.go::TestMultimodalPathOpenRouterSpeech
fn openrouter_speech_endpoint_uses_provider_url() {
    let provider = busbar_providers::registry::get("openrouter").expect("OpenRouter registry entry");
    let url = provider.tts_url.map(str::to_owned).unwrap_or_else(|| {
        provider.base_url.expect("base URL").replace("/chat/completions", "/audio/speech")
    });
    assert_eq!(url, "https://openrouter.ai/api/v1/audio/speech");
}
