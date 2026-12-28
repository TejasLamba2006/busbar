mod common;

use common::{Fixture, Reply, call, fixture, spawn_mock};
use busbar_chat::access_policy::{KeyRef, RequestMemos, check_model_access};
use busbar_chat::resolution::{access_candidates, resolve_model};
use busbar_db::repo::{CreateApiKeyParams, MODEL_ACCESS_DENY_ALL};
use serde_json::json;

/// A repo whose only connections are the given providers, each pinning its advertised ids in
/// `enabledModels` (the source `/v1/models` publishes first), plus the wildcard-carrying combo.
fn seed_wildcard(combo_members: &[&str], conns: &[(&str, &[&str])]) -> Fixture {
    let f = fixture();
    for (provider, advertised) in conns {
        let data =
            json!({"apiKey": "sk-wildcard", "providerSpecificData": {"enabledModels": advertised}});
        f.insert_conn(provider, &format!("conn-{provider}"), 0, &data.to_string());
    }
    f.combo("wildcard-combo", combo_members, "fallback");
    f
}

// go: internal/handlers/chat/wildcard_test.go::TestWildcardMemberRoutesUnregisteredBareModel
#[test]
fn wildcard_member_routes_unregistered_bare_model() {
    let f = seed_wildcard(&["zai/*"], &[("zai", &["glm-9"])]);
    let target =
        resolve_model(&f.state, "glm-9").expect("wildcard member should catch the unregistered id");
    assert_eq!(
        (target.provider.as_str(), target.model.as_str()),
        ("zai", "glm-9")
    );
    assert_eq!(
        target.connection_id, "conn-zai",
        "wildcard resolution should pin the advertising connection"
    );
}

// go: internal/handlers/chat/wildcard_test.go::TestWildcardMemberRequiresAdvertisedModel
#[test]
fn wildcard_member_requires_advertised_model() {
    let f = seed_wildcard(&["zai/*"], &[("zai", &["other-model"])]);
    assert!(
        resolve_model(&f.state, "glm-9").is_err(),
        "wildcard must not forward an id the connection does not advertise"
    );
}

// go: internal/handlers/chat/wildcard_test.go::TestWildcardAnyMemberScansConnectedProviders
#[test]
fn wildcard_any_member_scans_connected_providers() {
    let f = seed_wildcard(&["*"], &[("zai", &["glm-9"]), ("groq", &["llama-9"])]);
    for (model, want_provider) in [("glm-9", "zai"), ("llama-9", "groq")] {
        let target = resolve_model(&f.state, model)
            .unwrap_or_else(|error| panic!("bare * member: {model}: {error}"));
        assert_eq!(
            (target.provider.as_str(), target.model.as_str()),
            (want_provider, model)
        );
    }
}

// go: internal/handlers/chat/wildcard_test.go::TestRegisteredMemberBeatsWildcardMember
#[test]
fn registered_member_beats_wildcard_member() {
    let f = seed_wildcard(&["zai/*"], &[("zai", &["glm-9", "registered-model"])]);
    f.repo
        .set_kv("modelAliases", "glm-9", r#""zai/registered-model""#)
        .expect("alias");
    let target = resolve_model(&f.state, "glm-9").expect("resolve");
    assert_eq!(
        target.model, "registered-model",
        "registered alias must beat the wildcard"
    );
}

// go: internal/handlers/chat/wildcard_test.go::TestProviderFallbackBeatsWildcardMember
#[test]
fn provider_fallback_beats_wildcard_member() {
    let f = seed_wildcard(
        &["zai/*"],
        &[("zai", &["glm-9"]), ("openai", &["gpt-known"])],
    );
    let target = resolve_model(&f.state, "gpt-unknown-to-zai").expect("resolve");
    assert_eq!(
        target.provider, "openai",
        "openai fallback must beat the wildcard"
    );
}

// go: internal/handlers/chat/wildcard_test.go::TestWildcardResolvedIdFacesTheAllowlist
#[test]
fn wildcard_resolved_id_faces_the_allowlist() {
    let f = seed_wildcard(&["zai/*"], &[("zai", &["glm-9"])]);
    let candidates = access_candidates(&f.state, "glm-9");
    assert!(
        candidates.contains(&"zai/glm-9".to_owned()),
        "wildcard-resolved spelling missing from access candidates: {candidates:?}"
    );
    f.repo
        .create_api_key(CreateApiKeyParams {
            id: "1".into(),
            key: "sk-wildcard-key".into(),
            name: None,
            machine_id: None,
            key_display: None,
            token_quota: 0,
            context_limit: 0,
        })
        .expect("key");
    let key = KeyRef {
        id: "1".into(),
        plan_id: None,
    };
    f.repo
        .set_allowed_models("1", &["zai/*".to_owned()])
        .expect("allowlist");
    // The allowlist memo is per request by design, so every policy is read on a fresh request.
    let check = |model: &str| {
        check_model_access(
            &f.repo,
            &RequestMemos::default(),
            Some(&key),
            model,
            &access_candidates(&f.state, model),
        )
    };
    assert!(
        check("glm-9").is_ok(),
        "allowlist zai/* should admit the wildcard-resolved id"
    );
    f.repo
        .set_allowed_models("1", &[MODEL_ACCESS_DENY_ALL.to_owned()])
        .expect("deny all");
    assert!(
        check("glm-9").is_err(),
        "the deny-all sentinel must still deny a wildcard-resolved id"
    );
}

// go: internal/handlers/chat/wildcard_test.go::TestWildcardMemberDispatchesLiteralId
#[tokio::test]
async fn wildcard_member_dispatches_literal_id() {
    let upstream = spawn_mock(|_, _| Reply::ok("hi")).await;
    let f = fixture();
    // The advertising connection that sorts first is the one with a reachable base URL.
    f.insert_conn(
        "groq",
        "conn-groq",
        10,
        &json!({"apiKey": "sk-wildcard", "providerSpecificData": {"enabledModels": ["llama-9"]}})
            .to_string(),
    );
    f.insert_conn(
        "groq",
        "conn-groq2",
        1,
        &json!({"apiKey": "sk-wildcard", "baseUrl": upstream.url, "allowPrivateNetworking": true, "providerSpecificData": {"enabledModels": ["llama-9"]}}).to_string(),
    );
    f.combo("wildcard-combo", &["groq/*"], "fallback");
    let (status, _, body) = call(&f.app(), "/chat/completions", &common::chat("llama-9")).await;
    assert_eq!(status, 200, "wildcard dispatch should answer 200: {body}");
    assert_eq!(
        upstream.bodies.lock()[0]["model"],
        "llama-9",
        "upstream must receive the literal id"
    );
}
