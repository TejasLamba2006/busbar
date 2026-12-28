use busbar_chat::attempt::resolve_provider_auth_token;

// go: internal/handlers/chat/kiro_token_test.go::TestResolveProviderAuthToken_Kiro
#[test]
fn kiro_auth_method_selects_the_credential_sent_upstream() {
    let cases = [
        ("kiro", "stale-api-key", "valid-access-token", Some("imported"), "valid-access-token"),
        ("kiro", "stale-api-key", "valid-access-token", Some("builder-id"), "valid-access-token"),
        ("kiro", "kc-real-key", "ignored-token", Some("api_key"), "kc-real-key"),
        ("kiro", "", "only-token", None, "only-token"),
        ("kiro", "only-key", "", None, "only-key"),
        ("kiro", "", "", None, ""),
        ("codex", "sk-key", "token", None, "sk-key"),
        // Go `accessTokenOnlyProviders`: the apiKey there is only a copy a refresh may not have rotated.
        ("antigravity", "stale-copy", "fresh-token", None, "fresh-token"),
        ("gemini-cli", "stale-copy", "fresh-token", None, "fresh-token"),
        ("agy-acp", "stale-copy", "fresh-token", None, "fresh-token"),
        ("agy-acp", "only-key", "", None, "only-key"),
    ];
    for (provider, api_key, access_token, auth_method, expected) in cases {
        assert_eq!(
            resolve_provider_auth_token(provider, api_key, access_token, auth_method),
            expected,
            "provider={provider}, auth_method={auth_method:?}"
        );
    }
}
