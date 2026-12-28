use super::super::test_support::{call, test_state};
use axum::http::StatusCode;
use serde_json::json;

const KEY: &str = "sk-handlerimport-0123456789abcdef";
const ID: &str = "550e8400-e29b-41d4-a716-446655440111";

async fn import(
    state: &crate::ApiState,
    value: serde_json::Value,
) -> (StatusCode, serde_json::Value) {
    call(state, "POST", "/api/keys/import", Some(&value.to_string())).await
}

async fn state_open() -> (tempfile::NamedTempFile, crate::ApiState) {
    let (file, state) = test_state();
    state
        .repo
        .update_settings_raw(json!({"requireLogin": false}).as_object().unwrap())
        .unwrap();
    (file, state)
}

// go: internal/handlers/dashboard/apikeys_note_roundtrip_test.go::TestImportApiKeyNoteRoundTrips
#[tokio::test]
async fn api2_import_api_key_note_round_trips() {
    let (_file, state) = state_open().await;
    let body = json!({"id":ID,"key":KEY,"name":"Imported","note":"runs the nightly billing batch"});
    let (status, created) = import(&state, body.clone()).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["note"], "runs the nightly billing batch");
    let (status, listed) = call(&state, "GET", "/api/keys", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        listed.as_array().unwrap()[0]["note"],
        "runs the nightly billing batch"
    );
    let (status, _) = import(&state, body).await;
    assert_eq!(status, StatusCode::OK);
    let (_, listed) = call(&state, "GET", "/api/keys", None).await;
    assert_eq!(
        listed.as_array().unwrap()[0]["note"],
        "runs the nightly billing batch"
    );
}

// go: internal/handlers/dashboard/apikeys_note_roundtrip_test.go::TestImportApiKeyNoteIsBounded
#[tokio::test]
async fn api2_import_api_key_note_is_bounded() {
    let (_file, state) = state_open().await;
    let body = json!({"id":"550e8400-e29b-41d4-a716-446655440112","key":KEY,"name":"Imported","note":"a".repeat(501)});
    assert_eq!(import(&state, body).await.0, StatusCode::BAD_REQUEST);
}

// go: internal/handlers/dashboard/apikeys_note_roundtrip_test.go::TestApiKeyNoteSurvivesExportAndRestore
#[tokio::test]
async fn api2_api_key_note_survives_export_and_restore() {
    let (_file, state) = state_open().await;
    let (status, created) = call(&state, "POST", "/api/keys", Some(r#"{"name":"Noted"}"#)).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let id = created["id"].as_str().unwrap();
    let (status, body) = call(
        &state,
        "PUT",
        &format!("/api/keys/{id}"),
        Some(r#"{"note":"billing for team beta"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let request = axum::http::Request::builder()
        .uri("/api/settings/database?scope=apiKeys")
        .header(busbar_auth::CLI_TOKEN_HEADER, state.auth.cli_token.as_ref())
        .body(axum::body::Body::empty())
        .unwrap();
    use tower::ServiceExt;
    let response = crate::routes()
        .dashboard
        .with_state(state.clone())
        .oneshot(request)
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let payload: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let row = payload["apiKeys"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == id)
        .unwrap();
    assert_eq!(row["note"], "billing for team beta");
    let request = axum::http::Request::builder()
        .method("POST")
        .uri("/api/settings/database")
        .header("content-type", "application/json")
        .header(busbar_auth::CLI_TOKEN_HEADER, state.auth.cli_token.as_ref())
        .body(axum::body::Body::from(payload.to_string()))
        .unwrap();
    let response = crate::routes()
        .dashboard
        .with_state(state.clone())
        .oneshot(request)
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let (_, listed) = call(&state, "GET", "/api/keys", None).await;
    assert_eq!(
        listed.as_array().unwrap()[0]["note"],
        "billing for team beta"
    );
}
