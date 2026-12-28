//! Image, speech, transcription, embeddings and video, each through its `/v1` handler.

use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex, PoisonError},
    time::{Duration, Instant},
};

use axum::{
    Router,
    body::{Body, Bytes, to_bytes},
    extract::{DefaultBodyLimit, FromRequest, Multipart, Path, Query, State},
    http::{HeaderMap, HeaderValue, Request, StatusCode, header},
    response::Response,
    routing::{MethodRouter, get, post},
};
use busbar_auth::client_routes::Principal;
use serde_json::Value;
use tower::ServiceExt;

use super::{MAX_BODY_BYTES, Params, admit_post, inner_request, models, outward, playground_key};
use crate::{
    ApiState,
    media::{ServedConnection, error_json::json_error},
};

const MAX_FILE_BYTES: usize = 20 * 1024 * 1024;
const MAX_FILES: usize = 10;
const MAX_JOB_ID_LEN: usize = 512;
const VIDEO_TOKEN_HEADER: &str = "x-playground-video-token";
const VIDEO_TOKEN_TTL: Duration = Duration::from_secs(24 * 60 * 60);
const MAX_VIDEO_TOKENS: usize = 1000;

#[derive(Clone, Copy)]
struct Op {
    kind: &'static str,
    path: &'static str,
}

pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route("/api/playground/image", run_op(Op { kind: "image", path: "/images/generations" }))
        .route("/api/playground/tts", run_op(Op { kind: "tts", path: "/audio/speech" }))
        .route("/api/playground/stt", run_op(Op { kind: "stt", path: "/audio/transcriptions" }))
        .route("/api/playground/embedding", run_op(Op { kind: "embedding", path: "/embeddings" }))
        .route("/api/playground/video", run_op(Op { kind: "video", path: "/videos/generations" }))
        .route("/api/playground/video/{job}", get(video_status))
}

fn run_op(op: Op) -> MethodRouter<ApiState> {
    post(
        move |State(state): State<ApiState>,
              principal: Principal,
              Query(params): Query<Params>,
              headers: HeaderMap,
              body: Bytes| async move {
            match run(op, state, principal, params, headers, body).await {
                Ok(response) | Err(response) => outward(response),
            }
        },
    )
}

/// The `model` of a transcription upload, after Busbar's file rules.
async fn upload_model(content_type: &str, body: Bytes) -> Result<String, Response> {
    let invalid = || json_error(StatusCode::BAD_REQUEST, "Invalid multipart form data");
    let mut request = Request::post("/")
        .header(header::CONTENT_TYPE, content_type)
        .body(Body::from(body))
        .map_err(|_| invalid())?;
    // axum's own 2 MB default would hide the 20 MB rule below.
    DefaultBodyLimit::max(MAX_BODY_BYTES).apply(&mut request);
    let mut form = Multipart::from_request(request, &()).await.map_err(|_| invalid())?;
    let (mut files, mut model) = (0, String::new());
    while let Some(mut field) = form.next_field().await.map_err(|_| invalid())? {
        if field.file_name().is_none() {
            if field.name() == Some("model") {
                model = field.text().await.map_err(|_| invalid())?;
            }
            continue;
        }
        files += 1;
        let mut size = 0;
        while let Some(chunk) = field.chunk().await.map_err(|_| invalid())? {
            size += chunk.len();
            if size > MAX_FILE_BYTES || files > MAX_FILES {
                return Err(json_error(StatusCode::PAYLOAD_TOO_LARGE, "Attachment limits exceeded"));
            }
        }
    }
    if files != 1 {
        return Err(json_error(StatusCode::BAD_REQUEST, "Transcription requires exactly one audio file"));
    }
    Ok(model)
}

