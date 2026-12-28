use busbar_chat::attempt::resolve_provider_auth_token;

// go: internal/handlers/chat/kimchi_handler_test.go::TestKimchi_DualAuth_APIKeySupport
#[test]
fn kimchi_auth_accepts_api_key_credentials() {
    assert_eq!(resolve_provider_auth_token("kimchi", "sk-kimchi-direct-key-12345", "", None), "sk-kimchi-direct-key-12345");
}

// go: internal/handlers/chat/kimchi_handler_test.go::TestKimchi_DualAuth_OAuthSupport
#[test]
fn kimchi_auth_accepts_oauth_credentials() {
    assert_eq!(resolve_provider_auth_token("kimchi", "", "oauth-kimchi-token-67890", None), "oauth-kimchi-token-67890");
}
