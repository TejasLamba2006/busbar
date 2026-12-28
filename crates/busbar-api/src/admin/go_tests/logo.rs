use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use serde_json::{Value, json};

use super::super::test_support::{send, test_state, with_data_dir};

const BOUNDARY: &str = "logoBoundary123";
const PNG: &str = "\u{89}PNG\r\n\u{1a}\n";

fn setup() -> (tempfile::TempDir, tempfile::NamedTempFile, crate::ApiState) {
    let dir = tempfile::tempdir().unwrap();
    let (file, mut state) = test_state();
    with_data_dir(&mut state, dir.path());
    (dir, file, state)
}

fn multipart_body(filename: &str, content: &str) -> String {
    format!(
        "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\nContent-Type: application/octet-stream\r\n\r\n{content}\r\n--{BOUNDARY}--\r\n"
    )
}

fn upload_request(filename: &str, content: &str) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri("/api/settings/logo")
        .header(
            "content-type",
            format!("multipart/form-data; boundary={BOUNDARY}"),
        )
        .body(Body::from(multipart_body(filename, content).into_bytes()))
        .unwrap()
}

async fn upload(state: &crate::ApiState, filename: &str, content: &str) -> (StatusCode, Value) {
    let (status, _, body) = send(state, upload_request(filename, content)).await;
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

async fn put_settings(state: &crate::ApiState, body: &str) -> StatusCode {
    let request = Request::builder()
        .method("PUT")
        .uri("/api/settings")
        .header("content-type", "application/json")
        .body(Body::from(body.to_owned()))
        .unwrap();
    send(state, request).await.0
}

async fn get(
    state: &crate::ApiState,
    path: &str,
) -> (StatusCode, axum::http::HeaderMap, bytes::Bytes) {
    send(
        state,
        Request::builder().uri(path).body(Body::empty()).unwrap(),
    )
    .await
}

fn uploads(dir: &Path, name: &str) -> std::path::PathBuf {
    dir.join("uploads").join(name)
}

// go: internal/handlers/dashboard/logo_upload_test.go::TestUploadLogoStoresFileAndRewritesSetting
#[tokio::test]
async fn upload_logo_stores_file_and_rewrites_setting() {
    let (dir, _f, state) = setup();
    let (status, payload) = upload(&state, "my-brand.png", &format!("{PNG}fake-bytes")).await;
    assert_eq!(status, 200, "{payload}");
    assert_eq!(payload["appLogoUrl"], "/uploads/logo.png");
    let stored = std::fs::read(uploads(dir.path(), "logo.png")).unwrap();
    assert!(String::from_utf8_lossy(&stored).contains("fake-bytes"));
    assert_eq!(
        state.repo.get_settings_raw().unwrap()["appLogoUrl"],
        "/uploads/logo.png"
    );
}

// go: internal/handlers/dashboard/logo_upload_test.go::TestUploadLogoRejectsUnsupportedType
#[tokio::test]
async fn upload_logo_rejects_unsupported_type() {
    let (dir, _f, state) = setup();
    let (status, body) = upload(&state, "payload.php", "<?php echo 1; ?>").await;
    assert_eq!(status, 400, "{body}");
    assert!(
        !uploads(dir.path(), "logo.php").exists(),
        "an unsupported upload was written to disk"
    );
}

// go: internal/handlers/dashboard/logo_upload_test.go::TestUploadLogoRejectsOversizeFile
#[tokio::test]
async fn upload_logo_rejects_oversize_file() {
    let (dir, _f, state) = setup();
    let (status, body) = upload(&state, "huge.png", &"A".repeat((2 << 20) + 1024)).await;
    assert_eq!(status, 400, "{body}");
    assert!(
        !uploads(dir.path(), "logo.png").exists(),
        "an oversize upload was left on disk"
    );
}

// go: internal/handlers/dashboard/logo_upload_test.go::TestUploadLogoReplacesPreviousExtension
#[tokio::test]
async fn upload_logo_replaces_previous_extension() {
    let (dir, _f, state) = setup();
    assert_eq!(
        upload(
            &state,
            "first.svg",
            "<svg xmlns='http://www.w3.org/2000/svg'/>"
        )
        .await
        .0,
        200
    );
    assert_eq!(
        upload(&state, "second.png", &format!("{PNG}second"))
            .await
            .0,
        200
    );
    assert!(
        !uploads(dir.path(), "logo.svg").exists(),
        "the previous logo.svg survived a PNG upload"
    );
    assert!(uploads(dir.path(), "logo.png").exists());
}

// go: internal/handlers/dashboard/logo_upload_test.go::TestServeUploadsRejectsTraversal
#[tokio::test]
async fn serve_uploads_rejects_traversal() {
    let (dir, _f, state) = setup();
    std::fs::write(dir.path().join("secret.txt"), "do not serve").unwrap();
    for path in [
        "/uploads/../secret.txt",
        "/uploads/..%2fsecret.txt",
        "/uploads/logo.php",
        "/uploads/other.png",
    ] {
        let (status, _, body) = get(&state, path).await;
        assert_eq!(status, 404, "GET {path}");
        assert!(
            !String::from_utf8_lossy(&body).contains("do not serve"),
            "GET {path} served a file outside uploads"
        );
    }
}

// go: internal/handlers/dashboard/logo_upload_test.go::TestServeUploadsServesStoredLogo
#[tokio::test]
async fn serve_uploads_serves_stored_logo() {
    let (_dir, _f, state) = setup();
    assert_eq!(
        upload(
            &state,
            "brand.svg",
            "<svg xmlns='http://www.w3.org/2000/svg'></svg>"
        )
        .await
        .0,
        200
    );
    let (status, headers, body) = get(&state, "/uploads/logo.svg").await;
    assert_eq!(status, 200);
    assert_eq!(headers["content-type"], "image/svg+xml");
    assert_eq!(headers["x-content-type-options"], "nosniff");
    assert!(String::from_utf8_lossy(&body).contains("<svg"));
}

// go: internal/handlers/dashboard/logo_upload_test.go::TestServeUploadsMissingLogo404
#[tokio::test]
async fn serve_uploads_missing_logo_is_404() {
    let (_dir, _f, state) = setup();
    assert_eq!(get(&state, "/uploads/logo.png").await.0, 404);
}

// go: internal/handlers/dashboard/logo_upload_test.go::TestClearingAppLogoUrlRemovesUploadedFile
#[tokio::test]
async fn clearing_app_logo_url_removes_uploaded_file() {
    let (dir, _f, state) = setup();
    assert_eq!(
        upload(&state, "brand.png", &format!("{PNG}bytes")).await.0,
        200
    );
    let stored = uploads(dir.path(), "logo.png");
    assert!(stored.exists());
    assert_eq!(put_settings(&state, r#"{"appLogoUrl":""}"#).await, 200);
    assert!(
        !stored.exists(),
        "clearing appLogoUrl left the uploaded file on disk"
    );
    assert_eq!(get(&state, "/uploads/logo.png").await.0, 404);
}

// go: internal/handlers/dashboard/logo_upload_test.go::TestClearingAppLogoUrlKeepsOperatorOwnedFile
#[tokio::test]
async fn clearing_app_logo_url_keeps_operator_owned_file() {
    let (dir, _f, state) = setup();
    let own = dir.path().join("my-logo.png");
    std::fs::write(&own, "operator asset").unwrap();
    assert_eq!(
        put_settings(&state, r#"{"appLogoUrl":"/my-logo.png"}"#).await,
        200
    );
    assert_eq!(put_settings(&state, r#"{"appLogoUrl":""}"#).await, 200);
    assert!(
        own.exists(),
        "clearing appLogoUrl deleted a file the gateway does not own"
    );
}

// go: internal/handlers/dashboard/logo_upload_test.go::TestUploadAfterClearRestoresTheLogo
#[tokio::test]
async fn upload_after_clear_restores_the_logo() {
    let (dir, _f, state) = setup();
    assert_eq!(
        upload(
            &state,
            "brand.svg",
            "<svg xmlns='http://www.w3.org/2000/svg'/>"
        )
        .await
        .0,
        200
    );
    put_settings(&state, r#"{"appLogoUrl":""}"#).await;
    assert_eq!(
        upload(
            &state,
            "brand.svg",
            "<svg xmlns='http://www.w3.org/2000/svg' width='9'/>"
        )
        .await
        .0,
        200
    );
    let stored = std::fs::read_to_string(uploads(dir.path(), "logo.svg")).unwrap();
    assert!(
        stored.contains("width='9'"),
        "the restored logo lacks the second upload's bytes"
    );
}

// go: internal/handlers/dashboard/logo_upload_test.go::TestSettingAnExternalLogoDoesNotRemoveTheFile
#[tokio::test]
async fn setting_an_external_logo_does_not_remove_the_file() {
    let (dir, _f, state) = setup();
    assert_eq!(
        upload(&state, "brand.png", &format!("{PNG}bytes")).await.0,
        200
    );
    assert_eq!(
        put_settings(
            &state,
            &json!({"appLogoUrl": "https://example.com/logo.png"}).to_string()
        )
        .await,
        200
    );
    assert!(
        uploads(dir.path(), "logo.png").exists(),
        "switching to an external URL deleted the uploaded file"
    );
}

// go: internal/handlers/dashboard/logo_upload_test.go::TestUploadLogoPreservesExistingAssetWhenSettingsSaveFails
#[tokio::test]
async fn upload_logo_preserves_existing_asset_when_settings_save_fails() {
    let (dir, _f, state) = setup();
    let initial = format!("{PNG}original-logo");
    assert_eq!(upload(&state, "initial.png", &initial).await.0, 200);

    // Force the settings write to fail on later uploads.
    state
        .db
        .with(|conn| {
            conn.execute_batch("DROP TABLE settings")
                .map_err(|e| busbar_core::Error::Db(e.to_string()))
        })
        .unwrap();

    let (svg, _) = upload(
        &state,
        "replacement.svg",
        "<svg xmlns='http://www.w3.org/2000/svg'/>",
    )
    .await;
    assert_eq!(svg, 500);
    let (png, _) = upload(
        &state,
        "replacement.png",
        &format!("{PNG}corrupted-partial"),
    )
    .await;
    assert_eq!(png, 500);
    let kept = std::fs::read(uploads(dir.path(), "logo.png"))
        .expect("existing logo.png was deleted on failed save");
    assert_eq!(
        String::from_utf8_lossy(&kept),
        initial,
        "existing logo.png was corrupted on failed save"
    );
}

// go: internal/handlers/dashboard/logo_upload_test.go::TestUploadLogoCapsOversizedMultipartStream
#[tokio::test]
async fn upload_logo_caps_oversized_multipart_stream() {
    let (_dir, _f, state) = setup();
    let prefix = format!(
        "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"huge.png\"\r\nContent-Type: image/png\r\n\r\n{PNG}"
    );
    let suffix = format!("\r\n--{BOUNDARY}--\r\n");
    let polled = Arc::new(AtomicUsize::new(0));
    let counter = polled.clone();
    let chunk = vec![b'A'; 64 * 1024];
    let mut chunks = vec![prefix.into_bytes()];
    chunks.extend(std::iter::repeat_n(chunk, (6 << 20) / (64 * 1024)));
    chunks.push(suffix.into_bytes());
    let stream = futures::stream::iter(chunks.into_iter().map(move |part| {
        counter.fetch_add(part.len(), Ordering::SeqCst);
        Ok::<_, std::io::Error>(bytes::Bytes::from(part))
    }));
    let request = Request::builder()
        .method("POST")
        .uri("/api/settings/logo")
        .header(
            "content-type",
            format!("multipart/form-data; boundary={BOUNDARY}"),
        )
        .body(Body::from_stream(stream))
        .unwrap();
    let (status, _, body) = send(&state, request).await;
    assert_eq!(status, 400, "{}", String::from_utf8_lossy(&body));
    assert!(
        polled.load(Ordering::SeqCst) <= 3 << 20,
        "read {} bytes from the stream, past the 3 MiB cap",
        polled.load(Ordering::SeqCst)
    );
}

// go: internal/handlers/dashboard/logo_upload_test.go::TestServeUploadSandboxesSVGResponse
#[tokio::test]
async fn serve_upload_sandboxes_svg_response() {
    let (_dir, _f, state) = setup();
    assert_eq!(
        upload(
            &state,
            "brand.svg",
            "<svg xmlns='http://www.w3.org/2000/svg'/>"
        )
        .await
        .0,
        200
    );
    let (status, headers, _) = get(&state, "/uploads/logo.svg").await;
    assert_eq!(status, 200);
    let csp = headers["content-security-policy"].to_str().unwrap();
    assert!(csp.contains("sandbox"), "{csp}");
}
