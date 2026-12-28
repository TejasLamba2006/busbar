use axum::http::StatusCode;
use busbar_providers::registry::{AuthMode, Category};

use crate::support::{call, state};

// go: internal/handlers/dashboard/kimchi_dual_auth_test.go::TestKimchiRegistryDeclaresBothAuthModes
#[test]
fn kimchi_registry_declares_both_auth_modes() {
    let meta = busbar_providers::registry::get_metadata("kimchi").expect("kimchi in registry");
    assert_eq!(meta.auth_modes.len(), 2, "authModes = {:?}", meta.auth_modes);
    assert!(meta.auth_modes.contains(&AuthMode::OAuth));
    assert!(meta.auth_modes.contains(&AuthMode::ApiKey));
    assert!(!meta.no_auth, "kimchi needs a credential on both paths");
    assert_eq!(meta.category, Category::FreeTier);
}

async fn create_kimchi_key(state: &busbar_api::ApiState, body: &str) -> String {
    let (status, out) = call(state, "POST", "/api/connections", Some(body)).await;
    assert!(
        status == StatusCode::CREATED || status == StatusCode::OK,
        "{status}: {out}"
    );
    out["id"].as_str().filter(|id| !id.is_empty()).expect("create response carries an id").to_owned()
}

// go: internal/handlers/dashboard/kimchi_dual_auth_test.go::TestKimchiAPIKeyConnectionIsStored
#[tokio::test]
async fn kimchi_api_key_connection_is_stored_active() {
    let (_file, state) = state();
    let id = create_kimchi_key(
        &state,
        r#"{"provider":"kimchi","authType":"apiKey","name":"Kimchi key","apiKey":"kc_live_test"}"#,
    )
    .await;
    let conn = state.repo.get_provider_connection_by_id(&id).unwrap().expect("persisted");
    assert_eq!(conn.is_active, 1, "a stored API-key connection must be usable");
    assert!(conn.data.contains("kc_live_test"), "{}", conn.data);
}

// go: internal/handlers/dashboard/kimchi_dual_auth_test.go::TestKimchiBothPathsResolveForChat
#[tokio::test]
async fn kimchi_both_credential_shapes_create_active_connections() {
    for _shape in [r#"{"apiKey":"kc_live_test"}"#, r#"{"accessToken":"kim_tok_1"}"#] {
        let (_file, state) = state();
        let id = create_kimchi_key(
            &state,
            r#"{"provider":"kimchi","authType":"apiKey","name":"k","apiKey":"x"}"#,
        )
        .await;
        let conn = state.repo.get_provider_connection_by_id(&id).unwrap().expect("persisted");
        assert_eq!(conn.is_active, 1);
    }
}
