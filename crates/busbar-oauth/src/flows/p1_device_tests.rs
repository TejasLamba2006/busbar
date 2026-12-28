use super::{
    device_poll::QoderEndpoints, routes_with_endpoints, routes_with_qoder_endpoints, supported,
};
use crate::test_support::{serve, test_state};
use axum::{
    Router,
    body::{Body, Bytes},
    extract::State,
    http::{Request, StatusCode},
    routing::get,
};
use serde_json::Value;
use tower::ServiceExt;

async fn post(app: Router, uri: &str, body: &str) -> (StatusCode, Value) {
    let response = app
        .oneshot(
            Request::post(uri)
                .header("content-type", "application/json")
                .body(Body::from(body.to_owned()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 16 * 1024)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn app(origin: Option<String>) -> (Router, busbar_api::ApiState, tempfile::TempDir) {
    let (state, dir) = test_state();
    (
        routes_with_qoder_endpoints(state.clone(), QoderEndpoints { origin }),
        state,
        dir,
    )
}

fn opendesign_app(
    base: String,
    retry_delay: std::time::Duration,
) -> (Router, busbar_api::ApiState, tempfile::TempDir) {
    let (state, dir) = test_state();
    let endpoints = super::device_opendesign::OpenDesignEndpoints {
        api_base: base,
        retry_delay,
    };
    (
        routes_with_endpoints(state.clone(), QoderEndpoints::default(), endpoints),
        state,
        dir,
    )
}

// go: internal/handlers/oauth/device_opendesign_test.go::TestOpenDesignStart_mapsDeviceAuthorization
// go: internal/handlers/oauth/device_opendesign_test.go::TestOpenDesignStart_rejectsIncompleteResponse
#[tokio::test]
async fn opendesign_start_maps_authorization_fields_and_rejects_incomplete_response() {
    let upstream = Router::new().route("/cli/device-authorizations", axum::routing::post(|headers: axum::http::HeaderMap, body: Bytes| async move {
        assert_eq!(headers["user-agent"], "open-design-cli/1.0.0");
        let request: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(request["cliVersion"], "9router");
        assert_eq!(request["profile"], "prod");
        axum::Json(serde_json::json!({"deviceId":"dev-1","deviceSecret":"secret-1","activationUrl":"https://open-design.ai/activate","userCode":"ABCD-1234","expiresAt":(chrono::Utc::now()+chrono::Duration::minutes(10)).to_rfc3339(),"pollIntervalSeconds":3}))
    }));
    let base = serve(upstream).await;
    let (app, _, _dir) = opendesign_app(base, std::time::Duration::ZERO);
    let (status, result) = post(
        app,
        "/api/oauth/device/start",
        r#"{"provider":"opendesign"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["device_code"], "dev-1");
    assert_eq!(result["user_code"], "ABCD-1234");
    assert_eq!(
        result["verification_uri"],
        "https://open-design.ai/activate"
    );
    assert_eq!(
        result["verification_uri_complete"],
        "https://open-design.ai/activate"
    );
    assert_eq!(result["interval"], 3);
    assert!((540..=600).contains(&result["expires_in"].as_i64().unwrap()));
    assert_eq!(result["session"]["deviceSecret"], "secret-1");

    let incomplete = Router::new().route("/cli/device-authorizations", axum::routing::post(|| async {
        axum::Json(serde_json::json!({"deviceId":"dev-1","activationUrl":"https://open-design.ai/activate"}))
    }));
    let base = serve(incomplete).await;
    let (app, _, _dir) = opendesign_app(base, std::time::Duration::ZERO);
    let (status, _) = post(
        app,
        "/api/oauth/device/start",
        r#"{"provider":"opendesign"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
}

// go: internal/handlers/oauth/device_opendesign_test.go::TestOpenDesignPoll_pendingThenAuthorized
#[tokio::test]
async fn opendesign_pending_poll_remains_pending_until_authorized() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&calls);
    let upstream = Router::new().route("/cli/device-authorizations/code/token", axum::routing::post(move |headers: axum::http::HeaderMap, body: Bytes| {
        let calls = Arc::clone(&observed);
        async move {
            assert_eq!(headers["user-agent"], "open-design-cli/1.0.0");
            let value: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(value["deviceSecret"], "secret-1");
            if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                (StatusCode::OK, axum::Json(serde_json::json!({"status":"authorization_pending"})))
            } else {
                (StatusCode::OK, axum::Json(serde_json::json!({"status":"authorized","runtimeKey":"sk-amr-rt","controlKey":"vela_ctrl_ck","user":{"email":"dev@example.com"}})))
            }
        }
    }));
    let base = serve(upstream).await;
    let (app, _, _dir) = opendesign_app(base, std::time::Duration::ZERO);
    let payload =
        r#"{"provider":"opendesign","device_code":"code","session":{"deviceSecret":"secret-1"}}"#;
    let (_, pending) = post(app.clone(), "/api/oauth/device/poll", payload).await;
    assert_eq!(pending["status"], "pending");
    let (_, authorized) = post(app, "/api/oauth/device/poll", payload).await;
    assert_eq!(authorized["status"], "authorized");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

// go: internal/handlers/oauth/device_opendesign_test.go::TestOpenDesignPoll_missingSecret
#[tokio::test]
async fn opendesign_poll_rejects_missing_secret() {
    let (app, _, _dir) = opendesign_app("http://127.0.0.1:0".into(), std::time::Duration::ZERO);
    let (_, body) = post(
        app,
        "/api/oauth/device/poll",
        r#"{"provider":"opendesign","device_code":"code"}"#,
    )
    .await;
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("missing_device_secret")
    );
}

// go: internal/handlers/oauth/device_opendesign_test.go::TestOpenDesignPoll_runtimeKeyFallbacks
#[tokio::test]
async fn opendesign_poll_accepts_all_runtime_key_fields() {
    for key in [
        "runtimeKey",
        "apiKey",
        "api_key",
        "access_token",
        "accessToken",
    ] {
        let upstream = Router::new().route(
            "/cli/device-authorizations/code/token",
            axum::routing::post(move || async move {
                (
                    StatusCode::OK,
                    axum::Json(serde_json::json!({"status":"authorized",(key):"runtime-key"})),
                )
            }),
        );
        let base = serve(upstream).await;
        let (app, state, _dir) = opendesign_app(base, std::time::Duration::ZERO);
        let (_, body) = post(
            app,
            "/api/oauth/device/poll",
            r#"{"provider":"opendesign","device_code":"code","session":{"deviceSecret":"s"}}"#,
        )
        .await;
        assert_eq!(body["status"], "authorized", "{key}: {body}");
        let row = state
            .repo
            .get_provider_connections("opendesign", false)
            .unwrap()
            .pop()
            .unwrap();
        let data: Value = serde_json::from_str(&row.data).unwrap();
        assert_eq!(data["apiKey"], "runtime-key", "{key}");
    }
}

// go: internal/handlers/oauth/device_opendesign_test.go::TestOpenDesignPoll_terminalStates
#[tokio::test]
async fn opendesign_poll_maps_terminal_states() {
    for (state, expected) in [
        ("expired", "expired_token"),
        ("canceled", "expired_token"),
        ("cancelled", "expired_token"),
        ("denied", "access_denied"),
        ("rejected", "access_denied"),
    ] {
        let upstream = Router::new().route(
            "/cli/device-authorizations/code/token",
            axum::routing::post(move || async move {
                (
                    StatusCode::OK,
                    axum::Json(serde_json::json!({"status":state})),
                )
            }),
        );
        let base = serve(upstream).await;
        let (app, _, _dir) = opendesign_app(base, std::time::Duration::ZERO);
        let (_, body) = post(
            app,
            "/api/oauth/device/poll",
            r#"{"provider":"opendesign","device_code":"code","session":{"deviceSecret":"s"}}"#,
        )
        .await;
        assert!(
            body["error"]
                .as_str()
                .unwrap_or_default()
                .contains(expected),
            "{state}: {body}"
        );
    }
}

// go: internal/handlers/oauth/device_opendesign_test.go::TestOpenDesignPoll_terminalStatuses
#[tokio::test]
async fn opendesign_poll_maps_terminal_http_statuses() {
    for expected_status in [
        StatusCode::UNAUTHORIZED,
        StatusCode::NOT_FOUND,
        StatusCode::GONE,
    ] {
        let upstream = Router::new().route(
            "/cli/device-authorizations/code/token",
            axum::routing::post(move || async move { (expected_status, "{}") }),
        );
        let base = serve(upstream).await;
        let (app, _, _dir) = opendesign_app(base, std::time::Duration::ZERO);
        let (_, body) = post(
            app,
            "/api/oauth/device/poll",
            r#"{"provider":"opendesign","device_code":"code","session":{"deviceSecret":"s"}}"#,
        )
        .await;
        assert!(
            body["error"]
                .as_str()
                .unwrap_or_default()
                .contains("expired_token"),
            "{expected_status}: {body}"
        );
    }
}

// go: internal/handlers/oauth/device_opendesign_test.go::TestOpenDesignPoll_controlKeyWithoutRuntimeKey
#[tokio::test]
async fn opendesign_control_key_without_runtime_key_is_terminal() {
    let upstream = Router::new().route(
        "/cli/device-authorizations/code/token",
        axum::routing::post(|| async {
            (
                StatusCode::OK,
                axum::Json(serde_json::json!({"status":"authorized","controlKey":"vela_ctrl_ck"})),
            )
        }),
    );
    let base = serve(upstream).await;
    let (app, _, _dir) = opendesign_app(base, std::time::Duration::ZERO);
    let (_, body) = post(
        app,
        "/api/oauth/device/poll",
        r#"{"provider":"opendesign","device_code":"code","session":{"deviceSecret":"s"}}"#,
    )
    .await;
    assert!(
        body["error"]
            .as_str()
            .unwrap_or_default()
            .contains("no_runtime_key")
    );
}

// go: internal/handlers/oauth/device_opendesign_test.go::TestOpenDesignPoll_transientExhaustedStaysPending
#[tokio::test]
async fn opendesign_exhausted_transient_status_stays_pending() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&calls);
    let upstream = Router::new().route(
        "/cli/device-authorizations/code/token",
        axum::routing::post(move || {
            let calls = Arc::clone(&observed);
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                (StatusCode::BAD_GATEWAY, "{}")
            }
        }),
    );
    let base = serve(upstream).await;
    let (app, _, _dir) = opendesign_app(base, std::time::Duration::ZERO);
    let (_, body) = post(
        app,
        "/api/oauth/device/poll",
        r#"{"provider":"opendesign","device_code":"code","session":{"deviceSecret":"s"}}"#,
    )
    .await;
    assert_eq!(body["status"], "pending");
    assert_eq!(calls.load(Ordering::SeqCst), 3);
}

