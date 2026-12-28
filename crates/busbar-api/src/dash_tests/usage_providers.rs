use serde_json::Value;

use super::{call, seed_conn, test_state};

fn seed_usage_provider_conn(state: &crate::ApiState, id: &str, provider: &str) {
    seed_conn(state, id, provider, "apikey", id, &format!("sk-{id}"));
}

async fn get_usage_providers(state: &crate::ApiState) -> Value {
    let (status, body) = call(state, "GET", "/api/usage/providers", None).await;
    assert_eq!(status, 200, "{body}");
    body
}

// go: internal/handlers/dashboard/usage_hidden_provider_test.go::TestHandleGetUsageProviders_ExcludesHidden
#[tokio::test]
async fn handle_get_usage_providers_excludes_hidden() {
    let (_f, state) = test_state();
    // two visible, one canonical hidden (mimo-free), one alias hidden (mmf)
    for (id, provider, auth_type) in [
        ("c-openai", "openai", "apikey"),
        ("c-claude", "claude", "oauth"),
        ("c-mimo", "mimo-free", "apikey"),
        ("c-mmf", "mmf", "apikey"),
    ] {
        seed_conn(
            &state,
            id,
            provider,
            auth_type,
            id,
            &format!("sk-{provider}"),
        );
    }
    let body = get_usage_providers(&state).await;
    let providers = body["providers"].as_array().expect("providers");
    for p in providers {
        assert!(
            p["id"] != "mimo-free" && p["id"] != "mmf",
            "hidden provider {} should be excluded",
            p["id"]
        );
    }
    assert_eq!(
        providers.len(),
        2,
        "expected 2 visible providers: {providers:?}"
    );
}

// go: internal/handlers/dashboard/usage_providers_most_keys_test.go::TestHandleGetUsageProvidersNamesProviderWithMostActiveKeys
#[tokio::test]
async fn names_provider_with_most_active_keys() {
    let (_f, state) = test_state();
    for (id, provider) in [
        ("c-openai-1", "openai"),
        ("c-openai-2", "openai"),
        ("c-openai-3", "openai"),
        ("c-claude-1", "claude"),
        ("c-claude-2", "claude"),
    ] {
        seed_usage_provider_conn(&state, id, provider);
    }
    // An inactive key must not count toward its provider's total.
    state
        .repo
        .set_connection_active("c-claude-2", false)
        .unwrap();
    let body = get_usage_providers(&state).await;
    assert_eq!(
        body["providers"].as_array().map(Vec::len),
        Some(2),
        "providers list changed shape: {body}"
    );
    assert_eq!(body["mostKeysProvider"]["provider"], "openai");
    assert_eq!(
        body["mostKeysProvider"]["activeKeys"], 3,
        "inactive key excluded"
    );
}

// go: internal/handlers/dashboard/usage_providers_most_keys_test.go::TestHandleGetUsageProvidersMostKeysOmittedWithoutActiveKeys
#[tokio::test]
async fn most_keys_omitted_without_active_keys() {
    let (_f, state) = test_state();
    seed_usage_provider_conn(&state, "c-openai-1", "openai");
    state
        .repo
        .set_connection_active("c-openai-1", false)
        .unwrap();
    let body = get_usage_providers(&state).await;
    assert_eq!(
        body["providers"].as_array().map(Vec::len),
        Some(1),
        "{body}"
    );
    assert!(
        body.get("mostKeysProvider").is_none(),
        "no active keys must omit the aggregate: {body}"
    );
}

// go: internal/handlers/dashboard/usage_providers_most_keys_test.go::TestHandleGetUsageProvidersMostKeysTieBreaksFirstListed
#[tokio::test]
async fn most_keys_tie_breaks_first_listed() {
    let (_f, state) = test_state();
    seed_usage_provider_conn(&state, "c-openai-1", "openai");
    seed_usage_provider_conn(&state, "c-claude-1", "claude");
    let body = get_usage_providers(&state).await;
    assert_eq!(
        body["mostKeysProvider"]["provider"], body["providers"][0]["id"],
        "a tie must go to the first listed provider: {body}"
    );
    assert_eq!(body["mostKeysProvider"]["activeKeys"], 1);
}

// go: internal/handlers/dashboard/usage_providers_most_keys_test.go::TestHandleGetUsageProvidersMostKeysIgnoresHiddenProvider
#[tokio::test]
async fn most_keys_ignores_hidden_provider() {
    let (_f, state) = test_state();
    seed_usage_provider_conn(&state, "c-mimo-1", "mimo-free");
    seed_usage_provider_conn(&state, "c-mimo-2", "mimo-free");
    seed_usage_provider_conn(&state, "c-openai-1", "openai");
    let body = get_usage_providers(&state).await;
    assert_eq!(
        body["mostKeysProvider"]["provider"], "openai",
        "a hidden provider must never win the aggregate: {body}"
    );
    assert_eq!(body["mostKeysProvider"]["activeKeys"], 1);
}
