//! Media slice module; routes registered from `mod.rs`.

use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::State,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::post,
};
use serde_json::json;

use crate::ApiState;

#[path = "audio_native.rs"]
mod audio_native;
pub(super) use audio_native::connection_root;
#[cfg(test)]
#[path = "audio_test.rs"]
mod audio_test;
#[cfg(test)]
#[path = "busbar_audio_test.rs"]
mod busbar_audio_test;
#[path = "elevenlabs_models.rs"]
mod elevenlabs_models;
#[path = "speech_live.rs"]
mod speech_live;
pub(super) use speech_live::live_streams_closed;
#[path = "voices.rs"]
mod voices;
pub(super) use voices::language_name;

pub fn routes() -> Router<ApiState> {
    speech_live::routes()
        .route("/audio/speech", post(speech))
        .route("/audio/transcriptions", post(transcription))
        .route("/audio/translations", post(translation))
        .route("/v1/audio/speech", post(speech))
        .route("/audio/music", post(music))
        .route("/v1/audio/music", post(music))
        .route("/audio/sound-generation", post(sound_generation))
        .route("/audio/voices", axum::routing::get(voices::list_voices))
        .route("/v1/audio/voices", axum::routing::get(voices::api_voices))
        .route("/v1/audio/transcriptions", post(transcription))
        .route("/v1/audio/translations", post(translation))
        .route("/v1/audio/sound-generation", post(sound_generation))
}

pub fn dashboard_routes() -> Router<ApiState> {
    voices::dashboard_routes().merge(elevenlabs_models::routes())
}

async fn speech(State(state): State<ApiState>, request: axum::extract::Request) -> Response {
    let (parts, body) = request.into_parts();
    let key = parts
        .extensions
        .get::<busbar_auth::AuthenticatedApiKey>()
        .map(|key| key.0.clone());
    let state = state.scoped(key.as_ref());
    let body = match to_bytes(body, 10 * 1024 * 1024).await {
        Ok(body) => body,
        Err(_) => return error(StatusCode::PAYLOAD_TOO_LARGE, "media body exceeds 10MB"),
    };
    if let Err(message) = validate_text(&body, "input") {
        return error(StatusCode::BAD_REQUEST, message);
    }
    // Gate here, not only in the generic forwarder: the native lanes below
    // resolve the model and synthesise without reaching it.
    let memo = state.chat.request_memo();
    let requested = serde_json::from_slice::<serde_json::Value>(&body)
        .ok()
        .and_then(|payload| {
            payload
                .get("model")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        });
    if let Some(model) = requested.as_deref()
        && let Some(response) =
            super::forward::model_access_denied(&state, &memo, key.as_ref(), "tts", model)
    {
        return response;
    }
    // Go `HandleAudioSpeech`: MiMo leaves the generic forwarder, so it takes the cap guard here.
    let mimo_usage = if let Some(model) = requested.as_deref()
        && busbar_chat::resolution::resolve_model(&state.chat, model)
            .is_ok_and(|target| target.provider == "xiaomi-mimo")
    {
        let content_type = parts
            .headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("application/json");
        match super::media_caps::measure(&body, content_type) {
            Ok(usage) => Some(usage),
            Err(response) => return response,
        }
    } else {
        None
    };
    if let Some(mut response) =
        super::tts::dispatch(&state, &body, &parts.headers, parts.uri.query()).await
    {
        if let Some(usage) = &mimo_usage {
            super::forward::set_usage_headers(&mut response, usage);
        }
        return response;
    }
    if let Some(response) =
        audio_native::speech(&state, &body, &parts.headers, parts.uri.query()).await
    {
        return response;
    }
    super::forward::forward_request(
        &state,
        axum::extract::Request::from_parts(parts, Body::from(body)),
        "tts",
        |_, config| super::forward::media_forward_url(config, "/v1/audio/speech"),
    )
    .await
}

fn validate_text(body: &[u8], field: &str) -> Result<(), &'static str> {
    let payload: serde_json::Value =
        serde_json::from_slice(body).map_err(|_| "invalid JSON body")?;
    if payload
        .get(field)
        .and_then(serde_json::Value::as_str)
        .is_none_or(|text| text.trim().is_empty())
    {
        return Err(match field {
            "input" => "Missing required field: input",
            "text" => "missing required field: text",
            _ => "missing required field: prompt",
        });
    }
    Ok(())
}

async fn transcription(State(state): State<ApiState>, request: axum::extract::Request) -> Response {
    forward_stt(&state, request, "/v1/audio/transcriptions").await
}

async fn translation(State(state): State<ApiState>, request: axum::extract::Request) -> Response {
    forward_stt(&state, request, "/v1/audio/translations").await
}

async fn forward_stt(
    state: &ApiState,
    request: axum::extract::Request,
    path: &'static str,
) -> Response {
    forward_audio(state, request, "stt", path).await
}

