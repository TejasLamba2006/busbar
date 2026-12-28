use super::{AUTH_BASE, Bases, routes_at};
use crate::test_support::{call, json_request, raw_data, serve, test_state, with_vault};
use axum::{
    Router,
    body::{Body, Bytes},
    http::{HeaderMap, StatusCode},
    routing::get,
};
use busbar_api::ApiState;
use serde_json::{Map, Value, json};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

fn app(state: &ApiState, base: &str) -> Router {
    routes_at(
        state.clone(),
        Bases {
            auth: base.to_owned(),
            api: base.to_owned(),
        },
    )
}

/// An upstream whose `path` answers `status` with `body` for every method.
async fn upstream(path: &'static str, status: u16, body: &'static str) -> String {
    serve(Router::new().route(
        path,
        axum::routing::any(move || async move {
            (
                StatusCode::from_u16(status).unwrap(),
                [("content-type", "application/json")],
                body,
            )
        }),
    ))
    .await
}

fn seed(state: &ApiState, id: &str, name: &str, data: Value) {
    let data: Map<String, Value> = data.as_object().cloned().unwrap();
    state
        .repo
        .create_provider_connection(id, "freebuff", "oauth", name, None, &data)
        .unwrap();
}

fn stored(state: &ApiState, id: &str) -> (busbar_db::repo::ProviderConnection, Value) {
    let connection = state
        .repo
        .get_provider_connection_by_id(id)
        .unwrap()
        .expect("connection row");
    let data = serde_json::from_str(&connection.data).unwrap();
    (connection, data)
}

fn poll_request(body: &str) -> axum::http::Request<Body> {
    json_request("POST", "/api/oauth/freebuff/poll", body)
}

