use axum::{
    Json, Router,
    extract::{Multipart, Path, Query, State},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{any, get, post},
};
use busbar_db::repo::File;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::ApiState;

static FILE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route("/v1/files", post(create_file).get(list_files))
        .route("/files", post(create_file).get(list_files))
        .route("/v1/files/{file_id}", get(get_file).delete(delete_file))
        .route("/files/{file_id}", get(get_file).delete(delete_file))
        .route("/v1/files/{file_id}/content", get(get_file_content))
        .route("/files/{file_id}/content", get(get_file_content))
        .route("/v1/batches", any(batches_not_supported))
        .route("/v1/batches/{*rest}", any(batches_not_supported))
        .route("/batches", any(batches_not_supported))
        .route("/batches/{*rest}", any(batches_not_supported))
        .layer(axum::extract::DefaultBodyLimit::disable())
}

#[derive(Deserialize)]
struct FileFilter {
    purpose: Option<String>,
}

async fn create_file(State(state): State<ApiState>, mut form: Multipart) -> Response {
    let mut filename = None;
    let mut purpose = String::new();
    let mut content = None;
    loop {
        let field = match form.next_field().await {
            Ok(Some(field)) => field,
            Ok(None) => break,
            Err(error) => {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    format!("Failed to parse multipart form: {error}"),
                );
            }
        };
        match field.name().unwrap_or_default() {
            "purpose" => match field.text().await {
                Ok(value) => purpose = value,
                Err(error) => {
                    return error_response(
                        StatusCode::BAD_REQUEST,
                        format!("Failed to parse multipart form: {error}"),
                    );
                }
            },
            "file" => {
                filename = Some(field.file_name().unwrap_or_default().to_owned());
                content = match field.bytes().await {
                    Ok(value) => Some(value),
                    Err(error) => {
                        return error_response(
                            StatusCode::BAD_REQUEST,
                            format!("Failed to parse multipart form: {error}"),
                        );
                    }
                };
            }
            _ => {}
        }
    }
    let (Some(filename), Some(content)) = (filename, content) else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "Missing 'file' field in multipart form",
        );
    };
    if purpose.is_empty() {
        purpose = "batch".into();
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let id = format!(
        "file_{nanos}_{}",
        FILE_SEQUENCE.fetch_add(1, Ordering::Relaxed) + 1
    );
    let file = File {
        id: id.clone(),
        filename: filename.clone(),
        bytes: content.len() as i64,
        purpose: purpose.clone(),
        created_at: now,
        content: content.to_vec(),
        extra: Default::default(),
    };
    if let Err(error) = state.repo.save_file(&file) {
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Failed to save file: {error}"),
        );
    }
    (StatusCode::CREATED, Json(file_json(&file))).into_response()
}

async fn list_files(State(state): State<ApiState>, Query(query): Query<FileFilter>) -> Response {
    match state
        .repo
        .list_files(query.purpose.as_deref().unwrap_or_default())
    {
        Ok(files) => {
            Json(json!({"object":"list","data":files.iter().map(file_json).collect::<Vec<_>>()}))
                .into_response()
        }
        Err(error) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Failed to list files: {error}"),
        ),
    }
}

async fn get_file(State(state): State<ApiState>, Path(file_id): Path<String>) -> Response {
    match state.repo.get_file(&file_id) {
        Ok(file) => Json(file_json(&file)).into_response(),
        Err(busbar_db::Error::NotFound(_)) => error_response(StatusCode::NOT_FOUND, "File not found"),
        Err(error) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Failed to get file: {error}"),
        ),
    }
}

async fn get_file_content(State(state): State<ApiState>, Path(file_id): Path<String>) -> Response {
    match state.repo.get_file_content(&file_id) {
        Ok(content) => {
            let mut response = Response::new(axum::body::Body::from(content));
            response.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/binary"),
            );
            response
        }
        Err(busbar_db::Error::NotFound(_)) => error_response(StatusCode::NOT_FOUND, "File not found"),
        Err(error) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Failed to get file content: {error}"),
        ),
    }
}