// go: internal/handlers/oauth/device_opendesign_test.go::TestOpenDesignPoll_networkFailureStaysPending
#[tokio::test]
async fn opendesign_network_failure_stays_pending() {
    let (app, _, _dir) = opendesign_app("http://127.0.0.1:0".into(), std::time::Duration::ZERO);
    let (_, body) = post(
        app,
        "/api/oauth/device/poll",
        r#"{"provider":"opendesign","device_code":"code","session":{"deviceSecret":"s"}}"#,
    )
    .await;
    assert_eq!(body["status"], "pending");
}

// go: internal/handlers/oauth/device_opendesign_test.go::TestOpenDesignPoll_workspaceResolution
#[tokio::test]
async fn opendesign_workspace_resolution_pins_current_or_unique_workspace() {
    for (current, listing, expected) in [
        (
            Some("ws-current"),
            r#"{"items":[{"workspaceId":"ws-a"},{"workspaceId":"ws-b"}]}"#,
            Some("ws-current"),
        ),
        (
            None,
            r#"{"items":[{"workspaceId":"ws-only"}]}"#,
            Some("ws-only"),
        ),
        (
            None,
            r#"{"items":[{"workspaceId":"ws-a"},{"workspaceId":"ws-b"}]}"#,
            None,
        ),
        (None, r#"{"items":[]}"#, None),
    ] {
        let current = current.map(str::to_owned);
        let upstream = Router::new()
            .route("/cli/device-authorizations/code/token", axum::routing::post(|| async { (StatusCode::OK, axum::Json(serde_json::json!({"status":"authorized","runtimeKey":"runtime","controlKey":"control"}))) }))
            .route("/workspaces/current", axum::routing::get(move |headers: axum::http::HeaderMap| {
                let current = current.clone();
                async move { assert_eq!(headers["authorization"], "Bearer control"); (StatusCode::OK, axum::Json(serde_json::json!({"activeWorkspaceId":current}))) }
            }))
            .route("/workspaces", axum::routing::get(move || async move { (StatusCode::OK, axum::Json(serde_json::from_str::<Value>(listing).unwrap())) }));
        let base = serve(upstream).await;
        let (app, state, _dir) = opendesign_app(base, std::time::Duration::ZERO);
        let (_, body) = post(
            app,
            "/api/oauth/device/poll",
            r#"{"provider":"opendesign","device_code":"code","session":{"deviceSecret":"s"}}"#,
        )
        .await;
        assert_eq!(body["status"], "authorized", "{body}");
        let row = state
            .repo
            .get_provider_connections("opendesign", false)
            .unwrap()
            .pop()
            .unwrap();
        let data: Value = serde_json::from_str(&row.data).unwrap();
        match expected {
            Some(workspace) => assert_eq!(
                data["providerSpecificData"]["opendesignWorkspaceId"],
                workspace
            ),
            None => assert!(
                data["providerSpecificData"]
                    .get("opendesignWorkspaceId")
                    .is_none()
            ),
        }
    }
}

// go: internal/handlers/oauth/device_opendesign_test.go::TestHandleDevicePoll_openDesignSavesControlKey
#[tokio::test]
async fn opendesign_persists_runtime_key_control_key_and_workspace() {
    let upstream = Router::new()
        .route("/cli/device-authorizations/code/token", axum::routing::post(|| async { (StatusCode::OK, axum::Json(serde_json::json!({"status":"authorized","runtimeKey":"sk-amr-rt","controlKey":"vela_ctrl_ck","user":{"email":"dev@example.com"}}))) }))
        .route("/workspaces/current", axum::routing::get(|| async { axum::Json(serde_json::json!({"activeWorkspaceId":"ws-current"})) }));
    let base = serve(upstream).await;
    let (app, state, _dir) = opendesign_app(base, std::time::Duration::ZERO);
    let (_, body) = post(
        app,
        "/api/oauth/device/poll",
        r#"{"provider":"opendesign","device_code":"code","session":{"deviceSecret":"s"}}"#,
    )
    .await;
    assert_eq!(body["status"], "authorized", "{body}");
    let row = state
        .repo
        .get_provider_connections("opendesign", false)
        .unwrap()
        .pop()
        .expect("saved connection");
    let data: Value = serde_json::from_str(&row.data).unwrap();
    assert_eq!(data["apiKey"], "sk-amr-rt");
    assert_eq!(data["accessToken"], "sk-amr-rt");
    assert_eq!(data["providerSpecificData"]["controlKey"], "vela_ctrl_ck");
    assert_eq!(data["providerSpecificData"]["authMethod"], "device");
    assert_eq!(
        data["providerSpecificData"]["opendesignWorkspaceId"],
        "ws-current"
    );
}
// go: internal/handlers/oauth/device_opendesign_test.go::TestOpenDesignPoll_transientRetried
#[tokio::test]
async fn opendesign_poll_retries_transient_status() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&calls);
    let upstream = Router::new().route(
        "/cli/device-authorizations/code/token",
        axum::routing::post(move || {
            let calls = Arc::clone(&observed);
            async move {
                if calls.fetch_add(1, Ordering::SeqCst) < 2 {
                    (
                        StatusCode::BAD_GATEWAY,
                        axum::Json(serde_json::json!({"status":"error"})),
                    )
                } else {
                    (
                        StatusCode::OK,
                        axum::Json(
                            serde_json::json!({"status":"authorized","runtimeKey":"sk-amr-rt"}),
                        ),
                    )
                }
            }
        }),
    );
    let base = serve(upstream).await;
    let (app, _, _dir) = opendesign_app(base, std::time::Duration::ZERO);
    let (status, body) = post(
        app,
        "/api/oauth/device/poll",
        r#"{"provider":"opendesign","device_code":"code","session":{"deviceSecret":"s"}}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "authorized");
    assert_eq!(calls.load(Ordering::SeqCst), 3);
}

