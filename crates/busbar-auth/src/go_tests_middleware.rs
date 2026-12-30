//! Go `internal/middleware` auth gates and `internal/auth` token/TOTP/session tests.

use super::*;
use crate::go_tests_auth::isolated_login_tests;
use crate::middleware::test_support::{auth_state, auth_state_db};
use axum::{
    Router,
    middleware::{Next, from_fn_with_state},
    routing::any,
};
use busbar_db::repo::{CreateApiKeyParams, hash_api_key};
use serde_json::Map;
use tower::ServiceExt;

// ---------- harness ----------

type Gate = fn(
    State<AuthState>,
    Request<Body>,
    Next,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Response> + Send>>;

fn ok_app(state: &AuthState, gate: Gate) -> Router {
    Router::new()
        .fallback(any(|| async { StatusCode::OK }))
        .layer(from_fn_with_state(state.clone(), gate))
}

macro_rules! gate {
    ($function:path) => {{
        fn boxed(
            state: State<AuthState>,
            request: Request<Body>,
            next: Next,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Response> + Send>> {
            Box::pin($function(state, request, next))
        }
        boxed as Gate
    }};
}

async fn status(app: &Router, method: &str, uri: &str, headers: &[(&str, &str)]) -> StatusCode {
    let mut builder = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    app.clone()
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap()
        .status()
}

fn session_cookie_header(state: &AuthState) -> String {
    let token = sign_session(&state.jwt_secret, SystemTime::now(), TOKEN_TTL, 0, "").unwrap();
    format!("{COOKIE_NAME}={token}")
}

fn seed_key(state: &AuthState, id: &str, key: &str) {
    state
        .repo
        .create_api_key(CreateApiKeyParams {
            id: id.into(),
            key: key.into(),
            name: Some("n".into()),
            machine_id: Some("m".into()),
            key_display: None,
            token_quota: 0,
            context_limit: 0,
        })
        .unwrap();
}

fn set_settings(state: &AuthState, value: Value) {
    state
        .repo
        .update_settings_raw(value.as_object().unwrap())
        .unwrap();
}

fn seeded() -> (AuthState, busbar_db::Db, tempfile::TempDir) {
    let (state, db, dir) = auth_state_db();
    seed_key(&state, "1", "valid-token");
    seed_key(&state, "2", "inactive-token");
    db.with(|conn| {
        conn.execute("UPDATE apiKeys SET isActive=0 WHERE id='2'", [])
            .map(|_| ())
            .map_err(|error| busbar_db::Error::Internal(error.to_string()))
    })
    .unwrap();
    (state, db, dir)
}

fn bearer(key: &str) -> String {
    format!("Bearer {key}")
}

// ---------- require_api_key ----------

// go: internal/middleware/auth_test.go::TestRequireApiKeyMiddleware
#[tokio::test]
async fn require_api_key_accepts_and_rejects() {
    let (state, _db, _dir) = seeded();
    let app = ok_app(&state, gate!(require_api_key));
    let cases = [
        (
            "valid key in Authorization header",
            "/v1/chat/completions",
            vec![("authorization", bearer("valid-token"))],
            StatusCode::OK,
        ),
        (
            "key in query parameter is rejected",
            "/v1/chat/completions?key=valid-token",
            vec![],
            StatusCode::UNAUTHORIZED,
        ),
        (
            "key in query parameter is accepted for stream endpoints",
            "/api/usage/stream?key=valid-token",
            vec![],
            StatusCode::OK,
        ),
        (
            "inactive key",
            "/v1/chat/completions",
            vec![("authorization", bearer("inactive-token"))],
            StatusCode::UNAUTHORIZED,
        ),
        (
            "missing key",
            "/v1/chat/completions",
            vec![],
            StatusCode::UNAUTHORIZED,
        ),
        (
            "malformed Authorization header",
            "/v1/chat/completions",
            vec![("authorization", "valid-token".to_owned())],
            StatusCode::UNAUTHORIZED,
        ),
    ];
    for (name, uri, headers, want) in cases {
        let headers: Vec<(&str, &str)> = headers.iter().map(|(n, v)| (*n, v.as_str())).collect();
        assert_eq!(status(&app, "GET", uri, &headers).await, want, "{name}");
    }
}

/// A key Busbar restricts is no dashboard credential; the engine enforces its model list and client
/// account where models are chosen, and refuses a budget of zero here.
#[tokio::test]
async fn busbar_key_rules_hold_on_the_engine_and_dashboard() {
    let (state, db, _dir) = auth_state_db();
    let sql = |sql: &str| {
        db.with(|conn| {
            conn.execute_batch(sql)
                .map_err(|error| busbar_db::Error::Internal(error.to_string()))
        })
        .unwrap();
    };
    let engine = ok_app(&state, gate!(require_api_key));
    let dashboard = ok_app(&state, gate!(require_dashboard_auth));
    let cases = [
        ("free-defaults", "accessRestricted=0", StatusCode::OK),
        (
            "free-explicit",
            r#"accessRestricted=0, accessAllow='[]', allowedEndpoints='[]', clientEmail='', tokenSaverSettings='{"_limits":{"maxBudgetUsd":null,"budgetResetPeriod":"daily","maxRequestsPerMinute":null}}'"#,
            StatusCode::OK,
        ),
        ("models", "accessRestricted=1, accessAllow='[]'", StatusCode::OK),
        ("endpoints", r#"allowedEndpoints='["chat"]'"#, StatusCode::OK),
        ("endpoints-other", r#"allowedEndpoints='["models"]'"#, StatusCode::FORBIDDEN),
        ("endpoints-corrupt", "allowedEndpoints='[\"chat'", StatusCode::FORBIDDEN),
        ("client", "clientEmail='a@example.com'", StatusCode::OK),
        (
            "budget-zero",
            r#"tokenSaverSettings='{"_limits":{"maxBudgetUsd":0}}'"#,
            StatusCode::FORBIDDEN,
        ),
        (
            "rpm",
            r#"tokenSaverSettings='{"_limits":{"maxRequestsPerMinute":5}}'"#,
            StatusCode::OK,
        ),
    ];
    for (id, columns, engine_want) in cases {
        let key = format!("sk-busbar-rule-{id}");
        seed_key(&state, id, &key);
        sql(&format!("UPDATE apiKeys SET {columns} WHERE id='{id}'"));
        let auth = bearer(&key);
        let headers = [("authorization", auth.as_str())];
        // Twice: the second request is answered from the verified-key cache.
        for _ in 0..2 {
            let got = status(&engine, "POST", "/chat/completions", &headers).await;
            assert_eq!(got, engine_want, "{id}");
        }
        let got = status(&dashboard, "GET", "/api/providers", &headers).await;
        assert_eq!(got, StatusCode::UNAUTHORIZED, "{id} on the dashboard API");
    }
}

// go: internal/middleware/auth_test.go::TestRequireApiKeyMiddleware_ProtectsAntigravityExchange
#[tokio::test]
async fn api_key_gate_protects_antigravity_exchange() {
    let (state, _dir) = auth_state();
    let app = ok_app(&state, gate!(require_api_key));
    assert_eq!(
        status(&app, "POST", "/api/oauth/antigravity/exchange", &[]).await,
        StatusCode::UNAUTHORIZED
    );
}

// go: internal/middleware/auth_test.go::TestGetAuthenticatedApiKey
#[tokio::test]
async fn authenticated_key_reaches_the_handler_as_stored() {
    let (state, _db, _dir) = seeded();
    let app = Router::new()
        .fallback(any(|request: Request<Body>| async move {
            request
                .extensions()
                .get::<AuthenticatedApiKey>()
                .map(|key| format!("{}|{}", key.0.id, key.0.key))
                .unwrap_or_default()
        }))
        .layer(from_fn_with_state(state.clone(), require_api_key));
    let request = Request::builder()
        .uri("http://example.com/v1/chat/completions")
        .header("authorization", "Bearer valid-token")
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    // The row as stored, secret included: the dashboard can read a key back.
    let body = axum::body::to_bytes(response.into_body(), 1024)
        .await
        .unwrap();
    assert_eq!(body, "1|valid-token");
    // Without the middleware nothing is injected.
    assert!(
        Request::builder()
            .body(Body::empty())
            .unwrap()
            .extensions()
            .get::<AuthenticatedApiKey>()
            .is_none()
    );
}

// go: internal/middleware/auth_test.go::TestExtractApiKey
#[test]
fn extract_api_key_sources() {
    let request = |uri: &str, headers: &[(&str, &str)]| {
        let mut builder = Request::builder().uri(uri);
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        api_key_from_request(&builder.body(Body::empty()).unwrap())
    };
    assert_eq!(
        request("/", &[("authorization", "Bearer test-key-123")]).as_deref(),
        Some("test-key-123")
    );
    assert_eq!(
        request("/", &[("authorization", "bearer test-key")]).as_deref(),
        Some("test-key")
    );
    assert_eq!(
        request("/?key=query-key", &[]),
        None,
        "query key param is rejected"
    );
    assert_eq!(
        request("/?api_key=alt-key", &[]),
        None,
        "query api_key param is rejected"
    );
    assert_eq!(
        request("/?apiKey=camel-key", &[]),
        None,
        "query apiKey param is rejected"
    );
    assert_eq!(
        request("/", &[("x-api-key", "header-key")]).as_deref(),
        Some("header-key")
    );
    assert_eq!(
        request("/", &[("x-goog-api-key", "google-key")]).as_deref(),
        Some("google-key"),
        "Google's SDK sends this header"
    );
    assert_eq!(
        request(
            "/",
            &[
                ("authorization", "Bearer bearer-key"),
                ("x-api-key", "header-key")
            ]
        )
        .as_deref(),
        Some("bearer-key"),
        "Bearer takes priority over X-API-Key"
    );
    assert_eq!(request("/", &[]), None);
    assert_eq!(request("/", &[("authorization", "no-space")]), None);
}

// ---------- hashed / cached keys ----------

fn store_hashed_key(state: &AuthState, id: &str, secret: &str) {
    seed_key(state, id, secret);
    state
        .repo
        .hash_api_key_row(
            id,
            &hash_api_key(secret).unwrap(),
            &api_key_lookup_hash(secret),
            "sk-...",
        )
        .unwrap();
}

async fn auth_request(app: &Router, key: &str) -> (StatusCode, Option<String>) {
    let mut builder = Request::builder()
        .method("POST")
        .uri("/v1/chat/completions");
    if !key.is_empty() {
        builder = builder.header("authorization", format!("Bearer {key}"));
    }
    let response = app
        .clone()
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), 1024)
        .await
        .unwrap();
    (
        status,
        (status == StatusCode::OK).then(|| String::from_utf8_lossy(&body).into_owned()),
    )
}

fn capture_app(state: &AuthState) -> Router {
    Router::new()
        .fallback(any(|request: Request<Body>| async move {
            request
                .extensions()
                .get::<AuthenticatedApiKey>()
                .map(|key| key.0.id.clone())
                .unwrap_or_default()
        }))
        .layer(from_fn_with_state(state.clone(), require_api_key))
}

// go: internal/middleware/auth_hash_test.go::TestRequireApiKey_HashedKey
#[tokio::test]
async fn hashed_key_is_verified_with_argon2() {
    let (state, _dir) = auth_state();
    store_hashed_key(&state, "h1", "sk-hashed-secret-abcdef123456");
    let app = capture_app(&state);
    let (code, captured) = auth_request(&app, "sk-hashed-secret-abcdef123456").await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(
        captured.as_deref(),
        Some("h1"),
        "authenticated key not injected"
    );
    let (code, _) = auth_request(&app, "sk-hashed-secret-abcdef123457").await;
    assert_eq!(
        code,
        StatusCode::UNAUTHORIZED,
        "a wrong plaintext for a hashed row must 401"
    );
}

// go: internal/middleware/auth_hash_test.go::TestRequireApiKey_PlaintextRowIsNotRewritten
#[tokio::test]
async fn plaintext_row_is_not_rewritten_on_use() {
    let (state, _dir) = auth_state();
    let secret = "sk-legacy-plaintext-key-99";
    seed_key(&state, "legacy-1", secret);
    let app = capture_app(&state);
    assert_eq!(auth_request(&app, secret).await.0, StatusCode::OK);
    let after = state
        .repo
        .get_api_key_by_key(secret)
        .unwrap()
        .expect("row still readable by its secret");
    assert!(
        after.key_hash.as_deref().unwrap_or_default().is_empty(),
        "plaintext row was hashed on use"
    );
    assert!(
        state
            .repo
            .find_api_key_by_lookup(&api_key_lookup_hash(secret))
            .unwrap()
            .is_none(),
        "plaintext row was indexed by lookup hash"
    );
    assert_eq!(
        auth_request(&app, secret).await.0,
        StatusCode::OK,
        "key rejected on second use"
    );
}

// go: internal/middleware/auth_hash_test.go::TestRequireApiKey_Rejections
#[tokio::test]
async fn rejected_keys_never_reach_the_handler() {
    let (state, db, _dir) = auth_state_db();
    seed_key(&state, "inactive", "sk-inactive-key");
    seed_key(&state, "expired", "sk-expired-key-1");
    db.with(|conn| {
        conn.execute("UPDATE apiKeys SET isActive=0 WHERE id='inactive'", [])
            .and_then(|_| {
                conn.execute(
                    "UPDATE apiKeys SET expiresAt='2000-01-01T00:00:00Z' WHERE id='expired'",
                    [],
                )
            })
            .map(|_| ())
            .map_err(|error| busbar_db::Error::Internal(error.to_string()))
    })
    .unwrap();
    let app = capture_app(&state);
    for (name, key) in [
        ("missing key", ""),
        ("unknown key", "sk-nope"),
        ("inactive", "sk-inactive-key"),
        ("expired", "sk-expired-key-1"),
    ] {
        let (code, captured) = auth_request(&app, key).await;
        assert_eq!(code, StatusCode::UNAUTHORIZED, "{name}");
        assert!(
            captured.is_none(),
            "{name}: a rejected key still reached the handler"
        );
    }
}

// go: internal/middleware/auth_hash_test.go::TestRequireApiKey_CachePopulatedOnSuccess
#[tokio::test]
async fn successful_authentication_primes_the_cache() {
    let (state, _dir) = auth_state();
    let secret = "sk-cached-secret-value-777";
    store_hashed_key(&state, "c1", secret);
    let app = capture_app(&state);
    assert_eq!(auth_request(&app, secret).await.0, StatusCode::OK);
    assert!(
        cached_api_key(&api_key_lookup_hash(secret)).is_some(),
        "successful authentication did not populate the cache"
    );
    assert_eq!(
        auth_request(&app, secret).await.0,
        StatusCode::OK,
        "cached request rejected"
    );
}

// go: internal/middleware/auth_hash_test.go::TestRequireApiKey_CacheNeverHoldsUnverifiedKeys
#[tokio::test]
async fn cache_never_holds_unverified_keys() {
    let (state, _dir) = auth_state();
    let secret = "sk-guard-secret-12345";
    seed_key(&state, "g1", secret);
    // The lookup hash matches the presented key but the verifier does not.
    state
        .repo
        .hash_api_key_row(
            "g1",
            &hash_api_key("a-different-secret-entirely").unwrap(),
            &api_key_lookup_hash(secret),
            "sk-...",
        )
        .unwrap();
    let app = capture_app(&state);
    assert_eq!(
        auth_request(&app, secret).await.0,
        StatusCode::UNAUTHORIZED,
        "mismatched verifier accepted"
    );
    assert!(
        cached_api_key(&api_key_lookup_hash(secret)).is_none(),
        "a rejected key was cached"
    );
}

// ---------- dashboard gates ----------

// go: internal/middleware/dashboard_auth_test.go::TestStorageMaintenanceAdmittedWhenLoginDisabled
#[tokio::test]
async fn storage_maintenance_is_open_only_when_login_is_off() {
    let (state, _db, _dir) = seeded();
    let app = ok_app(&state, gate!(require_dashboard_auth));
    let paths = [
        "/api/settings/database/prune",
        "/api/settings/database/prune-usage",
        "/api/settings/database/vacuum",
    ];
    set_settings(&state, json!({"requireLogin": false}));
    for path in paths {
        assert_eq!(
            status(&app, "POST", path, &[]).await,
            StatusCode::OK,
            "{path} with requireLogin=false"
        );
    }
    set_settings(&state, json!({"requireLogin": true}));
    for path in paths {
        assert_eq!(
            status(&app, "POST", path, &[]).await,
            StatusCode::UNAUTHORIZED,
            "{path} with requireLogin=true"
        );
    }
    let key = bearer("valid-token");
    assert_eq!(
        status(
            &app,
            "POST",
            "/api/settings/database/prune-usage",
            &[("authorization", &key)]
        )
        .await,
        StatusCode::UNAUTHORIZED
    );
}

// go: internal/middleware/dashboard_auth_test.go::TestBackupExportStaysGatedWhenLoginDisabled
#[tokio::test]
async fn backup_export_stays_gated_when_login_is_off() {
    let (state, _dir) = auth_state();
    set_settings(&state, json!({"requireLogin": false}));
    let app = ok_app(&state, gate!(require_dashboard_auth));
    assert_eq!(
        status(&app, "GET", "/api/settings/database", &[]).await,
        StatusCode::UNAUTHORIZED
    );
}

// go: internal/middleware/dashboard_auth_test.go::TestRequireConsoleLogAuth
#[tokio::test]
async fn console_log_gate_admits_sessions_and_cli_only() {
    let (state, _db, _dir) = seeded();
    let app = ok_app(&state, gate!(require_console_log_auth));
    assert_eq!(
        status(&app, "GET", "/api/translator/console-logs", &[]).await,
        StatusCode::UNAUTHORIZED
    );
    let key = bearer("valid-token");
    assert_eq!(
        status(
            &app,
            "GET",
            "/api/translator/console-logs",
            &[("authorization", &key)]
        )
        .await,
        StatusCode::UNAUTHORIZED
    );
    let cookie = session_cookie_header(&state);
    assert_eq!(
        status(
            &app,
            "GET",
            "/api/translator/console-logs",
            &[("cookie", &cookie)]
        )
        .await,
        StatusCode::OK
    );
    assert_eq!(
        status(
            &app,
            "GET",
            "/api/translator/console-logs",
            &[(CLI_TOKEN_HEADER, &state.cli_token)]
        )
        .await,
        StatusCode::OK
    );
    set_settings(&state, json!({"requireLogin": false}));
    assert_eq!(
        status(&app, "GET", "/api/translator/console-logs", &[]).await,
        StatusCode::OK,
        "an open install keeps its local dashboard"
    );
}

// go: internal/middleware/dashboard_auth_test.go::TestRequireDashboardAuth_ProtectsAntigravityExchange
#[tokio::test]
async fn dashboard_gate_protects_antigravity_exchange() {
    let (state, _dir) = auth_state();
    let app = ok_app(&state, gate!(require_dashboard_auth));
    assert_eq!(
        status(&app, "POST", "/api/oauth/antigravity/exchange", &[]).await,
        StatusCode::UNAUTHORIZED
    );
}

// go: internal/middleware/dashboard_auth_test.go::TestPasswordHeaderIsHonouredOnlyWhereTheHandlerVerifiesIt
#[tokio::test]
async fn password_header_is_honoured_only_on_the_backup_download() {
    let (state, _dir) = auth_state();
    let admin = ok_app(&state, gate!(require_admin_auth));
    let dashboard = ok_app(&state, gate!(require_dashboard_auth));
    let header = [("x-9r-password", "not-the-password")];
    // (path, gated by the admin gate too)
    for (path, admin_gated) in [
        ("/api/version/shutdown", true),
        ("/api/version/update", true),
        ("/admin/health/reset", true),
        ("/api/shutdown", false),
        ("/api/oauth/cursor/auto-import", false),
        ("/api/oauth/kiro/auto-import", false),
    ] {
        if admin_gated {
            assert_eq!(
                status(&admin, "POST", path, &header).await,
                StatusCode::UNAUTHORIZED,
                "admin gate: password header reached {path}"
            );
        }
        assert_eq!(
            status(&dashboard, "POST", path, &header).await,
            StatusCode::UNAUTHORIZED,
            "dashboard gate: password header reached {path}"
        );
    }
    assert!(is_always_protected_path("/api/settings/database"));
    assert_eq!(
        status(&dashboard, "GET", "/api/settings/database", &header).await,
        StatusCode::OK,
        "the header must reach the export handler"
    );
}

// go: internal/middleware/dashboard_auth_test.go::TestPasswordHeaderScopeKeepsOtherCredentialsWorking
#[tokio::test]
async fn password_header_scope_keeps_other_credentials_working() {
    let (state, _dir) = auth_state();
    let admin = ok_app(&state, gate!(require_admin_auth));
    let dashboard = ok_app(&state, gate!(require_dashboard_auth));
    let cookie = session_cookie_header(&state);
    for path in [
        "/api/version/shutdown",
        "/api/version/update",
        "/api/version/auto-update",
        "/api/settings/database",
        "/api/settings/database/prune",
        "/api/settings/database/prune-usage",
        "/api/settings/database/vacuum",
    ] {
        assert!(
            is_always_protected_path(path),
            "{path} must be always-protected"
        );
        assert_eq!(
            status(
                &admin,
                "POST",
                path,
                &[(CLI_TOKEN_HEADER, &state.cli_token)]
            )
            .await,
            StatusCode::OK,
            "admin gate refused the CLI token on {path}"
        );
        assert_eq!(
            status(&dashboard, "POST", path, &[("cookie", &cookie)]).await,
            StatusCode::OK,
            "dashboard gate refused the session cookie on {path}"
        );
    }
}

// go: internal/middleware/dashboard_auth_test.go::TestRequireDashboardPage_Redirects
#[tokio::test]
async fn dashboard_page_redirects_to_login() {
    let (state, _dir) = auth_state();
    let app = ok_app(&state, gate!(require_dashboard_page));
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/dashboard")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FOUND);
    assert_eq!(response.headers()[header::LOCATION], "/login");
    set_settings(&state, json!({"requireLogin": false}));
    assert_eq!(status(&app, "GET", "/dashboard", &[]).await, StatusCode::OK);
}

// go: internal/middleware/dashboard_auth_test.go::TestCommandcodeAutoImportAlwaysProtected
#[tokio::test]
async fn commandcode_auto_import_is_always_protected() {
    let (state, _db, _dir) = seeded();
    set_settings(&state, json!({"requireLogin": false}));
    let app = ok_app(&state, gate!(require_dashboard_auth));
    let path = "/api/oauth/commandcode/auto-import";
    assert_eq!(
        status(&app, "GET", path, &[]).await,
        StatusCode::UNAUTHORIZED,
        "anonymous with requireLogin=false"
    );
    let key = bearer("valid-token");
    assert_eq!(
        status(&app, "GET", path, &[("authorization", &key)]).await,
        StatusCode::UNAUTHORIZED
    );
    let cookie = session_cookie_header(&state);
    assert_eq!(
        status(&app, "GET", path, &[("cookie", &cookie)]).await,
        StatusCode::OK
    );
    assert_eq!(
        status(&app, "GET", path, &[(CLI_TOKEN_HEADER, &state.cli_token)]).await,
        StatusCode::OK
    );
}

// go: internal/middleware/dashboard_auth_test.go::TestRequireDashboardAuthRejectsExpiredApiKey
#[tokio::test]
async fn dashboard_gate_rejects_expired_api_keys() {
    let (state, db, _dir) = auth_state_db();
    seed_key(&state, "expired-1", "expired-dash-token");
    seed_key(&state, "future-1", "future-dash-token");
    let past = (chrono::Utc::now() - chrono::Duration::hours(1))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let future = (chrono::Utc::now() + chrono::Duration::hours(1))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    db.with(|conn| {
        conn.execute(
            "UPDATE apiKeys SET expiresAt=?1 WHERE id='expired-1'",
            [&past],
        )
        .and_then(|_| {
            conn.execute(
                "UPDATE apiKeys SET expiresAt=?1 WHERE id='future-1'",
                [&future],
            )
        })
        .map(|_| ())
        .map_err(|error| busbar_db::Error::Internal(error.to_string()))
    })
    .unwrap();
    let dashboard = ok_app(&state, gate!(require_dashboard_auth));
    let engine = ok_app(&state, gate!(require_api_key));
    let expired = bearer("expired-dash-token");
    let live = bearer("future-dash-token");
    for (key, engine_want) in [(&expired, StatusCode::UNAUTHORIZED), (&live, StatusCode::OK)] {
        let headers = [("authorization", key.as_str())];
        assert_eq!(status(&engine, "POST", "/chat/completions", &headers).await, engine_want);
        // No key signs in to the dashboard, live or not.
        assert_eq!(status(&dashboard, "GET", "/api/connections", &headers).await, StatusCode::UNAUTHORIZED);
    }
}

// ---------- sessions ----------

// go: internal/auth/session_revocation_test.go::TestSessionEpochRevokesOlderTokens
#[tokio::test]
async fn epoch_bump_and_password_change_revoke_older_tokens() {
    let (state, _dir) = auth_state();
    let secret = &*state.jwt_secret;
    let headers = |token: &str| {
        let mut map = HeaderMap::new();
        map.insert(
            header::COOKIE,
            format!("{COOKIE_NAME}={token}").parse().unwrap(),
        );
        map
    };
    // A token minted at epoch 0 with no stored password keeps working.
    let legacy = sign_session(secret, SystemTime::now(), TOKEN_TTL, 0, "").unwrap();
    assert!(current_session(headers(&legacy), &state).await);
    set_settings(&state, json!({"tokenVersion": 1, "password": "hash-a"}));
    assert!(
        !current_session(headers(&legacy), &state).await,
        "an epoch bump must revoke older tokens"
    );
    let current = sign_session(secret, SystemTime::now(), TOKEN_TTL, 1, "hash-a").unwrap();
    assert!(
        current_session(headers(&current), &state).await,
        "a token issued at the current epoch must verify"
    );
    // Same epoch, different stored password hash: the fingerprint alone revokes.
    set_settings(&state, json!({"password": "hash-b"}));
    assert!(
        !current_session(headers(&current), &state).await,
        "a changed password fingerprint must revoke the token"
    );
}

fn node_token(secret: &str, payload: &str) -> String {
    let input = format!(
        "{}.{}",
        URL_SAFE_NO_PAD.encode(br#"{"alg":"HS256","typ":"JWT"}"#),
        URL_SAFE_NO_PAD.encode(payload)
    );
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(input.as_bytes());
    format!("{input}.{}", URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes()))
}

fn cookie_headers(token: &str) -> HeaderMap {
    let mut map = HeaderMap::new();
    map.insert(
        header::COOKIE,
        format!("{COOKIE_NAME}={token}").parse().unwrap(),
    );
    map
}

// Busbar/9Router (Node) sessions carry neither `tv` nor `ph`; they must survive the switch.
#[tokio::test]
async fn legacy_node_token_without_epoch_claims_is_accepted_until_password_change() {
    let (state, _dir) = auth_state();
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
    let legacy = node_token(
        &state.jwt_secret,
        &format!(r#"{{"authenticated":true,"iat":{now},"exp":{}}}"#, now + 3600),
    );
    assert!(current_session(cookie_headers(&legacy), &state).await);
    // With a stored password hash but epoch 0 it is still judged by its epoch alone.
    set_settings(&state, json!({"password": "stored-hash"}));
    assert!(current_session(cookie_headers(&legacy), &state).await);
    // Every password write bumps the epoch, which revokes it.
    write_password(&state, "new-password".into()).await.unwrap();
    assert_eq!(
        current_settings(&state).await.get("tokenVersion").and_then(Value::as_i64),
        Some(1)
    );
    assert!(!current_session(cookie_headers(&legacy), &state).await);
}

#[tokio::test]
async fn mismatching_fingerprint_and_tampered_signature_are_rejected() {
    let (state, _dir) = auth_state();
    set_settings(&state, json!({"password": "stored-hash"}));
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
    let wrong_ph = node_token(
        &state.jwt_secret,
        &format!(r#"{{"authenticated":true,"iat":{now},"exp":{},"tv":0,"ph":"deadbeef"}}"#, now + 3600),
    );
    assert!(!current_session(cookie_headers(&wrong_ph), &state).await);
    let good = sign_session(&state.jwt_secret, SystemTime::now(), TOKEN_TTL, 0, "stored-hash").unwrap();
    assert!(current_session(cookie_headers(&good), &state).await);
    let foreign = node_token(
        "another-secret",
        &format!(r#"{{"authenticated":true,"iat":{now},"exp":{}}}"#, now + 3600),
    );
    assert!(!current_session(cookie_headers(&foreign), &state).await);
    let tampered = format!(
        "{}.{}",
        good.rsplit_once('.').unwrap().0,
        foreign.rsplit_once('.').unwrap().1
    );
    assert!(!current_session(cookie_headers(&tampered), &state).await);
}

// go: internal/auth/session_revocation_test.go::TestSessionClaimSetRefusesRevokedToken
#[tokio::test]
async fn revoked_tokens_do_not_decode_to_claims() {
    let (state, _dir) = auth_state();
    let token = sign_session(&state.jwt_secret, SystemTime::now(), TOKEN_TTL, 0, "").unwrap();
    let mut headers = HeaderMap::new();
    headers.insert(
        header::COOKIE,
        format!("{COOKIE_NAME}={token}").parse().unwrap(),
    );
    assert!(
        current_session_claims(&headers, &state).await.is_some(),
        "a live token must decode"
    );
    set_settings(&state, json!({"tokenVersion": 3, "password": "hash-c"}));
    assert!(
        current_session_claims(&headers, &state).await.is_none(),
        "a revoked token must not decode"
    );
    assert!(!current_session(headers, &state).await);
}

// go: internal/auth/session_revocation_test.go::TestSessionTokenVersion
#[test]
fn token_version_reads_only_non_negative_numbers() {
    let version = |settings: Value| {
        settings
            .get("tokenVersion")
            .and_then(Value::as_i64)
            .filter(|value| *value >= 0)
            .unwrap_or(0)
    };
    assert_eq!(version(json!({})), 0);
    assert_eq!(version(Value::Null), 0);
    assert_eq!(version(json!({"tokenVersion": 7})), 7);
    assert_eq!(version(json!({"tokenVersion": -1})), 0);
    assert_eq!(version(json!({"tokenVersion": "9"})), 0);
}

// go: internal/auth/session_test.go::TestTunnelLoginBlocked
#[test]
fn tunnel_host_is_blocked_without_explicit_access() {
    let mut settings = json!({"tunnelUrl": "https://tunnel.example.com"})
        .as_object()
        .unwrap()
        .clone();
    assert!(
        tunnel_login_blocked("tunnel.example.com", &settings),
        "tunnel host must be blocked without explicit access"
    );
    settings.insert("tunnelDashboardAccess".into(), json!(true));
    assert!(
        !tunnel_login_blocked("tunnel.example.com", &settings),
        "explicit tunnel access must allow login"
    );
    assert!(
        !tunnel_login_blocked("localhost:20130", &settings),
        "local host must never be tunnel-blocked"
    );
    settings.remove("tunnelDashboardAccess");
    assert!(
        tunnel_login_blocked("TUNNEL.example.com:443", &settings),
        "host match ignores case and port"
    );
}

// ---------- login lockouts ----------

fn lock_test_ip(ip: &str, now: SystemTime) {
    for _ in 0..5 {
        record_login_failure(ip, now);
    }
    assert!(
        login_locked(ip, now).is_some(),
        "ip {ip} did not lock after 5 failures"
    );
}

// go: internal/auth/session_lockout_test.go::TestListLoginLockoutsListsOnlyLockedBuckets
#[test]
fn lockout_list_only_shows_locked_buckets() {
    let _guard = isolated_login_tests();
    let now = SystemTime::now();
    for _ in 0..4 {
        record_login_failure("203.0.113.10", now);
    }
    assert!(
        list_login_lockouts(now).is_empty(),
        "unlocked fail bucket listed"
    );
    record_login_failure("203.0.113.10", now);
    lock_test_ip("203.0.113.11", now + Duration::from_millis(10));
    let rows = list_login_lockouts(now + Duration::from_millis(10));
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(
        (rows[0].ip.as_str(), rows[1].ip.as_str()),
        ("203.0.113.11", "203.0.113.10"),
        "newest lock first"
    );
    for row in &rows {
        assert!(
            row.lock_until > now.duration_since(UNIX_EPOCH).unwrap().as_secs(),
            "{}: lock is in the past",
            row.ip
        );
        assert!(row.last_fail_at > 0, "{}: no last fail", row.ip);
        assert!(row.lock_level >= 1, "{}: lock level", row.ip);
        assert_eq!(row.fails, 0, "{}: fails reset on lock", row.ip);
    }
}

// go: internal/auth/session_lockout_test.go::TestClearLoginLockoutClearsExactlyOneIP
#[test]
fn clearing_a_lockout_touches_only_that_ip() {
    let _guard = isolated_login_tests();
    let now = SystemTime::now();
    lock_test_ip("203.0.113.10", now);
    lock_test_ip("203.0.113.11", now + Duration::from_millis(10));
    clear_login_lockout("203.0.113.10");
    assert!(
        login_locked("203.0.113.10", now).is_none(),
        "cleared IP must not be locked"
    );
    assert!(
        login_locked("203.0.113.11", now).is_some(),
        "clearing one IP must not touch the other"
    );
    let rows = list_login_lockouts(now);
    assert_eq!(
        rows.iter().map(|row| row.ip.as_str()).collect::<Vec<_>>(),
        ["203.0.113.11"]
    );
    clear_login_lockout("203.0.113.99");
    assert_eq!(
        list_login_lockouts(now).len(),
        1,
        "clearing an unknown IP is a no-op"
    );
}

// go: internal/auth/session_lockout_test.go::TestListLoginLockoutsCapsAt100
#[test]
fn lockout_list_is_capped_at_100() {
    let _guard = isolated_login_tests();
    let now = SystemTime::now();
    for index in 0..105 {
        lock_test_ip(&format!("203.0.{}.{}", index / 200, index % 200), now);
    }
    assert_eq!(list_login_lockouts(now).len(), 100);
}

// go: internal/auth/clitoken_atomic_test.go::TestCLIToken_SecretFilesAreOwnerOnlyNoTemp
#[test]
fn cli_secret_files_are_owner_only_and_leave_no_temp() {
    let dir = tempfile::tempdir().unwrap();
    assert!(!cli_token_for_data_dir(dir.path()).unwrap().is_empty());
    for relative in ["machine-id", "auth/cli-secret"] {
        let path = dir.path().join(relative);
        let metadata =
            std::fs::metadata(&path).unwrap_or_else(|error| panic!("stat {relative}: {error}"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                metadata.permissions().mode() & 0o777,
                0o600,
                "{relative} mode"
            );
        }
        let _ = metadata;
    }
    for entry in std::fs::read_dir(dir.path().join("auth")).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        assert!(!name.starts_with(".tmp-"), "temp file left behind: {name}");
    }
    assert_eq!(
        cli_token_for_data_dir(dir.path()).unwrap(),
        cli_token_for_data_dir(dir.path()).unwrap(),
        "token must be stable across calls"
    );
}

// ---------- TOTP ----------

// go: internal/auth/totp_test.go::TestGenerateTotpSecretShape
#[test]
fn generated_totp_secrets_are_32_base32_chars() {
    let mut seen = std::collections::HashSet::new();
    for _ in 0..8 {
        let secret = generate_totp_secret().unwrap();
        assert_eq!(secret.len(), 32, "20 bytes, RFC 4648");
        assert!(
            !secret.contains(['0', '1', '8', '9']),
            "{secret} is outside the base32 alphabet"
        );
        assert!(
            totp_code_at(&secret, 59).is_some(),
            "generated secret must decode"
        );
        assert!(seen.insert(secret), "generated secrets must be unique");
    }
}

// go: internal/auth/totp_test.go::TestGenerateBackupCodesShape
#[test]
fn backup_codes_are_unambiguous_and_unique() {
    let codes = generate_backup_codes(10).unwrap();
    assert_eq!(codes.len(), 10);
    let mut seen = std::collections::HashSet::new();
    for code in &codes {
        assert!(
            code.len() == 9 && code.as_bytes()[4] == b'-',
            "backup code {code:?} must be XXXX-XXXX"
        );
        assert!(
            code.chars()
                .filter(|ch| *ch != '-')
                .all(|ch| "ABCDEFGHJKLMNPQRSTUVWXYZ23456789".contains(ch)),
            "backup code {code:?} has a character outside the unambiguous alphabet"
        );
        assert!(seen.insert(code.clone()), "duplicate backup code {code:?}");
    }
}

// go: internal/auth/totp_test.go::TestBackupCodeHashNormalizes
#[test]
fn backup_code_hash_ignores_case_dashes_and_spaces() {
    let code = generate_backup_codes(1).unwrap().remove(0);
    let want = backup_code_hash(&code);
    assert_ne!(want, code, "the hash must not be the code itself");
    for variant in [
        code.to_lowercase(),
        code.replace('-', ""),
        code.replace('-', " ").to_lowercase(),
        format!("  {}  ", code.to_lowercase()),
    ] {
        assert_eq!(backup_code_hash(&variant), want, "{variant:?}");
    }
    assert_ne!(backup_code_hash(&code), backup_code_hash("XXXX-XXXX"));
}

// go: internal/auth/totp_test.go::TestOtpauthUrlShape
#[test]
fn otpauth_url_carries_the_authenticator_parameters() {
    let key = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
    let url = otpauth_url(key, "");
    for want in [
        "otpauth://totp/",
        &format!("secret={key}"),
        "issuer=Busbar",
        "otpauth://totp/Busbar:Busbar?",
        "algorithm=SHA1",
        "digits=6",
        "period=30",
    ] {
        assert!(
            url.contains(want),
            "otpauth URL {url:?} must contain {want:?}"
        );
    }
}

// ---------- token parsing ----------

fn object(value: Value) -> Map<String, Value> {
    value.as_object().unwrap().clone()
}

// go: internal/auth/auth_test.go::TestGetString
#[test]
fn get_string_reads_only_strings() {
    use crate::token::get_string;
    let cases = [
        (json!({"k": "v"}), "v"),
        (json!({}), ""),
        (json!({"k": null}), ""),
        (json!({"k": 42}), ""),
        (json!({"k": true}), ""),
        (json!({"k": 314.0 / 100.0}), ""),
        (json!({"k": ""}), ""),
    ];
    for (map, want) in cases {
        assert_eq!(get_string(Some(&object(map.clone())), "k"), want, "{map}");
    }
    assert_eq!(get_string(None, "k"), "", "nil map");
}

// go: internal/auth/auth_test.go::TestGetInt
#[test]
fn get_int_truncates_numbers_and_ignores_the_rest() {
    use crate::token::get_int;
    let cases = [
        (json!({"k": 42.0}), 42),
        (json!({"k": 42}), 42),
        (json!({"k": -5.0}), -5),
        (json!({"k": 3.99}), 3),
        (json!({"k": 0.0}), 0),
        (json!({}), 0),
        (json!({"k": null}), 0),
        (json!({"k": "42"}), 0),
        (json!({"k": true}), 0),
        (json!({"k": 9_999_999_999_u64}), 9_999_999_999),
    ];
    for (map, want) in cases {
        assert_eq!(get_int(Some(&object(map.clone())), "k"), want, "{map}");
    }
    assert_eq!(get_int(None, "k"), 0);
}

// go: internal/auth/auth_test.go::TestParseTokenFromConnection
#[test]
fn parse_token_from_connection_cases() {
    use crate::token::{TokenInfo, parse_token_from_connection};
    let full = parse_token_from_connection(r#"{"accessToken":"at1","refreshToken":"rt1","expiresAt":"2026-01-01T00:00:00Z","tokenType":"bearer","scope":"read"}"#).unwrap();
    assert_eq!(
        full,
        TokenInfo {
            access_token: "at1".into(),
            refresh_token: "rt1".into(),
            expires_at: "2026-01-01T00:00:00Z".into(),
            token_type: "bearer".into(),
            scope: "read".into(),
        }
    );
    let partial = |data: &str| parse_token_from_connection(data).unwrap();
    assert_eq!(partial(r#"{"accessToken":"at1"}"#).access_token, "at1");
    assert_eq!(partial("{}"), TokenInfo::default());
    assert_eq!(
        partial(r#"{"accessToken":null,"refreshToken":null,"scope":null}"#),
        TokenInfo::default()
    );
    assert_eq!(
        partial(r#"{"accessToken":123,"refreshToken":456}"#),
        TokenInfo::default(),
        "numbers read as missing"
    );
    assert_eq!(
        partial(r#"{"accessToken":"at1","unknownField":"val","nested":{"a":1}}"#).access_token,
        "at1"
    );
    assert!(parse_token_from_connection("not-json").is_err());
    assert!(parse_token_from_connection("").is_err());
}

// go: internal/auth/auth_test.go::TestParseProviderSpecificData
#[test]
fn parse_provider_specific_data_cases() {
    use crate::token::{ProviderSpecificData, parse_provider_specific_data};
    let full = parse_provider_specific_data(r#"{"providerSpecificData":{"clientId":"cid1","clientSecret":"cs1","tokenEndpoint":"https://example.com/token","scope":"read"}}"#).unwrap();
    assert_eq!(
        full,
        ProviderSpecificData {
            client_id: "cid1".into(),
            client_secret: "cs1".into(),
            token_url: "https://example.com/token".into(),
            scope: "read".into(),
        }
    );
    let parse = |data: &str| parse_provider_specific_data(data);
    assert_eq!(
        parse(r#"{"providerSpecificData":{"clientId":"cid1"}}"#)
            .unwrap()
            .client_id,
        "cid1"
    );
    assert_eq!(
        parse(r#"{"providerSpecificData":{}}"#).unwrap(),
        ProviderSpecificData::default()
    );
    assert_eq!(
        parse(r#"{"providerSpecificData":{"clientId":null,"clientSecret":null}}"#).unwrap(),
        ProviderSpecificData::default()
    );
    assert_eq!(
        parse(r#"{"providerSpecificData":{"clientId":"cid1","extra":true}}"#)
            .unwrap()
            .client_id,
        "cid1"
    );
    assert_eq!(
        parse(r#"{"providerSpecificData":{"clientId":"cid1"},"otherField":"val"}"#)
            .unwrap()
            .client_id,
        "cid1"
    );
    for bad in [
        "{}",
        r#"{"providerSpecificData":"not-an-object"}"#,
        "not-json",
        "",
    ] {
        assert!(parse(bad).is_err(), "{bad:?}");
    }
}

// go: internal/auth/auth_test.go::TestIsTokenExpired
#[test]
fn token_expiry_has_a_five_minute_buffer() {
    use crate::token::{TokenInfo, is_token_expired};
    let at = |delta: chrono::Duration| TokenInfo {
        expires_at: (chrono::Utc::now() + delta).to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        ..TokenInfo::default()
    };
    assert!(!is_token_expired(&TokenInfo::default()), "empty expiry");
    assert!(is_token_expired(&TokenInfo {
        expires_at: "not-a-date".into(),
        ..TokenInfo::default()
    }));
    assert!(is_token_expired(&at(chrono::Duration::hours(-1))));
    assert!(is_token_expired(&at(chrono::Duration::seconds(-1))));
    assert!(
        is_token_expired(&at(chrono::Duration::minutes(1))),
        "within the 5 minute buffer"
    );
    assert!(!is_token_expired(&at(chrono::Duration::minutes(10))));
    assert!(!is_token_expired(&at(chrono::Duration::hours(24))));
    assert!(
        is_token_expired(&at(chrono::Duration::zero())),
        "exactly now counts as expired"
    );
}

// go: internal/auth/auth_test.go::TestRefreshToken_preHttpErrors
#[tokio::test]
async fn refresh_token_fails_before_any_request() {
    use crate::token::{ProviderSpecificData, TokenInfo, refresh_token};
    let http = reqwest::Client::new();
    for (token, url) in [("", "http://example.com/token"), ("rt1", ""), ("", "")] {
        let token = TokenInfo {
            refresh_token: token.into(),
            ..TokenInfo::default()
        };
        let psd = ProviderSpecificData {
            token_url: url.into(),
            ..ProviderSpecificData::default()
        };
        assert!(
            refresh_token(&http, &token, &psd).await.is_err(),
            "{token:?} {url:?}"
        );
    }
}

// go: internal/auth/auth_test.go::TestRefreshToken_httpCallFails
#[tokio::test]
async fn refresh_token_reports_transport_failure() {
    use crate::token::{ProviderSpecificData, TokenInfo, refresh_token};
    let token = TokenInfo {
        access_token: "old-at".into(),
        refresh_token: "rt1".into(),
        ..TokenInfo::default()
    };
    let psd = ProviderSpecificData {
        client_id: "cid1".into(),
        client_secret: "cs1".into(),
        token_url: "http://127.0.0.1:1/refresh".into(),
        scope: "read".into(),
    };
    assert!(
        refresh_token(&reqwest::Client::new(), &token, &psd)
            .await
            .is_err()
    );
}

// go: internal/auth/auth_test.go::TestRefreshToken_invalidUrl
#[tokio::test]
async fn refresh_token_rejects_an_invalid_url() {
    use crate::token::{ProviderSpecificData, TokenInfo, refresh_token};
    let token = TokenInfo {
        refresh_token: "rt1".into(),
        ..TokenInfo::default()
    };
    let psd = ProviderSpecificData {
        token_url: "://invalid-url".into(),
        ..ProviderSpecificData::default()
    };
    assert!(
        refresh_token(&reqwest::Client::new(), &token, &psd)
            .await
            .is_err()
    );
}

/// Expiry grants access, so a value nobody can read must deny.
#[tokio::test]
async fn an_unreadable_expiry_denies_and_an_empty_one_never_expires() {
    let (state, db, _dir) = auth_state_db();
    let app = ok_app(&state, gate!(require_api_key));
    for (number, (stored, want)) in [
        ("", StatusCode::OK),
        ("tomorrow", StatusCode::UNAUTHORIZED),
        ("2999-01-01", StatusCode::UNAUTHORIZED),
        ("2999-01-01T00:00:00.000Z", StatusCode::OK),
    ]
    .into_iter()
    .enumerate()
    {
        // One key per case: an accepted key is cached process-wide.
        let token = format!("expiry-case-{number}");
        seed_key(&state, &token, &token);
        db.with(|conn| {
            conn.execute("UPDATE apiKeys SET expiresAt=?1 WHERE id=?2", [stored, &token])
                .map(|_| ())
                .map_err(|error| busbar_db::Error::Internal(error.to_string()))
        })
        .unwrap();
        let auth = bearer(&token);
        let got = status(&app, "GET", "/v1/chat/completions", &[("authorization", &auth)]).await;
        assert_eq!(got, want, "expiresAt={stored:?}");
    }
}
