use crate::ApiState;
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;

pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route("/api/prompts", get(list).post(save))
        .route("/api/prompts/{slug}", get(versions))
        .route("/api/prompts/{slug}/rollback", post(rollback))
}
fn error(s: StatusCode, m: impl Into<String>) -> Response {
    crate::media::error_json::json_error(s, m)
}
async fn parse<T: for<'de> Deserialize<'de>>(body: Body) -> Result<T, Response> {
    let bytes = to_bytes(body, 1024 * 1024)
        .await
        .map_err(|_| error(StatusCode::BAD_REQUEST, "failed to read body"))?;
    serde_json::from_slice(&bytes).map_err(|_| error(StatusCode::BAD_REQUEST, "invalid JSON"))
}
async fn list(State(s): State<ApiState>) -> Response {
    match s.repo.list_prompt_templates() {
        Ok(v) => (StatusCode::OK, Json(v)).into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Input {
    slug: String,
    content: String,
    #[serde(default)]
    variables: Vec<String>,
    description: Option<String>,
}
async fn save(State(s): State<ApiState>, req: axum::extract::Request) -> Response {
    let v = match parse::<Input>(req.into_body()).await {
        Ok(v) => v,
        Err(e) => return e,
    };
    if v.slug.is_empty() {
        return error(StatusCode::BAD_REQUEST, "missing slug");
    }
    if !regex::Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._-]*$")
        .expect("static prompt slug")
        .is_match(&v.slug)
    {
        return error(
            StatusCode::BAD_REQUEST,
            "slug must match [A-Za-z0-9][A-Za-z0-9._-]* (it is addressed as template://<slug>)",
        );
    }
    if v.content.is_empty() {
        return error(StatusCode::BAD_REQUEST, "missing content");
    }
    match s
        .repo
        .save_prompt_template(&v.slug, &v.content, &v.variables, v.description.as_deref())
    {
        Ok(row) => (StatusCode::OK, Json(row)).into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}
async fn versions(State(s): State<ApiState>, Path(slug): Path<String>) -> Response {
    match s.repo.list_prompt_template_versions(&slug) {
        Ok(v) if v.is_empty() => error(StatusCode::NOT_FOUND, format!("Unknown template: {slug}")),
        Ok(v) => (StatusCode::OK, Json(v)).into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}
#[derive(Deserialize)]
struct Rollback {
    version: i64,
}
async fn rollback(
    State(s): State<ApiState>,
    Path(slug): Path<String>,
    req: axum::extract::Request,
) -> Response {
    let r = match parse::<Rollback>(req.into_body()).await {
        Ok(v) => v,
        Err(e) => return e,
    };
    if r.version <= 0 {
        return error(StatusCode::BAD_REQUEST, "missing version");
    }
    match s.repo.rollback_prompt_template(&slug, r.version) {
        Ok(v) => (StatusCode::OK, Json(v)).into_response(),
        Err(e) => error(StatusCode::NOT_FOUND, e.to_string()),
    }
}
