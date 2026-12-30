use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use busbar_db::{Db, repo::Repo, schema::ensure_core_schema};
use serde_json::Value;
use tower::ServiceExt;

use crate::{ApiState, providers};

pub(super) fn test_state() -> (tempfile::NamedTempFile, ApiState) {
    let file = tempfile::NamedTempFile::new().unwrap();
    let db = Db::open(file.path()).unwrap();
    ensure_core_schema(&db).unwrap();
    let repo = std::sync::Arc::new(Repo::new(db.clone()));
    let state = ApiState::from(crate::ApiParts {
        config: std::sync::Arc::new(busbar_core::config::Config::isolated()),
        db: db.clone(),
        repo: repo.clone(),
        auth: busbar_auth::AuthState {
            repo: repo.clone(),
            jwt_secret: std::sync::Arc::from("test-secret"),
            cli_token: std::sync::Arc::from("cli-secret"),
            initial_password: None,
        },
        http: reqwest::Client::new(),
        token_refresher: std::sync::Arc::new(busbar_auth::token_refresh::NoRefresher),
        process_runner: crate::system::process::default_runner(),
        chat: busbar_chat::ChatState::new(db, repo),
        console_log: crate::system::install_console_log(),
        shutdown: tokio::sync::broadcast::channel(1).0,
        draining: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
    });
    (file, state)
}

#[tokio::test]
async fn raw_provider_key_export_rejects_without_dashboard_session() {
    let (_file, state) = test_state();
    let mut secret = busbar_db::repo::Obj::new();
    secret.insert("apiKey".into(), serde_json::json!("provider-secret"));
    state
        .repo
        .create_provider_connection("provider-id", "openai", "apikey", "primary", None, &secret)
        .unwrap();

    let response = providers::dashboard_routes()
        .with_state(state)
        .oneshot(
            Request::builder()
                .uri("/api/providers/openai/export-keys")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert!(!String::from_utf8_lossy(&body).contains("provider-secret"));
}

#[tokio::test]
async fn provider_catalog_returns_section_and_provider_metadata() {
    let (_file, state) = test_state();
    let response = providers::dashboard_routes()
        .with_state(state)
        .oneshot(
            Request::builder()
                .uri("/api/providers/catalog")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let payload = serde_json::from_slice::<Value>(&body).unwrap();
    assert!(
        payload["sections"]
            .as_array()
            .is_some_and(|sections| !sections.is_empty())
    );
    assert!(payload["noAuth"].is_array());
}
