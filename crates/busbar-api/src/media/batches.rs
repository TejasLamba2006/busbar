use axum::{
    Json, Router,
    body::Bytes,
    extract::{Multipart, Path, Query, State},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use busbar_db::repo::{Batch, BatchFilter, File};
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
        .route("/v1/batches", post(create_batch).get(list_batches))
        .route("/batches", post(create_batch).get(list_batches))
        .route("/v1/batches/{batch_id}", get(get_batch))
        .route("/batches/{batch_id}", get(get_batch))
        .route("/v1/batches/{batch_id}/cancel", post(cancel_batch))
        .route("/batches/{batch_id}/cancel", post(cancel_batch))
        .layer(axum::extract::DefaultBodyLimit::disable())
}

#[derive(Deserialize)]
struct FileFilter {
    purpose: Option<String>,
}

#[derive(Deserialize)]
struct BatchQuery {
    limit: Option<String>,
    after: Option<String>,
    status: Option<String>,
}

#[derive(Deserialize)]
struct CreateBatch {
    #[serde(default)]
    input_file_id: String,
    #[serde(default)]
    endpoint: String,
    #[serde(default)]
    completion_window: String,
    metadata: Option<Value>,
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

async fn create_batch(State(state): State<ApiState>, body: Bytes) -> Response {
    let request: CreateBatch = match serde_json::from_slice(&body) {
        Ok(request) => request,
        Err(error) => {
            return error_response(StatusCode::BAD_REQUEST, format!("Invalid JSON: {error}"));
        }
    };
    for (value, name) in [
        (request.input_file_id.as_str(), "input_file_id"),
        (request.endpoint.as_str(), "endpoint"),
        (request.completion_window.as_str(), "completion_window"),
    ] {
        if value.is_empty() {
            return error_response(
                StatusCode::BAD_REQUEST,
                format!("Missing required field: {name}"),
            );
        }
    }
    if let Err(error) = state.repo.get_file(&request.input_file_id) {
        return match error {
            busbar_db::Error::NotFound(_) => {
                error_response(StatusCode::BAD_REQUEST, "Invalid file_id: file not found")
            }
            error => error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Failed to validate input file: {error}"),
            ),
        };
    }
    match state.repo.create_batch(
        &request.input_file_id,
        &request.endpoint,
        &request.completion_window,
        request.metadata.as_ref(),
    ) {
        Ok(batch) => (StatusCode::CREATED, Json(batch_json(&batch))).into_response(),
        Err(error) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Failed to create batch: {error}"),
        ),
    }
}

async fn list_batches(State(state): State<ApiState>, Query(query): Query<BatchQuery>) -> Response {
    let limit = query
        .limit
        .as_deref()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|limit| *limit > 0)
        .unwrap_or(20);
    let filter = BatchFilter {
        limit,
        after: query.after.unwrap_or_default(),
        status: query.status.unwrap_or_default(),
    };
    match state.repo.list_batches(&filter) {
        Ok(batches) => {
            Json(json!({"object":"list","data":batches.iter().map(batch_json).collect::<Vec<_>>()}))
                .into_response()
        }
        Err(error) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Failed to list batches: {error}"),
        ),
    }
}

async fn get_batch(State(state): State<ApiState>, Path(batch_id): Path<String>) -> Response {
    match state.repo.get_batch(&batch_id) {
        Ok(Some(batch)) => Json(batch_json(&batch)).into_response(),
        Ok(None) => error_response(StatusCode::NOT_FOUND, "Batch not found"),
        Err(error) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Failed to get batch: {error}"),
        ),
    }
}

async fn cancel_batch(State(state): State<ApiState>, Path(batch_id): Path<String>) -> Response {
    if let Err(error) = state.repo.cancel_batch(&batch_id) {
        return match error {
            busbar_db::Error::NotFound(_) => {
                error_response(StatusCode::NOT_FOUND, "Batch not found or not cancellable")
            }
            error => error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Failed to cancel batch: {error}"),
            ),
        };
    }
    match state.repo.get_batch(&batch_id) {
        Ok(Some(batch)) => Json(batch_json(&batch)).into_response(),
        _ => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to get batch after cancellation",
        ),
    }
}

fn file_json(file: &File) -> Value {
    json!({"id":file.id,"object":"file","bytes":file.bytes,"created_at":file.created_at,"filename":file.filename,"purpose":file.purpose})
}

