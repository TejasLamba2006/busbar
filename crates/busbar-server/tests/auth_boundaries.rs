use axum::{
    body::Body,
    http::{Request, StatusCode, header},
};
use busbar_auth::{AuthState, derive_cli_token, load_or_create_secret};
use busbar_db::{Db, repo::Repo};
use busbar_server::{AppState, Config, build_router};
use serde_json::json;
use std::sync::Arc;
use tempfile::TempDir;
use tower::ServiceExt;

#[test]
fn full_router_builds_without_duplicate_routes() {
    let (_dir, state) = state();
    let _router = build_router(state);
}

fn state() -> (TempDir, AppState) {
    let dir = tempfile::tempdir().expect("temporary data directory");
    let config = Config {
        host: "127.0.0.1".into(),
        port: 0,
        data_dir: dir.path().into(),
        jwt_secret: Some("jwt-test-secret".into()),
        initial_password: Some("different-initial-password".into()),
        ..Default::default()
    };
    let db = Db::open(config.db_path()).expect("database");
    busbar_db::schema::ensure_core_schema(&db).expect("schema");
    let repo = Arc::new(Repo::new(db.clone()));
    let machine_id = load_or_create_secret(&dir.path().join("machine-id"), 16).expect("machine id");
    let cli_secret =
        load_or_create_secret(&dir.path().join("auth/cli-secret"), 32).expect("CLI secret");
    let auth = AuthState {
        repo: repo.clone(),
        jwt_secret: "jwt-test-secret".into(),
        cli_token: derive_cli_token(&machine_id, &cli_secret).into(),
        initial_password: Some("different-initial-password".into()),
    };
    let (shutdown, _) = tokio::sync::broadcast::channel(1);
    let chat = busbar_chat::ChatState::new(db.clone(), repo.clone());
    let state = AppState::from(busbar_server::AppParts {
        config: Arc::new(config),
        db,
        repo,
        auth,
        http: reqwest::Client::new(),
        token_refresher: Arc::new(busbar_auth::token_refresh::NoRefresher),
        shutdown,
        stop_requested: tokio_util::sync::CancellationToken::new(),
        draining: Arc::default(),
        chat,
        console_log: busbar_api::system::install_console_log(),
    });
    (dir, state)
}

#[tokio::test]
async fn public_health_is_live_and_engine_routes_require_credentials() {
    let (_dir, state) = state();
    let router = build_router(state.clone());
    let response = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/health")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    let payload: serde_json::Value = serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("health body"),
    )
    .expect("health JSON");
    assert_eq!(payload["status"], "ok");
    assert!(payload["stall"]["count"].as_i64().is_some());
    assert!(payload["stall"]["maxMs"].as_i64().is_some());
    let response = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/health")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    let response = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/setup")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    let response = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/settings/database/stats")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let response = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/translator/console-logs")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let response = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/version/status")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    let response = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/chat/completions")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    state
        .draining
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let response = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/health")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("draining health response");
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let payload: serde_json::Value = serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("health body"),
    )
    .expect("health JSON");
    assert_eq!(payload["status"], "draining");
}

#[tokio::test]
async fn dashboard_gate_redirect_and_admin_boundary_are_distinct() {
    let (_dir, state) = state();
    let router = build_router(state);
    let response = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/dashboard")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::FOUND);
    assert_eq!(
        response
            .headers()
            .get(header::LOCATION)
            .expect("login location"),
        "/login"
    );
    let response = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/version/shutdown")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn login_returns_cookie_logout_clears_it_and_wrong_password_is_rejected() {
    let (_dir, state) = state();
    busbar_auth::write_password(&state.auth, "different-initial-password".into())
        .await
        .expect("store dashboard password");
    let router = build_router(state);
    let response = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/auth/login")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"password":"different-initial-password"}).to_string(),
                ))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    let cookie = response
        .headers()
        .get(header::SET_COOKIE)
        .expect("session cookie")
        .to_str()
        .expect("cookie value");
    let token = cookie.split(';').next().expect("cookie pair");
    let authenticated = router
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/auth/status")
                .header(header::COOKIE, token)
                .body(Body::empty())
                .expect("authenticated status request"),
        )
        .await
        .expect("authenticated status response");
    let status: serde_json::Value = serde_json::from_slice(
        &axum::body::to_bytes(authenticated.into_body(), usize::MAX)
            .await
            .expect("authenticated status body"),
    )
    .expect("authenticated status JSON");
    assert_eq!(status["authenticated"], true);
    assert!(
        cookie.contains("auth_token=")
            && cookie.contains("HttpOnly")
            && cookie.contains("SameSite=Lax")
    );
    let response = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/auth/logout")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert!(
        response
            .headers()
            .get(header::SET_COOKIE)
            .expect("cleared cookie")
            .to_str()
            .expect("cookie")
            .contains("Max-Age=0")
    );
    let response = router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/auth/login")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"password":"bad"}"#))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}
