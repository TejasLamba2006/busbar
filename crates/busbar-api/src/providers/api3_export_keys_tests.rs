use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::tests::test_state;
use crate::providers;

fn insert_connection(
    state: &crate::ApiState,
    id: &str,
    provider: &str,
    auth_type: &str,
    data: Value,
) {
    state
        .repo
        .create_provider_connection(
            id,
            provider,
            auth_type,
            "fixture",
            None,
            data.as_object().unwrap(),
        )
        .unwrap();
}

// go: internal/handlers/dashboard/export_keys_test.go::TestHandleExportProviderKeys
#[tokio::test]
async fn export_keys_returns_provider_secrets_and_empty_lists() {
    let (_file, state) = test_state();
    insert_connection(
        &state,
        "conn-a",
        "anthropic",
        "apikey",
        json!({"apiKey":"sk-ant-12345"}),
    );
    insert_connection(
        &state,
        "conn-b",
        "anthropic",
        "oauth",
        json!({"accessToken":"tok-ant-67890"}),
    );
    let app = providers::dashboard_routes().with_state(state);
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/providers/anthropic/export-keys")
                .header(busbar_auth::CLI_TOKEN_HEADER, "cli-secret")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let payload: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(payload["connections"].as_array().unwrap().len(), 2);
    assert!(
        body.windows(b"sk-ant-12345".len())
            .any(|window| window == b"sk-ant-12345")
    );
    assert!(
        body.windows(b"tok-ant-67890".len())
            .any(|window| window == b"tok-ant-67890")
    );
    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/providers/emptyprovider/export-keys")
                .header(busbar_auth::CLI_TOKEN_HEADER, "cli-secret")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let payload: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(payload["connections"].as_array().unwrap().len(), 0);
}

// go: internal/handlers/dashboard/export_keys_privilege_test.go::TestExportProviderKeysDeniesEngineClientKeys
#[tokio::test]
async fn export_keys_denies_engine_key() {
    let (_file, state) = test_state();
    insert_connection(
        &state,
        "conn-secret",
        "deepseek",
        "apikey",
        json!({"apiKey":"provider-secret"}),
    );
    let app = providers::dashboard_routes().with_state(state);
    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/providers/deepseek/export-keys")
                .header("authorization", "Bearer engine-key")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert!(!String::from_utf8_lossy(&body).contains("provider-secret"));
}

// go: internal/handlers/dashboard/export_keys_privilege_test.go::TestExportProviderKeysStillServesDashboardCredentials
#[tokio::test]
async fn export_keys_accepts_dashboard_cli_credential() {
    let (_file, state) = test_state();
    insert_connection(
        &state,
        "conn-secret",
        "deepseek",
        "apikey",
        json!({"apiKey":"provider-secret"}),
    );
    let app = providers::dashboard_routes().with_state(state);
    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/providers/deepseek/export-keys")
                .header(busbar_auth::CLI_TOKEN_HEADER, "cli-secret")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert!(String::from_utf8_lossy(&body).contains("provider-secret"));
}