async fn forward_audio(
    state: &ApiState,
    request: axum::extract::Request,
    kind: &str,
    path: &'static str,
) -> Response {
    let (parts, body) = request.into_parts();
    let key = parts
        .extensions
        .get::<busbar_auth::AuthenticatedApiKey>()
        .map(|key| key.0.clone());
    let scoped = state.scoped(key.as_ref());
    let state = &scoped;
    let is_multipart = parts
        .headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|content_type| {
            content_type
                .to_ascii_lowercase()
                .starts_with("multipart/form-data")
        });
    // The server's path-aware body limit middleware already bounded this body.
    let body = match to_bytes(body, usize::MAX).await {
        Ok(body) => body,
        Err(_) => {
            return error(
                StatusCode::PAYLOAD_TOO_LARGE,
                if is_multipart {
                    "media body exceeds 128MB"
                } else {
                    "media body exceeds 10MB"
                },
            );
        }
    };
    let content_type = parts
        .headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    // The one place the transcription model is read: the gate judges it and the lanes below get
    // exactly this string, so no lane can run a model the gate did not see.
    let model = if is_multipart {
        match super::stt::parse_form(&body, content_type).await {
            Ok(form) if !form.model.is_empty() => form.model,
            Ok(_) => super::forward::request_model(None, &[], "", kind).unwrap_or_default().to_owned(),
            Err(failure) => {
                // A key with a model rule is never judged on a body this server cannot read.
                if failure.status == StatusCode::BAD_REQUEST
                    || key.as_ref().is_some_and(busbar_db::repo::ApiKey::has_model_rule)
                {
                    return error(StatusCode::BAD_REQUEST, "invalid multipart form data");
                }
                super::forward::request_model(None, &body, content_type, kind)
                    .unwrap_or_default()
                    .to_owned()
            }
        }
    } else {
        let payload = serde_json::from_slice::<serde_json::Value>(&body).ok();
        super::forward::request_model(payload.as_ref(), &body, content_type, kind)
            .unwrap_or_default()
            .to_owned()
    };
    // Access first, for the native lanes below as well: a denied key is answered 403, never
    // told the cap.
    if let Some(response) = super::forward::model_access_denied(
        state,
        &state.chat.request_memo(),
        key.as_ref(),
        kind,
        &model,
    ) {
        return response;
    }
    if is_multipart
        && let Err(response) = super::media_caps::measure(&body, content_type)
    {
        return response;
    }
    if let Some(response) = super::stt::dispatch(state, &model, &body, &parts.headers, path).await {
        return response;
    }
    if let Some(response) = audio_native::transcription(state, &model, &body, &parts.headers, path).await {
        return response;
    }
    super::forward::forward_request(
        state,
        axum::extract::Request::from_parts(parts, Body::from(body)),
        kind,
        move |provider, config| {
            if provider == "elevenlabs" {
                Some((
                    std::borrow::Cow::Owned(format!("https://api.elevenlabs.io{path}")),
                    "POST",
                ))
            } else {
                super::forward::media_forward_url(config, path)
            }
        },
    )
    .await
}

async fn music(State(state): State<ApiState>, request: axum::extract::Request) -> Response {
    forward_json_audio(&state, request, "prompt", "/v1/music").await
}

async fn sound_generation(
    State(state): State<ApiState>,
    request: axum::extract::Request,
) -> Response {
    forward_json_audio(&state, request, "text", "/v1/sound-generation").await
}

async fn forward_json_audio(
    state: &ApiState,
    request: axum::extract::Request,
    text_field: &str,
    elevenlabs_path: &str,
) -> Response {
    let (parts, body) = request.into_parts();
    let key = parts
        .extensions
        .get::<busbar_auth::AuthenticatedApiKey>()
        .map(|key| key.0.clone());
    let scoped = state.scoped(key.as_ref());
    let state = &scoped;
    let body = match to_bytes(body, 10 * 1024 * 1024).await {
        Ok(body) => body,
        Err(_) => return error(StatusCode::PAYLOAD_TOO_LARGE, "media body exceeds 10MB"),
    };
    if let Err(message) = validate_text(&body, text_field) {
        return error(StatusCode::BAD_REQUEST, message);
    }
    // Gate here: the native lane below spends the account without reaching the forwarder.
    let payload = serde_json::from_slice::<serde_json::Value>(&body).ok();
    if let Some(model) = super::forward::request_model(payload.as_ref(), &body, "", "sound")
        && let Some(response) = super::forward::model_access_denied(
            state,
            &state.chat.request_memo(),
            key.as_ref(),
            "sound",
            model,
        )
    {
        return response;
    }
    if let Some(response) =
        audio_native::elevenlabs_sound(state, &body, &parts.headers, text_field).await
    {
        return response;
    }
    let target_path = elevenlabs_path.to_owned();
    super::forward::forward_request(
        state,
        axum::extract::Request::from_parts(parts, Body::from(body)),
        "sound",
        move |provider, config| {
            if provider == "elevenlabs" {
                Some((
                    std::borrow::Cow::Owned(format!("https://api.elevenlabs.io{target_path}")),
                    "POST",
                ))
            } else {
                Some((std::borrow::Cow::Borrowed(config.tts_url?), "POST"))
            }
        },
    )
    .await
}

fn error(status: StatusCode, message: impl Into<String>) -> Response {
    let message = message.into();
    (
        status,
        Json(json!({"error":{"message":message,"type":"invalid_request_error"}})),
    )
        .into_response()
}