async fn run(
    op: Op,
    state: ApiState,
    principal: Principal,
    params: Params,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, Response> {
    admit_post(&headers, &body)?;
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    let mut path = op.path.to_owned();
    let model = if op.kind == "stt" {
        if !content_type.to_ascii_lowercase().starts_with("multipart/form-data") {
            return Err(json_error(StatusCode::UNSUPPORTED_MEDIA_TYPE, "Multipart form data is required"));
        }
        upload_model(content_type, body.clone()).await?
    } else {
        if !content_type.starts_with("application/json") {
            return Err(json_error(StatusCode::UNSUPPORTED_MEDIA_TYPE, "JSON body is required"));
        }
        let payload: Value = serde_json::from_slice(&body)
            .map_err(|_| json_error(StatusCode::BAD_REQUEST, "Invalid JSON body"))?;
        if op.kind == "tts"
            && let Some(format) = payload.get("response_format").and_then(Value::as_str)
            && (1..=32).contains(&format.len())
            && format.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
        {
            path = format!("{path}?response_format={format}");
        }
        payload.get("model").and_then(Value::as_str).unwrap_or_default().to_owned()
    };
    let key = playground_key(&state, &principal, params.key_id.as_deref(), op.path).await?;
    let scoped = state.scoped(key.as_ref());
    models::check(&scoped, key.as_ref(), op.kind, &model)?;
    let key_id = key.as_ref().map(|key| key.id.clone());
    let inner = inner_request(&path, content_type, Body::from(body), key)?;
    let engine = crate::media::engine_routes()
        .route_layer(axum::middleware::from_fn_with_state(state.clone(), crate::media::meter::meter))
        .route_layer(axum::middleware::from_fn_with_state(
            state.chat.clone(),
            busbar_chat::lanes::guardrails::inbound_layer,
        ))
        .with_state(state);
    let Ok(mut response) = engine.oneshot(inner).await;
    let Some(ServedConnection(connection)) = response.extensions_mut().remove::<ServedConnection>() else {
        return Ok(response);
    };
    // The job id is in the answer; the poll token binds it to the account that took the job.
    let (mut parts, body) = response.into_parts();
    let body = to_bytes(body, MAX_BODY_BYTES)
        .await
        .map_err(|_| json_error(StatusCode::BAD_GATEWAY, "upstream response read failed"))?;
    let answer: Value = serde_json::from_slice(&body).unwrap_or_default();
    if let Some(job) = ["request_id", "id"].iter().find_map(|field| answer.get(field)?.as_str())
        && let Ok(token) = HeaderValue::from_str(&issue_token(connection, job.to_owned(), key_id, Instant::now()))
    {
        parts.headers.insert(VIDEO_TOKEN_HEADER, token);
    }
    Ok(Response::from_parts(parts, Body::from(body)))
}

struct VideoJob {
    connection: String,
    job: String,
    key_id: Option<String>,
    expires: Instant,
}

// shortcut: tokens live in this process (as in Busbar), so a restart ends every pending poll.
static VIDEO_TOKENS: LazyLock<Mutex<HashMap<String, VideoJob>>> = LazyLock::new(Mutex::default);

fn issue_token(connection: String, job: String, key_id: Option<String>, now: Instant) -> String {
    let token = hex::encode(rand::random::<[u8; 32]>());
    let mut tokens = VIDEO_TOKENS.lock().unwrap_or_else(PoisonError::into_inner);
    tokens.retain(|_, job| job.expires > now);
    if tokens.len() >= MAX_VIDEO_TOKENS
        && let Some(oldest) = tokens.iter().min_by_key(|(_, job)| job.expires).map(|(token, _)| token.clone())
    {
        tokens.remove(&oldest);
    }
    tokens.insert(token.clone(), VideoJob { connection, job, key_id, expires: now + VIDEO_TOKEN_TTL });
    token
}

/// The account and key behind `token`, if it was issued for exactly `job` and has not expired.
fn token_claims(token: &str, job: &str, now: Instant) -> Option<(String, Option<String>)> {
    let tokens = VIDEO_TOKENS.lock().unwrap_or_else(PoisonError::into_inner);
    tokens
        .get(token)
        .filter(|entry| entry.job == job && entry.expires > now)
        .map(|entry| (entry.connection.clone(), entry.key_id.clone()))
}

async fn video_status(
    State(state): State<ApiState>,
    principal: Principal,
    Path(job): Path<String>,
    headers: HeaderMap,
) -> Response {
    if job.len() > MAX_JOB_ID_LEN || job.contains(['/', '\\']) || job.contains("..") || job.chars().any(char::is_control) {
        return outward(json_error(StatusCode::BAD_REQUEST, "Invalid video job id"));
    }
    let token = headers.get(VIDEO_TOKEN_HEADER).and_then(|value| value.to_str().ok());
    let claims = token.and_then(|token| token_claims(token, &job, Instant::now()));
    // A client's token is one issued to its own key.
    let claims = claims.filter(|(_, key_id)| match &principal {
        Principal::Client(session) => key_id.as_deref() == Some(session.key_id.as_str()),
        _ => true,
    });
    let Some((connection, key_id)) = claims else {
        return outward(json_error(StatusCode::UNAUTHORIZED, "Invalid video poll token"));
    };
    let key = match playground_key(&state, &principal, key_id.as_deref(), &format!("/videos/{job}")).await {
        Ok(key) => key,
        Err(response) => return outward(response),
    };
    outward(crate::media::video_poll(&state.scoped(key.as_ref()), &connection, &job).await)
}

#[cfg(test)]
mod tests {
    use super::{VIDEO_TOKEN_TTL, issue_token, token_claims};
    use std::time::{Duration, Instant};

    #[test]
    fn a_video_token_serves_its_own_job_for_a_day() {
        let now = Instant::now();
        let token = issue_token("conn".into(), "job-1".into(), Some("key".into()), now);
        assert_eq!(token_claims(&token, "job-1", now), Some(("conn".into(), Some("key".into()))));
        assert_eq!(token_claims(&token, "job-2", now), None);
        assert_eq!(token_claims("nope", "job-1", now), None);
        assert_eq!(token_claims(&token, "job-1", now + VIDEO_TOKEN_TTL + Duration::from_secs(1)), None);
    }
}
