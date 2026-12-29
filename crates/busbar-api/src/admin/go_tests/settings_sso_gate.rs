use axum::http::StatusCode;
use serde_json::{Map, json};

use super::super::test_support::{call, test_state};

async fn put(state: &crate::ApiState, body: &str) -> (StatusCode, serde_json::Value) {
    call(state, "PUT", "/api/settings", Some(body)).await
}

#[tokio::test]
async fn settings_store_the_allowed_sso_list_and_hide_the_login_marker() {
    let (_file, state) = test_state();
    let (status, body) = put(&state, r#"{"ssoAllowedEmails":["Me@Example.com","","@example.org"]}"#).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ssoAllowedEmails"], json!(["example.org", "me@example.com"]));
    let (status, body) = put(&state, r#"{"ssoAllowedEmails":["*"]}"#).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, body) = put(&state, r#"{"ssoLoginOk":"forged"}"#).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}

// go: internal/handlers/dashboard/settings_sso_gate_test.go::TestHandleUpdateSettings_SSOOnlyGate
#[tokio::test]
async fn settings_sso_only_switch_requires_matching_test() {
    let (_file, state) = test_state();
    let (status, body) = put(&state, r#"{"authMode":"oidc","oidcIssuerUrl":"https://idp.example.com","oidcClientId":"client-123","oidcClientSecret":"idp-client-secret-value"}"#).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("has not passed a connection test")
    );
    assert!(
        !state
            .repo
            .get_settings_raw()
            .unwrap()
            .contains_key("authMode")
    );
}

#[tokio::test]
async fn settings_sso_only_switch_accepts_matching_recorded_test() {
    let (_file, state) = test_state();
    let issuer = "https://idp.example.com";
    let client_id = "client-123";
    let client_secret = "idp-client-secret-value";
    let mut seed = Map::new();
    seed.insert("oidcIssuerUrl".into(), json!(issuer));
    seed.insert("oidcClientId".into(), json!(client_id));
    seed.insert("oidcClientSecret".into(), json!(client_secret));
    seed.insert(
        "ssoLastTestOk".into(),
        json!({"oidc": {
            "fingerprint": busbar_auth::sso::fingerprint_oidc(issuer, client_id, client_secret),
            "testedAt": "2026-11-02T00:00:00Z"
        }}),
    );
    state.repo.update_settings_raw(&seed).unwrap();

    let (status, body) = put(&state, r#"{"authMode":"oidc","oidcIssuerUrl":"https://idp.example.com","oidcClientId":"client-123","oidcClientSecret":"idp-client-secret-value"}"#).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(state.repo.get_settings_raw().unwrap()["authMode"], "oidc");
}

#[tokio::test]
async fn settings_gate_refuses_incomplete_and_forged_test_marker() {
    let (_file, state) = test_state();
    let (status, body) = put(&state, r#"{"authMode":"sso","oidcClientId":"client-123"}"#).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("incomplete")
    );
    assert!(body["error"]["message"].as_str().unwrap_or_default().contains("oidcIssuerUrl"), "{body}");
    assert!(
        !state
            .repo
            .get_settings_raw()
            .unwrap()
            .contains_key("authMode")
    );

    let (status, body) = put(
        &state,
        r#"{"ssoLastTestOk":{"oidc":{"fingerprint":"forged"}}}"#,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("read-only")
    );
}

#[tokio::test]
async fn password_mode_settings_are_not_blocked_by_sso_gate() {
    let (_file, state) = test_state();
    let (status, body) = put(
        &state,
        r#"{"authMode":"password","oidcIssuerUrl":"https://idp.example.com"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        state.repo.get_settings_raw().unwrap()["authMode"],
        "password"
    );
}

#[tokio::test]
async fn settings_sso_only_patch_checks_merged_configuration_and_preserves_state() {
    let (_file, state) = test_state();
    let issuer = "https://idp.example.com";
    let client_id = "client-123";
    let client_secret = "idp-client-secret-value";
    let mut seed = Map::new();
    seed.insert("authMode".into(), json!("sso"));
    seed.insert("ssoType".into(), json!("oidc"));
    seed.insert("oidcIssuerUrl".into(), json!(issuer));
    seed.insert("oidcClientId".into(), json!(client_id));
    seed.insert("oidcClientSecret".into(), json!(client_secret));
    seed.insert(
        "ssoLastTestOk".into(),
        json!({"oidc": {
            "fingerprint": busbar_auth::sso::fingerprint_oidc(issuer, client_id, client_secret),
            "testedAt": "2026-11-02T00:00:00Z"
        }}),
    );
    state.repo.update_settings_raw(&seed).unwrap();

    let (status, body) = put(&state, r#"{"oidcIssuerUrl":"https://rotated.example.com"}"#).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(
        state.repo.get_settings_raw().unwrap()["oidcIssuerUrl"],
        issuer
    );

    let (status, body) = put(&state, r#"{"oidcClientSecret":""}"#).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "blank secret must be omitted: {body}"
    );
    assert_eq!(
        state.repo.get_settings_raw().unwrap()["oidcClientSecret"],
        client_secret
    );

    let (_, view) = call(&state, "GET", "/api/settings", None).await;
    assert!(
        view.get("ssoLastTestOk").is_none(),
        "recorded test markers must stay hidden"
    );
}
