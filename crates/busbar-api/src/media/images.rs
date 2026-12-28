//! Image and video routes registered from `mod.rs`.

#[path = "images_codex.rs"]
mod images_codex;
#[cfg(test)]
#[path = "images_codex_test.rs"]
mod images_codex_test;
#[path = "images_edits.rs"]
mod images_edits;
#[path = "images_providers.rs"]
mod images_providers;
pub use images_providers::set_hf_router_base;
#[path = "grok_web.rs"]
pub(crate) mod grok_web;
#[path = "uc_web.rs"]
mod uc_web;
#[path = "uc_web_session.rs"]
pub(crate) mod uc_web_session;
#[cfg(test)]
#[path = "uc_web_test.rs"]
mod uc_web_test;
#[path = "uc_web_video.rs"]
mod uc_web_video;
#[path = "veo_video.rs"]
mod veo_video;
#[path = "veo_web.rs"]
pub(crate) mod veo_web;
#[path = "veo_web_test.rs"]
mod veo_web_test;
#[path = "video.rs"]
mod video;
#[path = "video_bridge.rs"]
mod video_bridge;
#[path = "video_bridge_queue.rs"]
mod video_bridge_queue;
#[path = "video_bridge_runtime.rs"]
mod video_bridge_runtime;
#[path = "vision_image_download.rs"]
pub(crate) mod vision_image_download;

use axum::{
    Router,
    body::{Body, to_bytes},
    extract::State,
    http::{Request, StatusCode},
    response::{IntoResponse, Response},
};

use crate::ApiState;

pub fn routes() -> Router<ApiState> {
    images_edits::routes()
        .merge(video::routes())
        .route("/images/generations", axum::routing::post(image_generation))
}

/// The dedicated image lane for `model`'s provider, when it has one (Go `forwardMediaRequest`
/// runs the same lanes for a single model and for each combo member).
pub(super) async fn lane_dispatch(
    state: &ApiState,
    memo: &busbar_db::repo::RequestMemo,
    model: &str,
    body: &[u8],
    headers: &axum::http::HeaderMap,
) -> Option<Response> {
    if let Some(response) = images_codex::maybe_generate(state, memo, model, body, headers).await {
        return Some(response);
    }
    images_providers::dispatch(state, memo, model, body, headers).await
}

/// The dedicated video lane for `model`'s provider, when it has one (see [`lane_dispatch`]).
pub(super) async fn video_lane_dispatch(
    state: &ApiState,
    memo: &busbar_db::repo::RequestMemo,
    model: &str,
    body: &[u8],
    headers: &axum::http::HeaderMap,
) -> Option<Response> {
    video::lane_dispatch(state, memo, model, body, headers).await
}

pub(super) use video::format_xai_video_payload;

async fn image_generation(State(state): State<ApiState>, request: Request<Body>) -> Response {
    let (mut parts, body) = request.into_parts();
    let key = parts
        .extensions
        .get::<busbar_auth::AuthenticatedApiKey>()
        .map(|key| key.0.clone());
    let state = state.scoped(key.as_ref());
    let content_type = parts
        .headers
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("application/json")
        .to_owned();
    let limit = if content_type
        .to_ascii_lowercase()
        .starts_with("multipart/form-data")
    {
        128 * 1024 * 1024
    } else {
        10 * 1024 * 1024
    };
    let body = match to_bytes(body, limit).await {
        Ok(body) => body,
        Err(_) => {
            return (StatusCode::PAYLOAD_TOO_LARGE, "media body too large").into_response();
        }
    };
    if let Err(response) = super::media_caps::measure(&body, &content_type) {
        return response;
    }
    let requested_model = serde_json::from_slice::<serde_json::Value>(&body)
        .ok()
        .and_then(|payload| {
            payload
                .get("model")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        });

    // One memo per request: the lane's resolution and the forwarder's connection reads share it.
    let memo = state.chat.request_memo();
    // Gate before the dedicated lanes, which resolve the model and generate without the forwarder.
    if let Some(model) = requested_model.as_deref()
        && let Some(response) =
            super::forward::model_access_denied(&state, &memo, key.as_ref(), "image", model)
    {
        return response;
    }
    if let Some(model) = requested_model.as_deref()
        && let Some(response) = lane_dispatch(&state, &memo, model, &body, &parts.headers).await
    {
        return response;
    }
    parts.extensions.insert(memo);
    let request = Request::from_parts(parts, Body::from(body));
    super::forward::forward_request(&state, request, "image", |_, config| {
        super::forward::media_forward_url(config, "/v1/images/generations")
    })
    .await
}

pub fn dashboard_routes() -> Router<ApiState> {
    Router::new()
}
