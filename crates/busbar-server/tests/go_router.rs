use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use busbar_auth::{AuthState, derive_cli_token, load_or_create_secret};
use busbar_db::{Db, repo::Repo};
use busbar_server::{AppState, build_router};
use std::sync::Arc;
use tempfile::TempDir;
use tower::ServiceExt;

fn state() -> (TempDir, AppState) {
    let dir = tempfile::tempdir().expect("temporary data directory");
    let config = busbar_core::config::Config {
        host: "127.0.0.1".into(),
        port: 0,
        data_dir: dir.path().into(),
        jwt_secret: Some("router-test-secret".into()),
        initial_password: Some("initial-test-password".into()),
        ..Default::default()
    };
    let db = Db::open(config.db_path()).expect("database");
    busbar_db::schema::ensure_core_schema(&db).expect("core schema");
    let repo = Arc::new(Repo::new(db.clone()));
    let machine_id = load_or_create_secret(&dir.path().join("machine-id"), 16).expect("machine ID");
    let cli_secret =
        load_or_create_secret(&dir.path().join("auth/cli-secret"), 32).expect("CLI secret");
    let auth = AuthState {
        repo: repo.clone(),
        jwt_secret: "router-test-secret".into(),
        cli_token: derive_cli_token(&machine_id, &cli_secret).into(),
        initial_password: Some("initial-test-password".into()),
    };
    let (shutdown, _) = tokio::sync::broadcast::channel(1);
    let state = AppState::from(busbar_server::AppParts {
        config: Arc::new(config),
        db: db.clone(),
        repo: repo.clone(),
        auth,
        http: reqwest::Client::new(),
        token_refresher: Arc::new(busbar_auth::token_refresh::NoRefresher),
        shutdown,
        stop_requested: tokio_util::sync::CancellationToken::new(),
        draining: Arc::default(),
        chat: busbar_chat::ChatState::new(db, repo),
        console_log: busbar_api::system::install_console_log(),
    });
    (dir, state)
}

async fn request(router: &busbar_server::App, method: &str, path: &str) -> StatusCode {
    router
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response")
        .status()
}

// go: internal/handlers/router_test.go::TestSetupRoutes
#[tokio::test]
async fn go_setup_routes() {
    let (_dir, state) = state();
    let router = build_router(state);
    assert_ne!(
        request(&router, "POST", "/v1/chat/completions").await,
        StatusCode::NOT_FOUND
    );
}

// go: internal/handlers/router_test.go::TestSetupRoutes_OAuthEndpointsMounted
#[tokio::test]
async fn go_setup_routes_oauth_endpoints_mounted() {
    let (_dir, state) = state();
    let router = build_router(state);
    let endpoints = [
        ("POST", "/api/oauth/freebuff/initiate"),
        ("POST", "/api/oauth/freebuff/poll"),
        ("GET", "/api/oauth/freebuff/session"),
        ("POST", "/api/oauth/freebuff/session/switch"),
        ("GET", "/api/oauth/antigravity/authorize"),
        ("POST", "/api/oauth/antigravity/exchange"),
    ];
    for (method, path) in endpoints {
        assert_ne!(
            request(&router, method, path).await,
            StatusCode::NOT_FOUND,
            "{method} {path}"
        );
    }
}

// go: internal/handlers/router_test.go::TestSetupServerRouter_SSOLoginRoutesArePublic
#[tokio::test]
async fn go_sso_login_routes_are_public() {
    let (_dir, state) = state();
    let router = build_router(state);
    for path in [
        "/api/auth/saml/metadata",
        "/api/auth/oidc/start",
        "/api/auth/oidc/callback",
        "/api/auth/saml/start",
    ] {
        let status = request(&router, "GET", path).await;
        assert_ne!(status, StatusCode::UNAUTHORIZED, "{path}");
        assert_ne!(status, StatusCode::NOT_FOUND, "{path}");
    }
    let status = request(&router, "POST", "/api/auth/saml/acs").await;
    assert_ne!(status, StatusCode::UNAUTHORIZED);
    assert_ne!(status, StatusCode::NOT_FOUND);
}

// go: internal/handlers/router_test.go::TestSetupServerRouter_VersionPublic
#[tokio::test]
async fn go_setup_server_router_version_public() {
    let (_dir, state) = state();
    let router = build_router(state);
    for path in [
        "/version",
        "/api/version",
        "/api/version/status",
        "/api/version/check",
    ] {
        let status = request(&router, "GET", path).await;
        assert_ne!(status, StatusCode::UNAUTHORIZED, "{path}");
        assert_ne!(status, StatusCode::NOT_FOUND, "{path}");
    }
}

// go: internal/tunnel/tunnel_test.go::TestStatusWithoutProcess
#[tokio::test]
async fn go_tunnel_status_without_process() {
    let (_dir, state) = state();
    let settings = serde_json::json!({
        "requireLogin": false,
        "tunnelEnabled": true,
        "tunnelUrl": "https://saved.trycloudflare.com"
    })
    .as_object()
    .expect("object settings")
    .clone();
    state
        .repo
        .update_settings_raw(&settings)
        .expect("seed settings");
    let router = build_router(state);
    let response = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/tunnel/status")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("status body");
    let value: serde_json::Value = serde_json::from_slice(&body).expect("status JSON");
    assert_eq!(value["tunnel"]["running"], false);
    assert_eq!(value["tunnel"]["enabled"], false);
    assert_eq!(
        value["tunnel"]["tunnelUrl"],
        "https://saved.trycloudflare.com"
    );
}

// go: internal/handlers/router_test.go::TestSetupServerRouter_TunnelRepairOriginIsLive
#[tokio::test]
async fn go_tunnel_repair_origin_is_live() {
    let (_dir, state) = state();
    let mut settings = serde_json::Map::new();
    settings.insert("requireLogin".into(), serde_json::Value::Bool(false));
    settings.insert("requireApiKey".into(), serde_json::Value::Bool(false));
    state
        .repo
        .update_settings_raw(&settings)
        .expect("seed settings");
    let router = build_router(state);
    let response = router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/tunnel/repair-origin")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("repair body");
    let value: serde_json::Value = serde_json::from_slice(&body).expect("repair JSON");
    assert!(
        value["error"]
            .as_str()
            .is_some_and(|message| message.contains("Cloudflare API token"))
    );
}

// go: internal/tunnel/tunnel_test.go::TestDisableIsIdempotent
#[tokio::test]
async fn go_tunnel_disable_is_idempotent() {
    let (_dir, state) = state();
    let settings = serde_json::json!({"requireLogin": false, "tunnelEnabled": false})
        .as_object()
        .expect("object settings")
        .clone();
    state
        .repo
        .update_settings_raw(&settings)
        .expect("seed settings");
    let router = build_router(state.clone());
    let response = router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/tunnel/disable")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("disable body");
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&body).expect("disable JSON")["success"],
        true
    );
    let settings = state.repo.get_settings_raw().expect("saved settings");
    assert_eq!(settings["tunnelEnabled"], false);
    // Go's disable writes only `tunnelEnabled`; the live URL lives in the tunnel state file.
    assert!(settings.get("tunnelUrl").is_none());
}
