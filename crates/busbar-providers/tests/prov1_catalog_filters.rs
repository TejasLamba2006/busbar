use busbar_providers::{models, registry};

// go: internal/providers/cline_identity_test.go::TestClineIdentityHeaders
#[test]
fn cline_identity_headers() {
    let headers = registry::cline_identity_headers(
        "1.2.3",
        "linux",
        "v1.23.4",
        &std::collections::BTreeMap::new(),
    );
    for (key, want) in [
        ("HTTP-Referer", "https://cline.bot"),
        ("X-Title", "Cline"),
        ("User-Agent", "9Router/1.2.3"),
        ("X-PLATFORM", "linux"),
        ("X-PLATFORM-VERSION", "v1.23.4"),
        ("X-CLIENT-TYPE", "9router"),
        ("X-CLIENT-VERSION", "1.2.3"),
        ("X-CORE-VERSION", "1.2.3"),
        ("X-IS-MULTIROOT", "false"),
    ] {
        assert_eq!(headers.get(key).map(String::as_str), Some(want), "{key}");
    }
    assert!(!headers.contains_key("Authorization"));
    let extra = std::collections::BTreeMap::from([("Accept".into(), "application/json".into())]);
    let headers = registry::cline_identity_headers("v", "linux", "v1", &extra);
    assert_eq!(
        headers.get("Accept").map(String::as_str),
        Some("application/json")
    );
}

// go: internal/providers/cline_identity_test.go::TestNodePlatformFor
#[test]
fn node_platform_for() {
    for (os, expected) in [
        ("windows", "win32"),
        ("darwin", "darwin"),
        ("linux", "linux"),
    ] {
        assert_eq!(registry::node_platform_for(os), expected);
    }
}

// go: internal/providers/catalog_filters_test.go::TestIsDiscoverableAntigravityModel
#[test]
fn go_is_discoverable_antigravity_model() {
    for (id, expected) in [
        ("gemini-3.1-flash", true),
        ("gemini-3.1-pro-high", true),
        ("gemini-9-ultra", true),
        ("gemini-3-pro-image-preview", false),
        ("gemini-3.1-flash-tts-preview", false),
        ("gemini-2.5-flash", false),
        ("gemini-3-pro-preview", false),
        ("chat_20706", false),
        ("tab_flash_lite_preview", false),
        ("some-model-image", false),
        ("text-embedding-004", false),
        ("veo-3", false),
        ("", false),
        ("   ", false),
        ("gemini-3-imagination", true),
    ] {
        assert_eq!(
            models::is_discoverable_antigravity_model(id),
            expected,
            "{id}"
        );
    }
}

// go: internal/providers/catalog_filters_test.go::TestGitHubCopilotChatHeaders
#[test]
fn go_github_copilot_chat_headers() {
    let headers = registry::github_copilot_chat_headers("", "");
    for (key, value) in [
        ("copilot-integration-id", "copilot-developer-cli"),
        ("openai-intent", "conversation-agent"),
        ("x-interaction-type", "conversation-user"),
        ("copilot-harness-id", "copilot-sdk"),
        ("x-github-api-version", registry::GITHUB_COPILOT_API_VERSION),
        ("Accept", "application/json"),
        ("Content-Type", "application/json"),
        ("X-Initiator", "user"),
    ] {
        assert_eq!(headers.get(key).map(String::as_str), Some(value), "{key}");
    }
    for absent in [
        "editor-plugin-version",
        "x-vscode-user-agent-library-version",
    ] {
        assert!(!headers.contains_key(absent), "unexpected {absent}");
    }
    assert_eq!(
        registry::github_copilot_machine_id(),
        registry::github_copilot_machine_id()
    );
}

// go: internal/providers/catalog_filters_test.go::TestGitHubCopilotCLIVersionOverride
#[test]
fn go_github_copilot_cli_version_override() {
    assert_eq!(
        registry::github_copilot_cli_version_string(),
        registry::GITHUB_COPILOT_CLI_VERSION
    );
}