// go: internal/handlers/oauth/freebuff_test.go::TestHandleFreebuffInitiate_Success
#[tokio::test]
async fn initiate_returns_login_url_and_fingerprint() {
    assert_eq!(AUTH_BASE, "https://freebuff.com");
    let (state, _dir) = test_state();
    // The registration call fails (404): the locally minted values are returned.
    let base = upstream("/unused", 200, "{}").await;
    let (status, res) = call(
        app(&state, &base),
        json_request("POST", "/api/oauth/freebuff/initiate", "{}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{res}");
    let login_url = res["loginUrl"].as_str().unwrap();
    assert!(
        login_url.starts_with(&format!("{base}/login?auth_code=")),
        "unexpected loginUrl: {login_url}"
    );
    assert!(!res["authCode"].as_str().unwrap().is_empty());
    assert_eq!(res["fingerprintId"].as_str().unwrap().len(), 36);
    assert_eq!(res["fingerprintHash"].as_str().unwrap().len(), 64);
    assert!(res["expiresAt"].as_i64().unwrap() > 0);
}

// go: internal/handlers/oauth/freebuff_test.go::TestHandleFreebuffInitiate_MethodNotAllowed
#[tokio::test]
async fn initiate_rejects_get() {
    let (state, _dir) = test_state();
    let (status, _) = call(
        app(&state, "http://127.0.0.1:1"),
        json_request("GET", "/api/oauth/freebuff/initiate", ""),
    )
    .await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
}

// go: internal/handlers/oauth/freebuff_test.go::TestHandleFreebuffPoll_MissingFields
#[tokio::test]
async fn poll_requires_both_fingerprint_fields() {
    let (state, _dir) = test_state();
    for body in [r#"{"fingerprintId":"fp-1"}"#, "{}"] {
        let (status, _) = call(app(&state, "http://127.0.0.1:1"), poll_request(body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    }
}

// go: internal/handlers/oauth/freebuff_test.go::TestHandleFreebuffPoll_Pending
#[tokio::test]
async fn poll_pending_has_no_connection() {
    let (state, _dir) = test_state();
    let base = upstream("/api/auth/cli/status", 200, r#"{"status": "pending"}"#).await;
    let (status, res) = call(
        app(&state, &base),
        poll_request(r#"{"fingerprintId":"fp-1","fingerprintHash":"hash-1"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(res["status"], "pending");
    assert!(res.get("connectionId").is_none(), "{res}");
}

// go: internal/handlers/oauth/freebuff_test.go::TestHandleFreebuffPoll_Expired
#[tokio::test]
async fn poll_reports_expired() {
    let (state, _dir) = test_state();
    let base = upstream("/api/auth/cli/status", 200, r#"{"status": "expired"}"#).await;
    let (status, res) = call(
        app(&state, &base),
        poll_request(r#"{"fingerprintId":"fp-1","fingerprintHash":"hash-1"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(res["status"], "expired");
}

// go: internal/handlers/oauth/freebuff_test.go::TestHandleFreebuffPoll_Authorized_CreatesConnection
#[tokio::test]
async fn poll_authorized_creates_connection_named_by_email() {
    let (state, _dir) = test_state();
    let token = "fb_token_live_123456789abcdef";
    let expected = format!("fb-{}", crate::flows::pkce_core::short_hash(token));
    let base = serve(Router::new().route(
        "/api/auth/cli/status",
        get(move || async move {
            axum::Json(json!({
                "status": "authorized",
                "authToken": token,
                "email": "user@freebuff.com",
                "name": "Freebuff Master",
            }))
        }),
    ))
    .await;
    let (status, res) = call(
        app(&state, &base),
        poll_request(r#"{"fingerprintId": "fp-valid", "fingerprintHash": "hash-valid"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{res}");
    assert_eq!(res["status"], "authorized");
    assert_eq!(res["connectionId"], expected.as_str());

    let (connection, data) = stored(&state, &expected);
    assert_eq!(connection.provider, "freebuff");
    assert_eq!(connection.auth_type, "oauth");
    assert_eq!(
        connection.name.as_deref(),
        Some("user@freebuff.com"),
        "email-first name"
    );
    assert_eq!(connection.is_active, 1);
    assert_eq!(data["authToken"], token);
    // client_id cloaking: the request's fingerprintId is stored per account.
    assert_eq!(data["providerSpecificData"]["fingerprintId"], "fp-valid");
}

// go: internal/handlers/oauth/freebuff_test.go::TestHandleFreebuffPoll_Authorized_UpdatesExisting
#[tokio::test]
async fn poll_authorized_updates_existing_row_with_snake_case_fields() {
    let (state, _dir) = test_state();
    let token = "fb_token_update_test";
    let id = format!("fb-{}", crate::flows::pkce_core::short_hash(token));
    seed(&state, &id, "Old Name", json!({}));
    let base = serve(Router::new().route(
        "/api/auth/cli/status",
        get(move || async move {
            axum::Json(json!({
                "status": "authorized",
                "authToken": token,
                "name": "Updated Freebuff Name",
                "email": "updated@freebuff.com",
            }))
        }),
    ))
    .await;
    let (status, res) = call(
        app(&state, &base),
        poll_request(r#"{"fingerprint_id": "fp-snake", "fingerprint_hash": "hash-snake"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{res}");
    assert_eq!(
        state
            .repo
            .get_provider_connections("freebuff", false)
            .unwrap()
            .len(),
        1,
        "updated, not duplicated"
    );
    let (connection, data) = stored(&state, &id);
    assert_eq!(connection.name.as_deref(), Some("updated@freebuff.com"));
    assert_eq!(data["email"], "updated@freebuff.com");
}

// go: internal/handlers/oauth/freebuff_test.go::TestHandleFreebuffPoll_Authorized_NestedUser
#[tokio::test]
async fn poll_authorized_reads_credentials_nested_under_user() {
    let (state, _dir) = test_state();
    let token = "fb_nested_token_abcdef123456";
    let id = format!("fb-{}", crate::flows::pkce_core::short_hash(token));
    let base = serve(Router::new().route(
        "/api/auth/cli/status",
        get(move || async move {
            axum::Json(json!({"user": {
                "id": "user_123",
                "name": "Nested Freebuff User",
                "email": "nested@freebuff.com",
                "authToken": token,
            }}))
        }),
    ))
    .await;
    let (status, res) = call(
        app(&state, &base),
        poll_request(r#"{"fingerprintId": "fp-nested", "fingerprintHash": "hash-nested"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{res}");
    assert_eq!(res["status"], "authorized");
    assert_eq!(res["connectionId"], id.as_str());
    let (connection, data) = stored(&state, &id);
    assert_eq!(connection.name.as_deref(), Some("nested@freebuff.com"));
    assert_eq!(data["authToken"], token);
    assert_eq!(data["email"], "nested@freebuff.com");
    assert_eq!(data["userId"], "user_123");
}

// go: internal/handlers/oauth/freebuff_test.go::TestHandleFreebuffPoll_UserWithoutToken_StaysPending
#[tokio::test]
async fn poll_user_without_token_stays_pending() {
    let (state, _dir) = test_state();
    let base = upstream("/api/auth/cli/status", 200, r#"{"user": {"name": "No Token"}}"#).await;
    let (status, res) = call(
        app(&state, &base),
        poll_request(r#"{"fingerprintId": "fp-no-token", "fingerprintHash": "hash-no-token"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{res}");
    assert_eq!(res["status"], "pending");
    assert!(res.get("connectionId").is_none());
}

// go: internal/handlers/oauth/freebuff_seal_test.go::TestHandleFreebuffPoll_SealsTokensThroughVaultRepo
#[tokio::test]
async fn poll_seals_tokens_through_the_vault_repo() {
    let (state, _dir) = test_state();
    with_vault(&state);
    let secret = "fb-vault-seal-secret-token";
    let identity = Arc::new(Mutex::new(("first@freebuff.com", "First Freebuff")));
    let served = identity.clone();
    let base = serve(Router::new().route(
        "/api/auth/cli/status",
        get(move || {
            let (email, name) = *served.lock().unwrap();
            async move {
                axum::Json(json!({
                    "status": "authorized", "authToken": secret, "email": email, "name": name,
                }))
            }
        }),
    ))
    .await;
    let body = r#"{"fingerprintId":"fp-seal-1","fingerprintHash":"hash-seal-1"}"#;

    let (status, res) = call(app(&state, &base), poll_request(body)).await;
    assert_eq!(status, StatusCode::OK, "{res}");
    let id = format!("fb-{}", crate::flows::pkce_core::short_hash(secret));
    assert!(
        !raw_data(&state, &id).contains(secret),
        "token stored plaintext at rest after create"
    );
    assert!(stored(&state, &id).0.data.contains(secret), "not hydrated after create");

    *identity.lock().unwrap() = ("updated@freebuff.com", "Updated Freebuff");
    let (status, res) = call(app(&state, &base), poll_request(body)).await;
    assert_eq!(status, StatusCode::OK, "{res}");
    assert!(
        !raw_data(&state, &id).contains(secret),
        "token stored plaintext at rest after update"
    );
    let (connection, _) = stored(&state, &id);
    assert!(connection.data.contains(secret), "not hydrated after update");
    assert_eq!(connection.name.as_deref(), Some("updated@freebuff.com"));
}

// go: internal/handlers/oauth/freebuff_seal_test.go::TestHandleFreebuffPoll_CapsOversizedRequestBody
#[tokio::test]
async fn poll_reads_at_most_one_mebibyte_of_the_request_body() {
    let (state, _dir) = test_state();
    let read = Arc::new(AtomicUsize::new(0));
    let counter = read.clone();
    let chunks = (0..32).map(move |_| {
        counter.fetch_add(64 * 1024, Ordering::SeqCst);
        Ok::<_, std::convert::Infallible>(Bytes::from(vec![b'a'; 64 * 1024]))
    });
    let request = axum::http::Request::builder()
        .method("POST")
        .uri("/api/oauth/freebuff/poll")
        .header("content-type", "application/json")
        .body(Body::from_stream(futures_util::stream::iter(chunks)))
        .unwrap();
    let (status, res) = call(app(&state, "http://127.0.0.1:1"), request).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{res}");
    assert!(
        read.load(Ordering::SeqCst) <= 1 << 20,
        "read {} bytes, exceeds the 1 MiB cap",
        read.load(Ordering::SeqCst)
    );
}

// go: internal/handlers/oauth/freebuff_session_test.go::TestHandleFreebuffSessionStatus_MethodNotAllowed
#[tokio::test]
async fn session_status_rejects_post() {
    let (state, _dir) = test_state();
    let (status, _) = call(
        app(&state, "http://127.0.0.1:1"),
        json_request("POST", "/api/oauth/freebuff/session", ""),
    )
    .await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
}

// go: internal/handlers/oauth/freebuff_session_test.go::TestHandleFreebuffSessionStatus_NoConnection
#[tokio::test]
async fn session_status_without_a_connection_is_none() {
    let (state, _dir) = test_state();
    let (status, res) = call(
        app(&state, "http://127.0.0.1:1"),
        json_request("GET", "/api/oauth/freebuff/session", ""),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(res["status"], "none");
}

// go: internal/handlers/oauth/freebuff_session_test.go::TestHandleFreebuffSessionStatus_ActiveSession
#[tokio::test]
async fn session_status_reports_active_session_and_remembers_model() {
    let (state, _dir) = test_state();
    seed(&state, "fb-conn-1", "Test FB", json!({"authToken": "fb-secret-token-123"}));
    let seen = Arc::new(Mutex::new(HeaderMap::new()));
    let recorded = seen.clone();
    let base = serve(Router::new().route(
        "/api/v1/freebuff/session",
        get(move |headers: HeaderMap| {
            *recorded.lock().unwrap() = headers;
            async {
                axum::Json(json!({
                    "status": "active",
                    "model": "z-ai/glm-5.3-flash",
                    "instanceId": "inst-12345",
                    "expiresAt": "2026-09-17T01:00:00Z",
                    "freebucks": {"balance": 20},
                }))
            }
        }),
    ))
    .await;
    let (status, res) = call(
        app(&state, &base),
        json_request("GET", "/api/oauth/freebuff/session?connectionId=fb-conn-1", ""),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{res}");
    let headers = seen.lock().unwrap().clone();
    assert_eq!(headers["authorization"], "Bearer fb-secret-token-123");
    assert_eq!(headers["user-agent"], "Freebuff-CLI/0.2.36");
    assert_eq!(headers["accept"], "application/json");
    assert_eq!(res["status"], "active");
    assert_eq!(res["currentModel"], "z-ai/glm-5.3-flash");
    assert_eq!(res["instanceId"], "inst-12345");
    assert_eq!(res["expiresAt"], "2026-09-17T01:00:00Z");
    assert_eq!(res["freebucks"]["balance"], 20);
    assert_eq!(stored(&state, "fb-conn-1").1["freebuffModel"], "z-ai/glm-5.3-flash");
}

// go: internal/handlers/oauth/freebuff_session_test.go::TestHandleFreebuffSessionStatus_Unauthorized
#[tokio::test]
async fn session_status_reports_unauthorized_with_its_connection() {
    let (state, _dir) = test_state();
    seed(&state, "fb-conn-2", "Test FB 2", json!({"accessToken": "expired-token"}));
    let base = upstream("/api/v1/freebuff/session", 401, r#"{"error":"invalid_token"}"#).await;
    let (status, res) = call(
        app(&state, &base),
        json_request("GET", "/api/oauth/freebuff/session", ""),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(res["status"], "unauthorized");
    assert_eq!(res["connectionId"], "fb-conn-2");
}

// go: internal/handlers/oauth/freebuff_session_test.go::TestHandleFreebuffSessionStatus_Banned
#[tokio::test]
async fn session_status_distinguishes_a_banned_account() {
    let (state, _dir) = test_state();
    seed(&state, "fb-banned", "Banned Account", json!({"accessToken": "dead-token"}));
    let base = upstream("/api/v1/freebuff/session", 403, r#"{"status":"banned"}"#).await;
    let (status, res) = call(
        app(&state, &base),
        json_request("GET", "/api/oauth/freebuff/session?connectionId=fb-banned", ""),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(res["status"], "banned");
    assert_eq!(res["connectionName"], "Banned Account");
}

// go: internal/handlers/oauth/freebuff_session_test.go::TestHandleFreebuffSessionStatus_ReportsQuotaAndCountry
#[tokio::test]
async fn session_status_reports_quota_and_country() {
    let (state, _dir) = test_state();
    seed(&state, "fb-quota", "Quota Account", json!({"accessToken": "tok"}));
    let base = upstream(
        "/api/v1/freebuff/session",
        200,
        r#"{
            "status": "active",
            "accessTier": "limited",
            "model": "deepseek/deepseek-v4-flash",
            "instanceId": "inst-quota",
            "expiresAt": "2026-09-21T17:10:47.306Z",
            "countryCode": "ID",
            "countryBlockReason": "country_not_allowed",
            "rateLimit": {
                "model": "deepseek/deepseek-v4-flash",
                "limit": 6,
                "recentCount": 1,
                "poolLabel": "Daily",
                "resetAt": "2026-09-22T07:00:00.000Z",
                "resetTimeZone": "America/Los_Angeles"
            }
        }"#,
    )
    .await;
    let (_, res) = call(
        app(&state, &base),
        json_request("GET", "/api/oauth/freebuff/session?connectionId=fb-quota", ""),
    )
    .await;
    assert_eq!(res["status"], "active");
    assert_eq!(res["accessTier"], "limited");
    assert_eq!(res["countryCode"], "ID");
    assert_eq!(res["countryBlockReason"], "country_not_allowed");
    assert_eq!(res["rateLimit"]["limit"], 6);
    assert_eq!(res["rateLimit"]["recentCount"], 1);
    assert_eq!(res["rateLimit"]["poolLabel"], "Daily");
}

// go: internal/handlers/oauth/freebuff_session_switch_test.go::TestHandleFreebuffSessionSwitch_AlreadyOnModelDoesNotBurnASeat
#[tokio::test]
async fn session_switch_to_the_current_model_mutates_nothing() {
    let (state, _dir) = test_state();
    seed(&state, "fb-conn-1", "Freebuff Test", json!({"authToken": "tok-1"}));
    let base = serve(Router::new().fallback(
        |method: axum::http::Method| async move {
            assert_eq!(method, axum::http::Method::GET, "expected no session mutation");
            axum::Json(json!({
                "status": "active",
                "currentModel": "model-a",
                "instanceId": "i-old",
                "expiresAt": "2030-01-01T00:00:00Z",
            }))
        },
    ))
    .await;
    let (status, res) = call(
        app(&state, &base),
        json_request(
            "POST",
            "/api/oauth/freebuff/session/switch",
            r#"{"connectionId":"fb-conn-1","model":"model-a"}"#,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{res}");
    assert_eq!(res["switched"], false);
    assert_eq!(res["instanceId"], "i-old");
}

// go: internal/handlers/oauth/freebuff_session_switch_test.go::TestHandleFreebuffSessionSwitch_ValidationErrors
#[tokio::test]
async fn session_switch_validates_its_request() {
    let (state, _dir) = test_state();
    let app = app(&state, "http://127.0.0.1:1");
    for (body, want) in [
        (r#"{"connectionId":"fb-conn-1"}"#, "missing model"),
        ("{", "invalid JSON body"),
    ] {
        let (status, res) = call(
            app.clone(),
            json_request("POST", "/api/oauth/freebuff/session/switch", body),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(res["error"], want);
    }
    let (status, _) = call(
        app,
        json_request("GET", "/api/oauth/freebuff/session/switch", ""),
    )
    .await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
}
