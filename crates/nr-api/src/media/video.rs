use axum::{
    Router,
    body::{Body, to_bytes},
    extract::{Path, State},
    http::{Request, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::{Value, json};

use crate::ApiState;

pub(super) fn routes() -> Router<ApiState> {
    super::video_bridge::routes().merge(
        Router::new()
            .route("/videos/generations", post(video_generation))
            .route("/videos/edits", post(video_edits))
            .route("/videos/extensions", post(video_extensions))
            .route("/videos/{id}", get(video_get)),
    )
}

async fn video_generation(State(state): State<ApiState>, request: Request<Body>) -> Response {
    create(state, request, "/v1/videos/generations").await
}

async fn video_edits(State(state): State<ApiState>, request: Request<Body>) -> Response {
    create(state, request, "/v1/videos/edits").await
}

async fn video_extensions(State(state): State<ApiState>, request: Request<Body>) -> Response {
    create(state, request, "/v1/videos/extensions").await
}

/// The dedicated video lane for `model`'s provider, when it has one (Go `forwardMediaRequest`
/// runs the same lanes for a single model and for each combo member).
pub(super) async fn lane_dispatch(
    state: &ApiState,
    memo: &nr_db::repo::RequestMemo,
    model: &str,
    body: &[u8],
    headers: &axum::http::HeaderMap,
) -> Option<Response> {
    let target = nr_chat::resolution::resolve_model_for_request(&state.chat, model, memo).ok()?;
    match nr_providers::models::resolve_provider_alias(&target.provider) {
        "veoaifree-web" => Some(
            super::veo_video::video_lane(&super::veo_web::VeoEndpoints::production(), body).await,
        ),
        "grok-web" => Some(super::grok_web::video(state, body, headers).await),
        "uc-web" => Some(
            super::uc_web_video::video_lane(
                state,
                &super::uc_web_session::UcEndpoints::production(),
                &target.model,
                body,
            )
            .await,
        ),
        _ => None,
    }
}

/// Creates a video job. Only `/videos/generations` has dedicated provider lanes in Go; edits and
/// extensions go to the provider's own `/videos/edits` / `/videos/extensions` upstream endpoint.
async fn create(state: ApiState, request: Request<Body>, endpoint: &'static str) -> Response {
    let (mut parts, body) = request.into_parts();
    let key = parts
        .extensions
        .get::<nr_auth::AuthenticatedApiKey>()
        .map(|key| key.0.clone());
    let state = state.scoped(key.as_ref());
    let memo = state.chat.request_memo();
    // The server's path-aware body limit middleware already bounded this body.
    let body = match to_bytes(body, usize::MAX).await {
        Ok(body) => body,
        Err(_) => {
            return crate::media::forward::error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "media body too large",
            );
        }
    };
    let model = serde_json::from_slice::<Value>(&body)
        .ok()
        .and_then(|payload| payload.get("model").and_then(Value::as_str).map(str::to_owned))
        .filter(|model| !model.is_empty());
    // Gate before the dedicated lanes, which resolve the model and generate without the forwarder.
    if let Some(model) = &model
        && let Some(response) = crate::media::forward::model_access_denied(
            &state,
            &memo,
            key.as_ref(),
            "video",
            model,
        )
    {
        return response;
    }
    if endpoint == "/v1/videos/generations"
        && let Some(model) = &model
        && let Some(response) = lane_dispatch(&state, &memo, model, &body, &parts.headers).await
    {
        return response;
    }
    parts.extensions.insert(memo);
    crate::media::forward::video_request(&state, Request::from_parts(parts, Body::from(body)), endpoint).await
}

pub(in crate::media) fn format_xai_video_payload(body: &[u8]) -> Vec<u8> {
    let Ok(mut payload) = serde_json::from_slice::<Value>(body) else {
        return body.to_vec();
    };
    let Some(object) = payload.as_object_mut() else {
        return body.to_vec();
    };
    if let Some(image) = object.get("image").cloned() {
        match image {
            Value::String(url) => {
                object.insert("image".into(), json!({"url":url}));
            }
            Value::Object(_) => {}
            _ => {
                object.remove("image");
            }
        }
    }
    if object
        .get("reference_images")
        .is_some_and(|images| !images.is_array())
    {
        object.remove("reference_images");
    }
    serde_json::to_vec(&payload).unwrap_or_else(|_| body.to_vec())
}

async fn video_get(Path(id): Path<String>) -> Response {
    if id.contains("..") || id.contains('/') || id.contains('\\') {
        return crate::media::forward::error(StatusCode::BAD_REQUEST, "invalid video job id");
    }
    (
        StatusCode::OK,
        axum::Json(json!({"id": id, "status": "completed"})),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::format_xai_video_payload;
    use serde_json::{Value, json};

    #[test]
    fn formats_xai_video_start_image_and_drops_invalid_references() {
        let body = br#"{"model":"xai/grok-video","image":"https://example.test/frame.png","reference_images":"invalid"}"#;
        let value: Value = serde_json::from_slice(&format_xai_video_payload(body)).unwrap();
        assert_eq!(value["image"]["url"], "https://example.test/frame.png");
        assert!(value.get("reference_images").is_none());
    }

    // go: internal/handlers/media/media_test.go::TestFormatXAIVideoPayload
    #[test]
    fn formats_all_xai_video_payload_cases() {
        for (input, expected) in [
            (r#"{"model":"xai/grok-imagine-video","prompt":"animate it","image":"https://example.com/frame.jpg"}"#, r#"{"image":{"url":"https://example.com/frame.jpg"},"model":"xai/grok-imagine-video","prompt":"animate it"}"#),
            (r#"{"model":"xai/grok-imagine-video","prompt":"animate it","image":{"url":"data:image/jpeg;base64,AAAA"}}"#, r#"{"model":"xai/grok-imagine-video","prompt":"animate it","image":{"url":"data:image/jpeg;base64,AAAA"}}"#),
            (r#"{"model":"xai/grok-imagine-video","prompt":"animate it","image":{"file_id":"file-123"}}"#, r#"{"image":{"file_id":"file-123"},"model":"xai/grok-imagine-video","prompt":"animate it"}"#),
            (r#"{"model":"xai/grok-imagine-video","prompt":"animate it","image":"https://example.com/frame.jpg","reference_images":[{"url":"https://example.com/style.jpg"}]}"#, r#"{"image":{"url":"https://example.com/frame.jpg"},"model":"xai/grok-imagine-video","prompt":"animate it","reference_images":[{"url":"https://example.com/style.jpg"}]}"#),
            (r#"{"model":"xai/grok-imagine-video","prompt":"animate it","image":42}"#, r#"{"model":"xai/grok-imagine-video","prompt":"animate it"}"#),
            (r#"{"model":"xai/grok-imagine-video","prompt":"animate it","reference_images":"not-an-array"}"#, r#"{"model":"xai/grok-imagine-video","prompt":"animate it"}"#),
            (r#"{"model":"xai/grok-imagine-video","prompt":"a cat running"}"#, r#"{"model":"xai/grok-imagine-video","prompt":"a cat running"}"#),
        ] {
            let got: Value = serde_json::from_slice(&format_xai_video_payload(input.as_bytes())).unwrap();
            let expected: Value = serde_json::from_str(expected).unwrap();
            assert_eq!(got, expected, "{input}");
        }
    }

    // Go `mediaForwardURL`: generations, edits and extensions each reach their own upstream path.
    #[tokio::test]
    async fn create_routes_post_to_their_own_upstream_endpoint() {
        use crate::media::test_support::{post, seed_connection, serve, state};
        use axum::{http::{StatusCode, Uri}, routing::any};
        use std::sync::{Arc, Mutex};

        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let recorder = seen.clone();
        let address = serve(axum::Router::new().fallback(any(move |uri: Uri| {
            let recorder = recorder.clone();
            async move {
                recorder.lock().unwrap().push(uri.path().to_owned());
                axum::Json(serde_json::json!({"id": "vid-1", "status": "pending"}))
            }
        })))
        .await;
        let (_dir, state) = state();
        seed_connection(
            &state,
            "conn-1",
            "openai",
            "apikey",
            1,
            serde_json::json!({"apiKey": "sk-test", "baseUrl": format!("http://{address}")}),
        );
        for route in ["/videos/generations", "/videos/edits", "/videos/extensions"] {
            let (status, _, body) = post(
                super::routes(),
                &state,
                route,
                "application/json",
                br#"{"model":"openai/sora-2","prompt":"x","video":"vid-0"}"#.to_vec(),
                &[],
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{route}: {}", String::from_utf8_lossy(&body));
        }
        assert_eq!(
            *seen.lock().unwrap(),
            ["/v1/videos/generations", "/v1/videos/edits", "/v1/videos/extensions"]
        );
    }

    // Go runs the uc-web / veoaifree-web / grok-web video lanes for each combo member too.
    #[tokio::test]
    async fn video_combo_dispatches_the_uc_web_lane() {
        use crate::media::test_support::{post, state};
        let (_dir, state) = state();
        state
            .repo
            .create_combo("uc-video-combo", "uc-video-combo", Some("video"), r#"["uc-web/not-a-model"]"#, "", "fallback")
            .unwrap();
        for route in ["/videos/generations", "/videos/edits"] {
            let (status, _, body) = post(
                super::routes(),
                &state,
                route,
                "application/json",
                br#"{"model":"uc-video-combo","prompt":"a dance"}"#.to_vec(),
                &[],
            )
            .await;
            let text = String::from_utf8_lossy(&body);
            assert!(text.contains("Unknown UC video model"), "{route}: status {status}, want the uc-web lane to answer; got: {text}");
        }
    }

    // Go routes only `GET /videos/{id}`: a missing id matches no route.
    #[tokio::test]
    async fn video_get_without_an_id_is_not_routed() {
        use crate::media::test_support::{call, state};
        use axum::{body::Body, http::{Request, StatusCode}};
        let (_dir, state) = state();
        let request = Request::get("/videos/").body(Body::empty()).unwrap();
        let (status, _, _) = call(super::routes(), &state, request).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    // go: internal/handlers/media/multimodal_test.go::TestHandleVideoGet_xai
    // Go's routed `MediaHandler.HandleVideoGet` answers the completed stub itself and never calls the provider.
    #[tokio::test]
    async fn video_get_answers_completed_without_calling_the_provider() {
        use crate::media::test_support::{call, seed_connection, serve, state};
        use axum::{body::Body, http::{Request, StatusCode, Uri}, routing::any};
        use std::sync::{Arc, Mutex};

        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let recorder = seen.clone();
        let address = serve(axum::Router::new().fallback(any(move |uri: Uri| {
            let recorder = recorder.clone();
            async move {
                recorder.lock().unwrap().push(uri.path().to_owned());
                axum::Json(json!({"id":"vid-abc123","status":"completed","video":{"url":"https://example.com/video.mp4"}}))
            }
        })))
        .await;
        let (_dir, state) = state();
        seed_connection(&state, "conn-xai", "xai", "apikey", 1, json!({"apiKey": "sk-xai-test", "baseUrl": format!("http://{address}")}));
        let request = Request::get("/videos/vid-abc123").body(Body::empty()).unwrap();
        let (status, _, body) = call(super::routes(), &state, request).await;
        assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        let value: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["status"], "completed");
        assert_eq!(value["id"], "vid-abc123");
        assert!(seen.lock().unwrap().is_empty());
    }

    // go: internal/handlers/media/media_multipart_test.go::TestVideoGet_InvalidID
    #[tokio::test]
    async fn rejects_invalid_video_job_ids() {
        use axum::{extract::Path, http::StatusCode};

        for id in ["..", "a/b", "a\\b"] {
            let response = super::video_get(Path(id.to_owned())).await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{id}");
        }
    }
}
