use super::auto_import_from;
use std::fs;

async fn response_body(response: axum::response::Response) -> serde_json::Value {
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

// go: internal/handlers/oauth/commandcode_import_test.go::TestHandleCommandcodeAutoImport_Found
#[tokio::test]
async fn auto_import_reads_existing_auth_file() {
    let home = tempfile::tempdir().expect("temp home");
    let auth_dir = home.path().join(".commandcode");
    fs::create_dir_all(&auth_dir).unwrap();
    fs::write(auth_dir.join("auth.json"), r#"{"apiKey":"user_abc123","userId":"u-1","userName":"lwx","keyName":"legion5","authenticatedAt":"2026-12-01T00:00:00Z"}"#).unwrap();
    let response = auto_import_from(Some(home.path()));
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    let body = response_body(response).await;
    assert_eq!(body["found"], true);
    assert_eq!(body["apiKey"], "user_abc123");
    assert_eq!(body["userId"], "u-1");
    assert_eq!(body["userName"], "lwx");
    assert_eq!(body["keyName"], "legion5");
    assert_eq!(body["authenticatedAt"], "2026-12-01T00:00:00Z");
    assert_eq!(
        body["source"],
        auth_dir.join("auth.json").display().to_string()
    );
}

// go: internal/handlers/oauth/commandcode_import_test.go::TestHandleCommandcodeAutoImport_MissingFile
#[tokio::test]
async fn auto_import_reports_missing_auth_file() {
    let home = tempfile::tempdir().expect("temp home");
    let response = auto_import_from(Some(home.path()));
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    let body = response_body(response).await;
    assert_eq!(body["found"], false);
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .replace('\\', "/")
            .contains(".commandcode/auth.json")
    );
}

// go: internal/handlers/oauth/commandcode_import_test.go::TestHandleCommandcodeAutoImport_UnusableFiles
#[tokio::test]
async fn auto_import_ignores_unusable_auth_files() {
    let home = tempfile::tempdir().expect("temp home");
    let auth_path = home.path().join(".commandcode/auth.json");
    fs::create_dir_all(auth_path.parent().unwrap()).unwrap();
    for body in [
        r#"{"apiKey":""}"#,
        r#"{"apiKey":"   "}"#,
        r#"{"apiKey":42}"#,
        "{not json",
    ] {
        fs::write(&auth_path, body).unwrap();
        let response = auto_import_from(Some(home.path()));
        assert_eq!(response.status(), axum::http::StatusCode::OK, "{body}");
        assert_eq!(response_body(response).await["found"], false, "{body}");
    }
}
