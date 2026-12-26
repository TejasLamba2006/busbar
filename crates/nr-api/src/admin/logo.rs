use crate::ApiState;
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Multipart, Path, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::json;

const MAX_LOGO_BYTES: usize = 2 << 20;
const EXTENSIONS: [(&str, &str); 5] = [
    ("png", "image/png"),
    ("svg", "image/svg+xml"),
    ("webp", "image/webp"),
    ("jpg", "image/jpeg"),
    ("jpeg", "image/jpeg"),
];

pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route("/api/settings/logo", post(upload))
        .route("/uploads/{name}", get(serve))
        .layer(DefaultBodyLimit::max(MAX_LOGO_BYTES + 256 * 1024))
}

fn error(status: StatusCode, message: impl Into<String>) -> Response {
    crate::media::error_json::json_error(status, message)
}

async fn upload(State(state): State<ApiState>, mut multipart: Multipart) -> Response {
    let mut file = None;
    loop {
        let field = match multipart.next_field().await {
            Ok(Some(field)) => field,
            Ok(None) => break,
            Err(_) => return error(StatusCode::BAD_REQUEST, "failed to parse multipart form"),
        };
        if field.name() != Some("file") {
            continue;
        }
        let filename = field.file_name().unwrap_or_default().to_owned();
        let bytes = match field.bytes().await {
            Ok(bytes) => bytes,
            Err(_) => return error(StatusCode::BAD_REQUEST, "failed to read logo file"),
        };
        if bytes.len() > MAX_LOGO_BYTES {
            return error(StatusCode::BAD_REQUEST, "logo must be 2 MB or smaller");
        }
        file = Some((filename, bytes));
        break;
    }
    let Some((filename, bytes)) = file else {
        return error(
            StatusCode::BAD_REQUEST,
            "missing 'file' field in multipart form",
        );
    };
    let Some((ext, media_type)) = filename
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .and_then(|ext| {
            EXTENSIONS
                .iter()
                .find(|(allowed, _)| *allowed == ext)
                .map(|(_, media_type)| (ext, *media_type))
        })
    else {
        return error(
            StatusCode::BAD_REQUEST,
            "logo must be a PNG, SVG, WebP or JPEG image",
        );
    };
    let dir = state.config.data_dir.join("uploads");
    if let Err(err) = tokio::fs::create_dir_all(&dir).await {
        return error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed to prepare the upload directory: {err}"),
        );
    }
    let temp = dir.join(format!(".logo-upload-{}", uuid::Uuid::new_v4()));
    if let Err(err) = tokio::fs::write(&temp, &bytes).await {
        return error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed to write the logo file: {err}"),
        );
    }
    let logo_url = format!("/uploads/logo.{ext}");
    let mut updates = serde_json::Map::new();
    updates.insert("appLogoUrl".into(), json!(logo_url));
    if let Err(err) = state.repo.update_settings_raw(&updates) {
        let _ = tokio::fs::remove_file(&temp).await;
        return error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed to save the logo setting: {err}"),
        );
    }
    if let Err(err) = tokio::fs::rename(&temp, dir.join(format!("logo.{ext}"))).await {
        let _ = tokio::fs::remove_file(&temp).await;
        return error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed to finalize the logo file: {err}"),
        );
    }
    for (old_ext, _) in EXTENSIONS {
        if old_ext != ext {
            let _ = tokio::fs::remove_file(dir.join(format!("logo.{old_ext}"))).await;
        }
    }
    (StatusCode::OK, Json(json!({"status":"ok", "appLogoUrl":logo_url, "mediaType":media_type, "bytes":bytes.len()}))).into_response()
}

/// The stored upload path a settings write is clearing, if it names a file this gateway wrote.
/// Read from the stored row, not the payload: the payload only carries the new value.
pub(super) fn cleared_by_update(
    state: &ApiState,
    updates: &serde_json::Map<String, serde_json::Value>,
) -> Option<String> {
    let value = updates.get("appLogoUrl")?;
    if value.as_str().is_some_and(|logo| !logo.trim().is_empty()) {
        return None;
    }
    let raw = state.repo.get_settings_raw().ok()?;
    let previous = raw.get("appLogoUrl")?.as_str()?;
    previous
        .starts_with("/uploads/")
        .then(|| previous.to_owned())
}

/// Deletes the stored logo for an uploaded path. The name is rebuilt from the extension so a
/// hand-edited value cannot address a file outside the uploads directory.
pub(super) async fn remove_uploaded(state: &ApiState, logo_url: &str) {
    let Some((_, ext)) = logo_url.rsplit_once('.') else {
        return;
    };
    let ext = ext.to_ascii_lowercase();
    if EXTENSIONS.iter().any(|(allowed, _)| *allowed == ext) {
        let _ = tokio::fs::remove_file(
            state
                .config
                .data_dir
                .join("uploads")
                .join(format!("logo.{ext}")),
        )
        .await;
    }
}

async fn serve(State(state): State<ApiState>, Path(name): Path<String>) -> Response {
    let Some((_, media_type)) = EXTENSIONS
        .iter()
        .find(|(ext, _)| name == format!("logo.{ext}"))
    else {
        return error(StatusCode::NOT_FOUND, "not found");
    };
    let bytes = match tokio::fs::read(state.config.data_dir.join("uploads").join(&name)).await {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return error(StatusCode::NOT_FOUND, "not found");
        }
        Err(_) => return error(StatusCode::INTERNAL_SERVER_ERROR, "failed to read logo"),
    };
    let mut response = bytes.into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static(media_type),
    );
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("public, max-age=0, must-revalidate"),
    );
    response.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        header::HeaderValue::from_static("nosniff"),
    );
    if *media_type == "image/svg+xml" {
        response.headers_mut().insert(
            header::CONTENT_SECURITY_POLICY,
            header::HeaderValue::from_static(
                "default-src 'none'; style-src 'unsafe-inline'; sandbox",
            ),
        );
    }
    response
}
