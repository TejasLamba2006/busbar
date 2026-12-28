use super::{device_poll, device_start};
use crate::test_support::{serve, test_state};
use axum::{
    Router,
    http::StatusCode,
    routing::{get, post},
};
use serde_json::{Value, json};

fn console_router(token: &'static str, user: &'static str, orgs: &'static str) -> Router {
    Router::new()
        .route("/auth/device/code", post(|| async {
            axum::Json(json!({"device_code":"oc-device-1","user_code":"WXYZ-1234","verification_uri":"/console/device","verification_uri_complete":"/console/device?code=WXYZ-1234","expires_in":900,"interval":3}))
        }))
        .route("/auth/device/token", post(move |headers: axum::http::HeaderMap, axum::extract::Json(request): axum::extract::Json<Value>| async move {
            assert_eq!(headers.get("user-agent").and_then(|v|v.to_str().ok()), Some("opencode/1.18.31"));
            assert_eq!(request["grant_type"], "urn:ietf:params:oauth:grant-type:device_code");
            assert_eq!(request["device_code"], "oc-device-1");
            assert_eq!(request["client_id"], "opencode-cli");
            let parsed: Value = serde_json::from_str(token).unwrap();
            (if parsed.get("error").is_some() { StatusCode::BAD_REQUEST } else { StatusCode::OK }, axum::Json(parsed))
        }))
        .route("/api/user", get(move |headers: axum::http::HeaderMap| async move {
            assert_eq!(headers.get("authorization").and_then(|v|v.to_str().ok()), Some("Bearer oc-access-1"));
            axum::Json(serde_json::from_str::<Value>(user).unwrap())
        }))
        .route("/api/orgs", get(move || async move { axum::Json(serde_json::from_str::<Value>(orgs).unwrap()) }))
}

// go: internal/handlers/oauth/device_opencode_test.go::TestOpencodeConsoleStart_mapsDeviceGrant
#[tokio::test]
async fn start_maps_device_grant() {
    let origin = serve(console_router("{}", "{}", "[]")).await;
    let (state, _dir) = test_state();
    let out = device_start::opencode_start_at(&state, &origin)
        .await
        .expect("device code start");
    assert_eq!(out["device_code"], "oc-device-1");
    assert_eq!(out["user_code"], "WXYZ-1234");
    assert_eq!(out["verification_uri"], format!("{origin}/console/device"));
    assert_eq!(
        out["verification_uri_complete"],
        format!("{origin}/console/device?code=WXYZ-1234")
    );
    assert_eq!(out["expires_in"], 900);
    assert_eq!(out["interval"], 3);
    assert_eq!(out["session"], json!({}));
    assert_eq!(
        device_start::absolute_console_url_at("https://opencode.ai", ""),
        ""
    );
}

// go: internal/handlers/oauth/device_opencode_test.go::TestOpencodeConsoleStart_resolvesRelativeVerificationURI
#[tokio::test]
async fn start_resolves_relative_verification_path() {
    let out = device_start::absolute_console_url_at("https://opencode.ai", "/console/device");
    assert_eq!(out, "https://opencode.ai/console/device");
}

// go: internal/handlers/oauth/device_opencode_test.go::TestOpencodeConsoleStart_rejectsIncompleteResponse
#[tokio::test]
async fn start_requires_device_credentials() {
    for data in [
        json!({"user_code":"WXYZ-1234","verification_uri":"https://x"}),
        json!({"device_code":"oc-device-1","verification_uri":"https://x"}),
        json!({"device_code":"oc-device-1","user_code":"WXYZ-1234"}),
    ] {
        let origin = serve(Router::new().route(
            "/auth/device/code",
            post(move || async move { axum::Json(data.clone()) }),
        ))
        .await;
        let (state, _dir) = test_state();
        assert!(
            device_start::opencode_start_at(&state, &origin)
                .await
                .is_err()
        );
    }
}

// go: internal/handlers/oauth/device_opencode_test.go::TestOpencodeConsoleStart_surfacesHTTPError
#[tokio::test]
async fn start_surfaces_http_failure() {
    let router = Router::new().route(
        "/auth/device/code",
        post(|| async {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                axum::Json(json!({"error":{"message":"device authorization disabled"}})),
            )
        }),
    );
    let origin = serve(router).await;
    let (state, _dir) = test_state();
    let error = device_start::opencode_start_at(&state, &origin)
        .await
        .expect_err("HTTP failure");
    assert!(
        error.contains("HTTP 500") && error.contains("device authorization disabled"),
        "{error}"
    );
}

// go: internal/handlers/oauth/device_opencode_test.go::TestOpencodeConsolePoll_pendingThenAuthorized
#[tokio::test]
async fn poll_pending_then_authorized() {
    let server = serve(console_router(
        r#"{"error":"authorization_pending"}"#,
        r#"{"id":"user-9","email":"dev@example.com"}"#,
        r#"[{"id":"org-1","name":"Zeta"},{"id":"org-2","name":"Alpha"}]"#,
    ))
    .await;
    let (state, _dir) = test_state();
    let pending = device_poll::opencode_at(&state, &server, "oc-device-1")
        .await
        .err()
        .expect("first poll pending");
    assert!(pending.contains("authorization_pending"));
    let server = serve(console_router(
        r#"{"access_token":"oc-access-1","refresh_token":"oc-refresh-1","expires_in":3600}"#,
        r#"{"id":"user-9","email":"dev@example.com"}"#,
        r#"[{"id":"org-1","name":"Zeta"},{"id":"org-2","name":"Alpha"}]"#,
    ))
    .await;
    let tokens = device_poll::opencode_at(&state, &server, "oc-device-1")
        .await
        .expect("authorized grant");
    assert_eq!(
        (
            tokens.access.as_str(),
            tokens.refresh.as_str(),
            tokens.email.as_str(),
            tokens.expires_in
        ),
        ("oc-access-1", "oc-refresh-1", "dev@example.com", 3600)
    );
    assert_eq!(tokens.extra["accountId"], "user-9");
    assert_eq!(tokens.extra["orgId"], "org-2");
    assert_eq!(tokens.extra["orgName"], "Alpha");
}