async fn delete_file(State(state): State<ApiState>, Path(file_id): Path<String>) -> Response {
    match state.repo.delete_file(&file_id) {
        Ok(()) => Json(json!({"id":file_id,"object":"file","deleted":true})).into_response(),
        Err(busbar_db::Error::NotFound(_)) => error_response(StatusCode::NOT_FOUND, "File not found"),
        Err(error) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Failed to delete file: {error}"),
        ),
    }
}

/// Every batch route. Nothing here runs a batch, so accepting one would leave the caller waiting
/// for a result that never comes. `x-should-retry` stops the OpenAI SDKs from asking again.
async fn batches_not_supported() -> Response {
    (
        StatusCode::NOT_IMPLEMENTED,
        [("x-should-retry", "false")],
        Json(json!({"error": {
            "message": "This server does not run batches. Send the requests one by one to /v1/chat/completions.",
            "type": "invalid_request_error",
            "param": null,
            "code": "batches_not_supported",
        }})),
    )
        .into_response()
}

fn file_json(file: &File) -> Value {
    json!({"id":file.id,"object":"file","bytes":file.bytes,"created_at":file.created_at,"filename":file.filename,"purpose":file.purpose})
}

fn error_response(status: StatusCode, message: impl Into<String>) -> Response {
    let (kind, code) = match status {
        StatusCode::BAD_REQUEST => ("invalid_request_error", "bad_request".to_owned()),
        StatusCode::NOT_FOUND => ("invalid_request_error", "model_not_found".to_owned()),
        StatusCode::INTERNAL_SERVER_ERROR => ("server_error", "internal_server_error".to_owned()),
        _ => ("invalid_request_error", status.as_u16().to_string()),
    };
    (
        status,
        Json(json!({"error":{"message":message.into(),"type":kind,"code":code}})),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::{Body, to_bytes},
        http::Request,
    };
    use busbar_db::{Db, repo::Repo, schema::ensure_core_schema};
    use tower::ServiceExt;

    fn state() -> (tempfile::TempDir, ApiState) {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(dir.path().join("media.sqlite")).unwrap();
        ensure_core_schema(&db).unwrap();
        let repo = std::sync::Arc::new(Repo::new(db.clone()));
        let state = ApiState::from(crate::ApiParts {
            config: std::sync::Arc::new(busbar_core::config::Config::isolated()),
            db: db.clone(),
            repo: repo.clone(),
            auth: busbar_auth::AuthState {
                repo: repo.clone(),
                jwt_secret: std::sync::Arc::from("test"),
                cli_token: std::sync::Arc::from("test"),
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
        (dir, state)
    }

    #[tokio::test]
    async fn uploaded_file_metadata_and_content_round_trip() {
        let (_dir, state) = state();
        let boundary = "boundary-busbar";
        let body = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"purpose\"\r\n\r\nbatch\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"requests.jsonl\"\r\nContent-Type: application/jsonl\r\n\r\n{{}}\r\n--{boundary}--\r\n"
        );
        let response = routes()
            .with_state(state.clone())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/files")
                    .header(
                        "content-type",
                        format!("multipart/form-data; boundary={boundary}"),
                    )
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        let payload: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        assert_eq!(payload["filename"], "requests.jsonl");
        assert_eq!(payload["purpose"], "batch");
        let id = payload["id"].as_str().unwrap();
        let response = routes()
            .with_state(state.clone())
            .oneshot(
                Request::builder()
                    .uri(format!("/v1/files/{id}/content"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap()
                .as_ref(),
            b"{}"
        );
        let response = routes()
            .with_state(state.clone())
            .oneshot(
                Request::builder()
                    .uri("/v1/files?purpose=batch")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let payload: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        assert_eq!(payload["object"], "list");
        assert_eq!(payload["data"].as_array().unwrap().len(), 1);
        let response = routes()
            .with_state(state)
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri(format!("/v1/files/{id}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let payload: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        assert_eq!(payload["deleted"], true);
    }

    async fn api2_upload_file(state: &ApiState, name: &str, content: &[u8]) -> Value {
        let (content_type, body) = crate::media::test_support::multipart(&[
            ("purpose", None, b"batch"),
            ("file", Some(name), content),
        ]);
        let (status, _, body) = crate::media::test_support::post(
            routes(),
            state,
            "/v1/files",
            &content_type,
            body,
            &[],
        )
        .await;
        assert_eq!(
            status,
            StatusCode::CREATED,
            "{}",
            String::from_utf8_lossy(&body)
        );
        serde_json::from_slice(&body).unwrap()
    }

    // go: internal/handlers/batches/batches_test.go::TestHandleCreateFile
    #[tokio::test]
    async fn api2_test_handle_create_file() {
        let (_dir, state) = state();
        let created = api2_upload_file(&state, "test.txt", b"hello world").await;
        assert_eq!(created["object"], "file");
        assert_eq!(created["filename"], "test.txt");
        assert_eq!(created["purpose"], "batch");
        assert_eq!(created["bytes"], 11);
        let id = created["id"].as_str().unwrap();
        let (status, _, body) = crate::media::test_support::call(
            routes(),
            &state,
            Request::builder()
                .uri(format!("/v1/files/{id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(serde_json::from_slice::<Value>(&body).unwrap()["id"], id);
        let (status, _, body) = crate::media::test_support::call(
            routes(),
            &state,
            Request::builder()
                .uri(format!("/v1/files/{id}/content"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, b"hello world");
    }

    // go: internal/handlers/batches/batches_test.go::TestHandleListFiles
    #[tokio::test]
    async fn api2_test_handle_list_files() {
        let (_dir, state) = state();
        api2_upload_file(&state, "test0.txt", b"content0").await;
        api2_upload_file(&state, "test1.txt", b"content1").await;
        let (status, _, body) = crate::media::test_support::call(
            routes(),
            &state,
            Request::builder()
                .uri("/v1/files")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap()["data"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
    }

    // go: internal/handlers/batches/batches_test.go::TestHandleDeleteFile
    #[tokio::test]
    async fn api2_test_handle_delete_file() {
        let (_dir, state) = state();
        let id = api2_upload_file(&state, "test.txt", b"hello world").await["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let (status, _, body) = crate::media::test_support::call(
            routes(),
            &state,
            Request::builder()
                .method("DELETE")
                .uri(format!("/v1/files/{id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap()["deleted"],
            true
        );
        let (status, _, _) = crate::media::test_support::call(
            routes(),
            &state,
            Request::builder()
                .uri(format!("/v1/files/{id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn every_batch_route_says_that_batches_do_not_run() {
        let (_dir, state) = state();
        let input_id = api2_upload_file(&state, "input.jsonl", b"{}").await["id"].clone();
        let create = json!({"input_file_id": input_id, "endpoint": "/v1/chat/completions", "completion_window": "24h"});
        for (method, path) in [
            ("POST", "/v1/batches"),
            ("POST", "/batches"),
            ("GET", "/v1/batches"),
            ("GET", "/v1/batches/batch_1"),
            ("POST", "/v1/batches/batch_1/cancel"),
        ] {
            let request = Request::builder()
                .method(method)
                .uri(path)
                .header("content-type", "application/json")
                .body(Body::from(create.to_string()))
                .unwrap();
            let (status, headers, body) = crate::media::test_support::call(routes(), &state, request).await;
            assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{method} {path}");
            assert_eq!(headers["x-should-retry"], "false");
            let body: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(body["error"]["code"], "batches_not_supported");
            assert!(body["error"]["message"].as_str().unwrap().contains("does not run batches"));
        }
    }
}
