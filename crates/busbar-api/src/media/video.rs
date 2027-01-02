use axum::{
    Router,
    body::{Body, to_bytes},
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderValue, Request, StatusCode},
    response::Response,
    routing::{get, post},
};
use serde::Deserialize;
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
    memo: &busbar_db::repo::RequestMemo,
    model: &str,
    body: &[u8],
    headers: &axum::http::HeaderMap,
) -> Option<Response> {
    let target = busbar_chat::resolution::resolve_model_for_request(&state.chat, model, memo).ok()?;
    match busbar_providers::models::resolve_provider_alias(&target.provider) {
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
        .get::<busbar_auth::AuthenticatedApiKey>()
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

#[derive(Deserialize)]
struct PollQuery {
    provider: Option<String>,
}

/// Busbar `resolveGetProvider`: the provider of the pinned account, else `?provider=`, else xai.
fn poll_provider(state: &ApiState, pinned: &str, queried: Option<String>) -> String {
    let of_pinned = (!pinned.is_empty())
        .then(|| state.repo.get_provider_connection_by_id(pinned).ok().flatten())
        .flatten()
        // Another account's connection is not named back to a client.
        .filter(|connection| state.client().is_none_or(|client| connection.in_scope(Some(client))))
        .map(|connection| connection.provider);
    of_pinned
        .into_iter()
        .chain(queried)
        .find(|provider| busbar_providers::registry::get(provider).is_some())
        .unwrap_or_else(|| "xai".to_owned())
}

/// A job id is all a poll names, so a key with a model list needs some grant at the provider.
fn may_poll(state: &ApiState, memo: &busbar_db::repo::RequestMemo, key: &busbar_db::repo::ApiKey, provider: &str) -> Result<bool, String> {
    let provider = busbar_providers::models::resolve_provider_alias(provider);
    let key_ref = busbar_chat::access_policy::KeyRef { id: key.id.clone(), plan_id: None };
    let patterns = busbar_chat::access_policy::effective_allowed_models(&state.repo, &key_ref).map_err(|cause| cause.to_string())?;
    let listed = |pattern: &String| {
        pattern == "*"
            || busbar_providers::models::resolve_provider_alias(pattern.split_once('/').map_or(pattern.as_str(), |(name, _)| name))
                == provider
    };
    if !patterns.is_empty() && !patterns.iter().any(listed) {
        return Ok(false);
    }
    match busbar_chat::key_access::Access::open(&state.chat, memo, key) {
        Ok(Some(access)) => Ok(access.allows_any_model_of(provider)),
        Ok(None) => Ok(true),
        Err(failure) => Err(failure.to_string()),
    }
}

/// Asks the provider how job `id` is doing (Busbar `handleVideoGet`); an unknown job is the
/// provider's error, never a made-up answer. A pinned account is asked first, then the rest.
async fn video_get(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    Query(query): Query<PollQuery>,
    headers: HeaderMap,
    key: Option<axum::Extension<busbar_auth::AuthenticatedApiKey>>,
) -> Response {
    use crate::media::forward::{error, media_connections_for_request, pinned_header, video_poll};

    if !valid_job_id(&id) {
        return error(StatusCode::BAD_REQUEST, "invalid video job id");
    }
    let key = key.map(|axum::Extension(key)| key.0);
    let state = state.scoped(key.as_ref());
    let memo = state.chat.request_memo();
    let pinned = pinned_header(&headers);
    let provider = poll_provider(&state, pinned, query.provider);
    if let Some(key) = &key {
        match may_poll(&state, &memo, key, &provider) {
            Ok(true) => {}
            Ok(false) => return error(StatusCode::FORBIDDEN, "This API key is not allowed to use this provider"),
            Err(reason) => return error(StatusCode::SERVICE_UNAVAILABLE, format!("Policy service temporarily unavailable: {reason}")),
        }
    }
    let connections = match media_connections_for_request(&state, &memo, &provider, "video", "", pinned) {
        Ok(connections) => connections,
        Err(_) => return error(StatusCode::BAD_REQUEST, format!("No credentials for provider: {provider}")),
    };
    let mut answer = error(StatusCode::BAD_REQUEST, format!("No credentials for provider: {provider}"));
    for connection in connections {
        answer = video_poll(&state, &connection.id, &id).await;
        // The account that does not hold the job says so; another of the same provider may.
        if answer.status() != StatusCode::NOT_FOUND {
            if let Ok(value) = HeaderValue::from_str(&connection.id) {
                answer.headers_mut().insert("x-busbar-connection-id", value);
            }
            break;
        }
    }
    answer
}

fn valid_job_id(id: &str) -> bool {
    !(id.contains("..") || id.contains('/') || id.contains('\\'))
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

    #[test]
    fn iso_video_poll_does_not_name_another_accounts_provider() {
        use crate::media::test_support::{seed_connection, state};
        let (_dir, state) = state();
        seed_connection(&state, "conn-other", "openai", "apikey", 1, serde_json::json!({"apiKey": "k", "providerSpecificData": {"ownerKeyId": "someone-else"}}));
        let params = busbar_db::repo::CreateApiKeyParams { id: "me".into(), key: "sk-client".into(), name: None, machine_id: None, key_display: None, token_quota: 0, context_limit: 0 };
        let rules = busbar_db::repo::KeyRules { client_email: Some(Some("me@example.com".into())), ..Default::default() };
        state.repo.create_api_key_with_rules(params, &rules).unwrap();
        let client = state.repo.get_api_key_by_id("me").unwrap().unwrap();
        assert_eq!(super::poll_provider(&state.scoped(Some(&client)), "conn-other", None), "xai");
        assert_eq!(super::poll_provider(&state, "conn-other", None), "openai");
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
    // Differs from Go: its routed handler answers a "completed" stub without calling out; like
    // Busbar `handleVideoGet`, the gateway asks the provider and returns what it says.
    #[tokio::test]
    async fn video_get_answers_what_the_provider_says() {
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
        assert_eq!(value["video"]["url"], "https://example.com/video.mp4");
        assert_eq!(*seen.lock().unwrap(), ["/v1/videos/vid-abc123"]);
    }

    // go: internal/handlers/media/media_multipart_test.go::TestVideoGet_InvalidID
    #[test]
    fn rejects_invalid_video_job_ids() {
        for id in ["..", "a/b", "a\\b"] {
            assert!(!super::valid_job_id(id), "{id}");
        }
    }
}