// go: internal/handlers/oauth/device_opencode_test.go::TestOpencodeConsolePoll_orgIDFromTokenAnswer
#[tokio::test]
async fn poll_pins_token_org() {
    let server = serve(console_router(
        r#"{"access_token":"oc-access-1","org_id":"org-9"}"#,
        r#"{"id":"user-9","email":"dev@example.com"}"#,
        r#"[{"id":"org-1","name":"Alpha"},{"id":"org-9","name":"Zeta"}]"#,
    ))
    .await;
    let (state, _dir) = test_state();
    let tokens = device_poll::opencode_at(&state, &server, "oc-device-1")
        .await
        .expect("authorized org grant");
    assert_eq!(tokens.extra["orgId"], "org-9");
    assert_eq!(tokens.extra["orgName"], "Zeta");
}

// go: internal/handlers/oauth/device_opencode_test.go::TestOpencodeConsolePoll_orgsEnvelope
#[tokio::test]
async fn poll_accepts_org_envelope() {
    let server = serve(console_router(
        r#"{"access_token":"oc-access-1"}"#,
        r#"{"id":"user-9","email":"dev@example.com"}"#,
        r#"{"orgs":[{"id":"org-1","name":"Alpha"}]}"#,
    ))
    .await;
    let (state, _dir) = test_state();
    let tokens = device_poll::opencode_at(&state, &server, "oc-device-1")
        .await
        .expect("authorized org envelope grant");
    assert_eq!(tokens.extra["orgId"], "org-1");
}

// go: internal/handlers/oauth/device_opencode_test.go::TestOpencodeConsolePoll_memberFailureKeepsGrant
#[tokio::test]
async fn poll_keeps_grant_when_member_fails() {
    let router = Router::new()
        .route(
            "/auth/device/token",
            post(|| async {
                axum::Json(json!({"access_token":"oc-access-1","refresh_token":"oc-refresh-1"}))
            }),
        )
        .route(
            "/api/user",
            get(|| async { (StatusCode::INTERNAL_SERVER_ERROR, "failed") }),
        )
        .route(
            "/api/orgs",
            get(|| async { (StatusCode::INTERNAL_SERVER_ERROR, "failed") }),
        );
    let origin = serve(router).await;
    let (state, _dir) = test_state();
    let tokens = device_poll::opencode_at(&state, &origin, "oc-device-1")
        .await
        .expect("grant survives optional identity failure");
    assert_eq!(tokens.access, "oc-access-1");
    assert!(tokens.email.is_empty());
    assert!(!tokens.extra.contains_key("accountId"));
    assert!(!tokens.extra.contains_key("orgId"));
}

// go: internal/handlers/oauth/device_opencode_test.go::TestOpencodeConsolePoll_terminalStates
#[tokio::test]
async fn poll_marks_terminal_states() {
    for error in ["expired_token", "access_denied", "invalid_grant"] {
        let router = Router::new().route(
            "/auth/device/token",
            post(move || async move { axum::Json(json!({"error":error})) }),
        );
        let origin = serve(router).await;
        let (state, _dir) = test_state();
        let result = device_poll::opencode_at(&state, &origin, "oc-device-1").await;
        assert!(result.err().unwrap().contains(error));
    }
}

// go: internal/handlers/oauth/device_opencode_test.go::TestOpencodeConsolePoll_networkFailureStaysPending
#[tokio::test]
async fn poll_network_failure_stays_pending() {
    let (state, _dir) = test_state();
    let result = device_poll::opencode_at(&state, "http://127.0.0.1:1", "oc-device-1").await;
    assert!(
        result
            .err()
            .expect("network failures stay pending")
            .contains("authorization_pending")
    );
}

// go: internal/handlers/oauth/device_opencode_test.go::TestHandleDevicePoll_opencodeConsoleSavesConnection
#[tokio::test]
async fn poll_handler_routes_known_providers() {
    let router = Router::new().route("/auth/device/token", post(|| async { axum::Json(json!({"access_token":"oc-access-1","refresh_token":"oc-refresh-1","expires_in":3600})) }))
        .route("/api/user", get(|| async { axum::Json(json!({"id":"user-9","email":"dev@example.com"})) }))
        .route("/api/orgs", get(|| async { axum::Json(json!([{"id":"org-1","name":"Alpha"}])) }));
    let origin = serve(router).await;
    let (state, _dir) = test_state();
    let tokens = device_poll::opencode_at(&state, &origin, "oc-device-1")
        .await
        .expect("token grant saved");
    let (id, name, email) = super::save_connection(&state, "opencode-go", tokens).await;
    assert_eq!(name, "dev@example.com");
    assert_eq!(email, "dev@example.com");
    let row = state
        .repo
        .get_provider_connection_by_id(&id)
        .unwrap()
        .unwrap();
    let data: Value = serde_json::from_str(&row.data).unwrap();
    assert_eq!(data["apiKey"], "oc-access-1");
    assert_eq!(data["refreshToken"], "oc-refresh-1");
    assert_eq!(data["providerSpecificData"]["orgId"], "org-1");
    assert!(data["expiresAt"].as_str().is_some());
}