fn batch_json(batch: &Batch) -> Value {
    let mut value = json!({"id":batch.id,"object":"batch","input_file_id":batch.input_file_id,"endpoint":batch.endpoint,"completion_window":batch.completion_window,"status":batch.status,"created_at":batch.created_at});
    let object = value
        .as_object_mut()
        .expect("JSON object constructed above");
    if let Some(id) = &batch.output_file_id {
        object.insert("output_file_id".into(), json!(id));
    }
    if let Some(id) = &batch.error_file_id {
        object.insert("error_file_id".into(), json!(id));
    }
    if let Some(time) = batch.completed_at {
        object.insert("completed_at".into(), json!(time));
    }
    if let Some(time) = batch.cancelled_at {
        object.insert("cancelled_at".into(), json!(time));
    }
    if let Some(metadata) = batch
        .metadata
        .as_deref()
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
    {
        object.insert("metadata".into(), metadata);
    }
    value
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

    #[tokio::test]
    async fn batch_routes_preserve_required_file_and_metadata_contract() {
        let (_dir, state) = state();
        let app = routes().with_state(state.clone());
        let response = app.clone().oneshot(Request::builder().method("POST").uri("/v1/batches").header("content-type", "application/json").body(Body::from(r#"{"input_file_id":"missing","endpoint":"/v1/chat/completions","completion_window":"24h"}"#)).unwrap()).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap()["error"]["message"],
            "Invalid file_id: file not found"
        );

        let file = File {
            id: "file_test".into(),
            filename: "in.jsonl".into(),
            bytes: 0,
            purpose: "batch".into(),
            created_at: 1,
            content: Vec::new(),
            extra: Default::default(),
        };
        state.repo.save_file(&file).unwrap();
        let response = app.oneshot(Request::builder().method("POST").uri("/batches").header("content-type", "application/json").body(Body::from(r#"{"input_file_id":"file_test","endpoint":"/v1/chat/completions","completion_window":"24h","metadata":{"key":"value"}}"#)).unwrap()).await.unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let value = serde_json::from_slice::<Value>(&body).unwrap();
        assert_eq!(value["object"], "batch");
        assert_eq!(value["metadata"]["key"], "value");
        let response = routes()
            .with_state(state)
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/batches/batch_missing/cancel")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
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

    async fn api2_create_batch(state: &ApiState, input_file_id: &str) -> Value {
        let body = json!({
            "input_file_id": input_file_id,
            "endpoint": "/v1/chat/completions",
            "completion_window": "24h"
        });
        let (status, _, response) = crate::media::test_support::post(
            routes(),
            state,
            "/v1/batches",
            "application/json",
            body.to_string().into_bytes(),
            &[],
        )
        .await;
        assert_eq!(
            status,
            StatusCode::CREATED,
            "{}",
            String::from_utf8_lossy(&response)
        );
        serde_json::from_slice(&response).unwrap()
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

    // go: internal/handlers/batches/batches_test.go::TestHandleCreateBatch
    #[tokio::test]
    async fn api2_test_handle_create_batch() {
        let (_dir, state) = state();
        let input_id = api2_upload_file(&state, "input.jsonl", br#"{"model":"gpt-4"}"#).await["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let body = json!({"input_file_id":input_id,"endpoint":"/v1/chat/completions","completion_window":"24h","metadata":{"custom":"value"}});
        let (status, _, response) = crate::media::test_support::post(
            routes(),
            &state,
            "/v1/batches",
            "application/json",
            body.to_string().into_bytes(),
            &[],
        )
        .await;
        assert_eq!(
            status,
            StatusCode::CREATED,
            "{}",
            String::from_utf8_lossy(&response)
        );
        let batch: Value = serde_json::from_slice(&response).unwrap();
        assert_eq!(batch["object"], "batch");
        assert_eq!(batch["input_file_id"], input_id);
        assert_eq!(batch["endpoint"], "/v1/chat/completions");
        assert_eq!(batch["completion_window"], "24h");
        assert_eq!(batch["status"], "validating");
        let id = batch["id"].as_str().unwrap();
        let (status, _, response) = crate::media::test_support::call(
            routes(),
            &state,
            Request::builder()
                .uri(format!("/v1/batches/{id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            serde_json::from_slice::<Value>(&response).unwrap()["id"],
            id
        );
    }

    // go: internal/handlers/batches/batches_test.go::TestHandleListBatches
    #[tokio::test]
    async fn api2_test_handle_list_batches() {
        let (_dir, state) = state();
        let input_id = api2_upload_file(&state, "input.jsonl", b"{}").await["id"]
            .as_str()
            .unwrap()
            .to_owned();
        api2_create_batch(&state, &input_id).await;
        api2_create_batch(&state, &input_id).await;
        let (status, _, body) = crate::media::test_support::call(
            routes(),
            &state,
            Request::builder()
                .uri("/v1/batches")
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

    // go: internal/handlers/batches/batches_test.go::TestHandleCancelBatch
    #[tokio::test]
    async fn api2_test_handle_cancel_batch() {
        let (_dir, state) = state();
        let input_id = api2_upload_file(&state, "input.jsonl", b"{}").await["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let id = api2_create_batch(&state, &input_id).await["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let (status, _, body) = crate::media::test_support::call(
            routes(),
            &state,
            Request::builder()
                .method("POST")
                .uri(format!("/v1/batches/{id}/cancel"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let batch: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(batch["status"], "cancelling");
        assert!(!batch["cancelled_at"].is_null());
    }

    // go: internal/handlers/batches/batches_test.go::TestHandleCreateBatch_MissingFields
    #[tokio::test]
    async fn api2_test_handle_create_batch_missing_fields() {
        let (_dir, state) = state();
        for (body, message) in [
            (
                json!({"endpoint":"/v1/chat/completions","completion_window":"24h"}),
                "Missing required field: input_file_id",
            ),
            (
                json!({"input_file_id":"file_123","completion_window":"24h"}),
                "Missing required field: endpoint",
            ),
            (
                json!({"input_file_id":"file_123","endpoint":"/v1/chat/completions"}),
                "Missing required field: completion_window",
            ),
        ] {
            let (status, _, response) = crate::media::test_support::post(
                routes(),
                &state,
                "/v1/batches",
                "application/json",
                body.to_string().into_bytes(),
                &[],
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert_eq!(
                serde_json::from_slice::<Value>(&response).unwrap()["error"]["message"],
                message
            );
        }
    }

    // go: internal/handlers/batches/batches_test.go::TestHandleGetBatch_NotFound
    #[tokio::test]
    async fn api2_test_handle_get_batch_not_found() {
        let (_dir, state) = state();
        let (status, _, _) = crate::media::test_support::call(
            routes(),
            &state,
            Request::builder()
                .uri("/v1/batches/batch_nonexistent")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    // go: internal/handlers/batches/batches_test.go::TestHandleCancelBatch_NotCancellable
    #[tokio::test]
    async fn api2_test_handle_cancel_batch_not_cancellable() {
        let (_dir, state) = state();
        let input_id = api2_upload_file(&state, "input.jsonl", b"{}").await["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let id = api2_create_batch(&state, &input_id).await["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let cancel = || {
            Request::builder()
                .method("POST")
                .uri(format!("/v1/batches/{id}/cancel"))
                .body(Body::empty())
                .unwrap()
        };
        let (status, _, _) = crate::media::test_support::call(routes(), &state, cancel()).await;
        assert_eq!(status, StatusCode::OK);
        let (status, _, _) = crate::media::test_support::call(routes(), &state, cancel()).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    // go: internal/handlers/batches/batches_validation_test.go::TestHandleCreateBatch_UnknownInputFile
    #[tokio::test]
    async fn api2_test_handle_create_batch_unknown_input_file() {
        let (_dir, state) = state();
        let body = json!({"input_file_id":"file_missing","endpoint":"/v1/chat/completions","completion_window":"24h"});
        let (status, _, response) = crate::media::test_support::post(
            routes(),
            &state,
            "/v1/batches",
            "application/json",
            body.to_string().into_bytes(),
            &[],
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(String::from_utf8_lossy(&response).contains("Invalid file_id"));
    }

    // go: internal/handlers/batches/batches_validation_test.go::TestHandleCancelBatch_MissingBatchUsesSentinel
    #[tokio::test]
    async fn api2_test_handle_cancel_batch_missing_batch_uses_sentinel() {
        let (_dir, state) = state();
        let (status, _, _) = crate::media::test_support::call(
            routes(),
            &state,
            Request::builder()
                .method("POST")
                .uri("/v1/batches/batch_missing/cancel")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    // go: internal/handlers/batches/batches_validation_test.go::TestCancelBatchWrapsSentinel
    #[tokio::test]
    async fn api2_test_cancel_batch_wraps_sentinel() {
        let (_dir, state) = state();
        let error = state.repo.cancel_batch("batch_missing").unwrap_err();
        assert!(matches!(error, busbar_db::Error::NotFound(_)));
    }
}
