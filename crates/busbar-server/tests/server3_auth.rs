#[path = "it/common.rs"]
mod common;

use axum::{body::Body, extract::ConnectInfo, http::{Method, Request}};
use common::Env;
use serde_json::{Value, json};
use std::net::SocketAddr;

async fn local_setup(env: &Env, payload: &Value) -> common::Res {
    let mut request = Request::builder()
        .method(Method::POST)
        .uri("/api/setup")
        .header("content-type", "application/json")
        .header("host", "localhost")
        .header("origin", "http://localhost")
        .body(Body::from(serde_json::to_vec(payload).expect("setup request JSON")))
        .expect("setup request");
    request
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 30000))));
    env.send(request).await
}

#[tokio::test]
async fn setup_wizard_rejects_short_password() {
    let env = Env::new();
    let response = local_setup(&env, &json!({"password":"short"})).await;
    response.assert_status(400);
}

// go: internal/integration/setup_wizard_test.go::TestSetupWizardPersonalModeHidesSurfaces
#[tokio::test]
async fn setup_wizard_personal_mode_hides_operator_navigation() {
    let env = Env::new();
    let setup = local_setup(&env, &json!({"password":"first-run-password","advancedMode":false})).await;
    setup.assert_status(200);
    let cookie = setup
        .headers
        .get("set-cookie")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    let token = cookie.split(';').next().unwrap_or_default();
    let settings = env
        .req(axum::http::Method::GET, "/api/settings")
        .no_auth()
        .header("cookie", token)
        .send()
        .await;
    settings.assert_status(200);
    let hidden = settings.json()["navVisibility"]["hidden"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(hidden.iter().any(|entry| entry == "plans"));
    assert!(hidden.iter().any(|entry| entry == "jailbreak"));
    assert!(!hidden.iter().any(|entry| entry == "token-saver"));
    env.req(axum::http::Method::GET, "/api/plans")
        .no_auth()
        .header("cookie", token)
        .send()
        .await
        .assert_status(200);
}

#[tokio::test]
async fn setup_wizard_advanced_mode_does_not_write_navigation_hides() {
    let env = Env::new();
    let setup = local_setup(&env, &json!({"password":"first-run-password","advancedMode":true})).await;
    setup.assert_status(200);
    let cookie = setup
        .headers
        .get("set-cookie")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    let token = cookie.split(';').next().unwrap_or_default();
    let settings = env
        .req(axum::http::Method::GET, "/api/settings")
        .no_auth()
        .header("cookie", token)
        .send()
        .await;
    settings.assert_status(200);
    assert!(settings.json()["navVisibility"].is_null());
}

#[tokio::test]
async fn setup_wizard_skip_password_disables_login() {
    let env = Env::new();
    let response = local_setup(&env, &json!({"skipPassword":true})).await;
    response.assert_status(200);
    assert_eq!(response.json()["success"], true);
    assert_eq!(response.json()["passwordSkipped"], true);
    let settings = env
        .req(axum::http::Method::GET, "/api/settings")
        .no_auth()
        .send()
        .await;
    settings.assert_status(200);
    assert_eq!(settings.json()["requireLogin"], false);
    assert_eq!(settings.json()["hasPassword"], false);
    let status = env
        .req(axum::http::Method::GET, "/api/auth/status")
        .no_auth()
        .send()
        .await;
    status.assert_status(200);
    assert_eq!(status.json()["requireLogin"], false);
}

#[tokio::test]
async fn setup_wizard_refuses_when_initial_password_is_configured() {
    let env =
        Env::with_config(|config| config.initial_password = Some("configured-password".into()));
    let post = local_setup(&env, &json!({"password":"first-run-password"})).await;
    post.assert_status(403);
    let get = env
        .req(axum::http::Method::GET, "/api/setup")
        .no_auth()
        .send()
        .await;
    assert_eq!(get.json()["status"], false);
}

// go: internal/integration/security_lockout_route_test.go::TestDashboardSecurityLockoutsRejectEngineAPIKey
#[tokio::test]
async fn lockout_management_rejects_engine_api_key() {
    let env = Env::new();
    let response = env.req(axum::http::Method::GET, "/api/security/lockouts").api_key(&env.api_key).send().await;
    response.assert_status(401);
}

// go: internal/integration/security_lockout_route_test.go::TestDashboardSecurityLockoutsRouteIsMounted
#[tokio::test]
async fn lockout_routes_are_mounted_for_dashboard_auth() {
    let env = Env::new();
    let token = busbar_auth::load_or_create_secret(&env.dir.path().join("auth/cli-secret"), 32)
        .expect("cli secret");
    let machine =
        busbar_auth::load_or_create_secret(&env.dir.path().join("machine-id"), 16).expect("machine ID");
    let cli_token = busbar_auth::derive_cli_token(&machine, &token);
    let get = env
        .req(axum::http::Method::GET, "/api/security/lockouts")
        .no_auth()
        .header(busbar_auth::CLI_TOKEN_HEADER, &cli_token)
        .send()
        .await;
    assert_ne!(get.status, 404, "GET lockout route must be registered");
    get.assert_status(200);
    let post = env
        .req(axum::http::Method::POST, "/api/security/lockouts")
        .no_auth()
        .header(busbar_auth::CLI_TOKEN_HEADER, &cli_token)
        .json(&json!({"action":"nonsense"}))
        .send()
        .await;
    assert_ne!(post.status, 404, "POST lockout route must be registered");
    post.assert_status(400);
}

// go: internal/handlers/dashboard/setup_test.go::TestHandleAuthStatus_ReportsRequestIsLocal
#[tokio::test]
async fn auth_status_reports_request_is_local() {
    let env = Env::new();
    for (peer, want) in [([127, 0, 0, 1], true), ([192, 0, 2, 10], false)] {
        let mut request = Request::builder()
            .method(Method::GET)
            .uri("/api/auth/status")
            .body(Body::empty())
            .expect("status request");
        request
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from((peer, 51000))));
        let status = env.send(request).await;
        status.assert_status(200);
        assert_eq!(status.json()["requestIsLocal"], want, "peer {peer:?}");
    }
}
