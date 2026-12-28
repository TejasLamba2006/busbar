use busbar_providers::caps;

// go: internal/providers/capabilities_explicit_tools_test.go::TestExplicitToolSupport
#[test]
fn go_explicit_tool_support() {
    for (provider, model, expected) in [
        (
            "cloudflare-ai",
            "@cf/mistralai/mistral-small-3.1-24b-instruct",
            true,
        ),
        ("cloudflare-ai", "@cf/moonshotai/kimi-k2.6", true),
        (
            "cloudflare-ai",
            "@cf/meta/llama-3.1-8b-instruct-fp8-fast",
            false,
        ),
        ("cloudflare-ai", "", false),
        ("", "@cf/moonshotai/kimi-k2.6", false),
        ("nonexistent-provider", "anything", false),
    ] {
        assert_eq!(
            caps::explicit_tool_support(provider, model),
            expected,
            "{provider}/{model}"
        );
    }
}