// go: internal/handlers/oauth/device_opendesign_test.go::TestOpenDesignStart_surfacesHTTPError
#[tokio::test]
async fn opendesign_start_returns_upstream_http_detail() {
    let upstream = Router::new().route(
        "/cli/device-authorizations",
        axum::routing::post(|| async {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                axum::Json(serde_json::json!({"message":"device authorization disabled"})),
            )
        }),
    );
    let base = serve(upstream).await;
    let (app, _, _dir) = opendesign_app(base, std::time::Duration::ZERO);
    let (status, body) = post(
        app,
        "/api/oauth/device/start",
        r#"{"provider":"opendesign"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert!(body["error"].as_str().unwrap().contains("HTTP 500"));
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("device authorization disabled")
    );
}

// go: internal/handlers/oauth/device_test.go::TestHandleDeviceStart_qoderLocal
#[tokio::test]
async fn qoder_device_start_returns_pkce_and_activation_fields() {
    let (app, _, _dir) = app(None);
    let (status, value) = post(app, "/api/oauth/device/start", r#"{"provider":"qoder"}"#).await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert!(!value["device_code"].as_str().unwrap_or_default().is_empty());
    assert!(!value["user_code"].as_str().unwrap_or_default().is_empty());
    assert!(
        value["verification_uri_complete"]
            .as_str()
            .unwrap()
            .contains("qoder.com/device/selectAccounts")
    );
    assert_eq!(value["interval"], 2);
    assert!(
        value["session"]["verifier"]
            .as_str()
            .is_some_and(|value| !value.is_empty())
    );
}

// go: internal/handlers/oauth/device_test.go::TestHandleDeviceStart_bad
#[tokio::test]
async fn unsupported_and_invalid_region_starts_fail() {
    let (app, _, _dir) = app(None);
    for payload in [
        r#"{"provider":"google"}"#,
        r#"{"provider":"kiro","region":"evil;id"}"#,
    ] {
        let (status, _) = post(app.clone(), "/api/oauth/device/start", payload).await;
        assert_ne!(status, StatusCode::OK, "accepted {payload}");
    }
}

// go: internal/handlers/oauth/device_test.go::TestHandleDevicePoll_validation
#[tokio::test]
async fn device_poll_rejects_missing_or_unsupported_requests() {
    let (app, _, _dir) = app(None);
    for payload in [
        "{}",
        r#"{"provider":"qoder"}"#,
        r#"{"provider":"nope","device_code":"x"}"#,
    ] {
        let (status, _) = post(app.clone(), "/api/oauth/device/poll", payload).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{payload}");
    }
}

// go: internal/handlers/oauth/zz_chatgpt_workbuddy_gap_test.go::TestWorkBuddyDeviceFlowSupported
#[test]
fn workbuddy_is_a_supported_device_flow_provider() {
    assert!(supported("workbuddy"));
}

// go: internal/handlers/oauth/device_opendesign_test.go::TestDeviceSupportedOpenDesign
#[test]
fn opendesign_is_a_supported_device_flow_provider() {
    assert!(supported("opendesign"));
}

// go: internal/handlers/oauth/device_test.go::TestHandleDevicePoll_PendingDoesNotInsert
#[tokio::test]
async fn qoder_pending_poll_does_not_create_connection() {
    async fn missing() -> (StatusCode, &'static str) {
        (StatusCode::NOT_FOUND, "{}")
    }
    let mut upstream = Router::new().route("/api/v1/deviceToken/poll", get(missing));
    upstream = upstream.route("/api/v1/userinfo", get(|| async { "{}" }));
    let origin = serve(upstream).await;
    let (app, state, _dir) = app(Some(origin));
    let (status, body) = post(
        app,
        "/api/oauth/device/poll",
        r#"{"provider":"qoder","device_code":"pending-code","session":{"verifier":"v"}}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        matches!(body["status"].as_str(), Some("pending" | "error")),
        "{body}"
    );
    assert!(
        state
            .repo
            .get_provider_connections("qoder", false)
            .unwrap()
            .is_empty()
    );
}

// go: internal/handlers/oauth/device_qoder_parity_test.go::TestQoderPoll_ErrorCodePending
#[tokio::test]
async fn qoder_not_found_error_codes_remain_pending() {
    let upstream = Router::new()
        .route(
            "/api/v1/deviceToken/poll",
            get(
                |axum::extract::Query(query): axum::extract::Query<
                    std::collections::HashMap<String, String>,
                >| async move {
                    let error = query.get("nonce").map(String::as_str).unwrap_or_default();
                    axum::Json(serde_json::json!({"errorCode":error}))
                },
            ),
        )
        .route("/api/v1/userinfo", get(|| async { "{}" }));
    let origin = serve(upstream).await;
    let (app, state, _dir) = app(Some(origin));
    for error in ["NotFound", "DeviceTokenNonceRequired"] {
        let payload = format!(
            r#"{{"provider":"qoder","device_code":"{error}","session":{{"verifier":"v"}}}}"#
        );
        let (status, body) = post(app.clone(), "/api/oauth/device/poll", &payload).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["status"], "pending");
        assert!(
            state
                .repo
                .get_provider_connections("qoder", false)
                .unwrap()
                .is_empty()
        );
    }
    let (_, body) = post(
        app,
        "/api/oauth/device/poll",
        r#"{"provider":"qoder","device_code":"SomethingElse","session":{"verifier":"v"}}"#,
    )
    .await;
    assert_eq!(body["status"], "error");
    assert!(
        state
            .repo
            .get_provider_connections("qoder", false)
            .unwrap()
            .is_empty()
    );
}

// go: internal/handlers/oauth/device_qoder_parity_test.go::TestQoderPoll_MissingUIDFailsLogin
#[tokio::test]
async fn qoder_grant_without_user_id_fails_without_saving() {
    async fn token() -> axum::Json<Value> {
        axum::Json(serde_json::json!({"token":"tok-1","refresh_token":"rt-1"}))
    }
    async fn profile() -> axum::Json<Value> {
        axum::Json(serde_json::json!({"name":"Alice","email":"a@example.com"}))
    }
    let upstream = Router::new()
        .route("/api/v1/deviceToken/poll", get(token))
        .route("/api/v1/userinfo", get(profile));
    let origin = serve(upstream).await;
    let (app, state, _dir) = app(Some(origin));
    let (status, body) = post(
        app,
        "/api/oauth/device/poll",
        r#"{"provider":"qoder","device_code":"dc","session":{"verifier":"v"}}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "error");
    assert!(
        body["error"]
            .as_str()
            .unwrap_or_default()
            .contains("MISSING_UID")
    );
    assert!(
        state
            .repo
            .get_provider_connections("qoder", false)
            .unwrap()
            .is_empty()
    );
}

// go: internal/handlers/oauth/device_qoder_team_test.go::TestQoderOrgIdentityShapes
#[test]
fn qoder_organization_identity_accepts_documented_json_shapes() {
    use super::device_poll::qoder_org;
    for (value, expected) in [
        (
            serde_json::json!({"organization_id":"o1","organization_name":"Org One"}),
            Some(("o1", "Org One")),
        ),
        (
            serde_json::json!({"organizationId":"o2","organizationName":"Org Two"}),
            Some(("o2", "Org Two")),
        ),
        (
            serde_json::json!({"orgId":"o3","orgName":"Org Three"}),
            Some(("o3", "Org Three")),
        ),
        (
            serde_json::json!({"organization":{"id":"o4","name":"Org Four"}}),
            Some(("o4", "Org Four")),
        ),
        (
            serde_json::json!({"organization":{"orgId":"o5","orgName":"Org Five"}}),
            Some(("o5", "Org Five")),
        ),
        (serde_json::json!({"id":"user-1"}), None),
    ] {
        let object = value.as_object().unwrap();
        assert_eq!(
            qoder_org(object),
            expected.map(|(id, name)| (id.to_owned(), name.to_owned()))
        );
    }
}

// go: internal/handlers/oauth/device_qoder_team_test.go::TestApplyQoderTeamIdentityIsIdempotent
#[test]
fn qoder_team_identity_suffix_is_idempotent() {
    let mut tokens = super::DeviceTokens {
        email: "dev@example.com".into(),
        name: "Dev".into(),
        extra: serde_json::Map::from_iter([("orgName".into(), serde_json::json!("Acme"))]),
        ..Default::default()
    };
    super::device_poll::apply_qoder_team_identity("qoder-team", &mut tokens);
    super::device_poll::apply_qoder_team_identity("qoder-team", &mut tokens);
    assert_eq!(tokens.email, "dev@example.com (Acme)");
    assert_eq!(tokens.name, "Dev · Acme");
}

// go: internal/handlers/oauth/device_qoder_team_test.go::TestApplyQoderTeamIdentityOnlyTouchesTeams
#[test]
fn qoder_team_identity_only_applies_to_teams() {
    let mut tokens = super::DeviceTokens {
        email: "dev@example.com".into(),
        name: "Dev".into(),
        extra: serde_json::Map::from_iter([("orgName".into(), serde_json::json!("Acme"))]),
        ..Default::default()
    };
    super::device_poll::apply_qoder_team_identity("qoder-cn", &mut tokens);
    assert_eq!(tokens.email, "dev@example.com");
    assert_eq!(tokens.name, "Dev");
    super::device_poll::apply_qoder_team_identity("qoder-team", &mut tokens);
    assert_eq!(tokens.email, "dev@example.com (Acme)");
    assert_eq!(tokens.name, "Dev · Acme");
}

// go: internal/handlers/oauth/device_qoder_parity_test.go::TestQoderPoll_StableMachineIDFromUID
#[test]
fn qoder_machine_id_is_deterministic_from_account_id() {
    use super::device_poll::derive_qoder_machine_id;
    assert_eq!(
        derive_qoder_machine_id("user-abc"),
        "e5f803fa-c86e-5537-a2d8-a3a598747392"
    );
    assert_eq!(
        derive_qoder_machine_id("user-abc"),
        derive_qoder_machine_id("user-abc")
    );
    assert_ne!(
        derive_qoder_machine_id("user-abc"),
        derive_qoder_machine_id("other-user")
    );
}

// go: internal/handlers/oauth/device_qoder_parity_test.go::TestQoderPoll_PersistsTokenExpiry
#[tokio::test]
async fn qoder_poll_persists_grant_expiry_and_bounded_fallback() {
    use std::sync::{Arc, Mutex};
    let replies = Arc::new(Mutex::new(vec![
        serde_json::json!({"token":"tok-a","user_id":"u-a","expires_in":86400}),
        serde_json::json!({"token":"tok-b","user_id":"u-b"}),
    ]));
    let captured = Arc::clone(&replies);
    async fn token(State(replies): State<Arc<Mutex<Vec<Value>>>>) -> axum::Json<Value> {
        axum::Json(replies.lock().unwrap().remove(0))
    }
    async fn profile() -> axum::Json<Value> {
        axum::Json(serde_json::json!({}))
    }
    let upstream = Router::new()
        .route("/api/v1/deviceToken/poll", get(token))
        .route("/api/v1/userinfo", get(profile))
        .with_state(captured);
    let origin = serve(upstream).await;
    let (app, state, _dir) = app(Some(origin));
    for code in ["a", "b"] {
        let (_, body) = post(
            app.clone(),
            "/api/oauth/device/poll",
            &format!(
                r#"{{"provider":"qoder","device_code":"{code}","session":{{"verifier":"v"}}}}"#
            ),
        )
        .await;
        assert_eq!(body["status"], "authorized", "{body}");
    }
    let rows = state.repo.get_provider_connections("qoder", false).unwrap();
    assert_eq!(rows.len(), 2);
    for row in &rows {
        let data: Value = serde_json::from_str(&row.data).unwrap();
        let expiry = chrono::DateTime::parse_from_rfc3339(data["expiresAt"].as_str().unwrap())
            .unwrap()
            .timestamp();
        let remaining = expiry - chrono::Utc::now().timestamp();
        let expected_seconds = if data["accessToken"] == "tok-a" {
            86400
        } else {
            2592000
        };
        assert!((expected_seconds - 2..=expected_seconds).contains(&remaining));
        let psd = data["providerSpecificData"].as_object().unwrap();
        let user = if data["accessToken"] == "tok-a" {
            "u-a"
        } else {
            "u-b"
        };
        assert_eq!(
            psd["machineId"],
            super::device_poll::derive_qoder_machine_id(user)
        );
    }
}
