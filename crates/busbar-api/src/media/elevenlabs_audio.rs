//! ElevenLabs music and sound-generation lanes (Go `elevenlabs_music.go`, `elevenlabs_sound.go`).
//!
//! Both rotate over the active ElevenLabs connections, lock a failing one for the classified
//! cooldown (never from a probe), and stop at once on a pinned connection or a non-retryable
//! failure. They differ in how an upstream failure reaches the client: music wraps it in a 502,
//! sound passes the upstream status and body through.

use axum::{
    body::Body,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use busbar_db::repo::ProviderConnection;
use serde_json::{Value, json};

use super::media_error;
use crate::ApiState;

/// The API root a connection names for itself, without `/v1` or an endpoint path. The dashboard
/// stores it in `providerSpecificData`; data-residency keys are rejected by the global host.
pub(super) fn connection_root(data: &Value) -> Option<&str> {
    let base = [data.get("baseUrl"), data.pointer("/providerSpecificData/baseUrl")]
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|base| base.trim().trim_end_matches('/'))
        .find(|base| !base.is_empty())?;
    let base = base
        .strip_suffix("/text-to-speech")
        .or_else(|| base.strip_suffix("/speech-to-text"))
        .unwrap_or(base);
    Some(base.strip_suffix("/v1").unwrap_or(base))
}

/// One failed attempt, as the client will see it if no later connection succeeds.
enum Failure {
    /// A JSON error envelope.
    Message(StatusCode, String),
    /// The upstream status with its body verbatim.
    Raw(StatusCode, Vec<u8>),
}

impl Failure {
    fn into_response(self) -> Response {
        match self {
            Self::Message(status, message) => media_error(status, message),
            Self::Raw(status, body) => (
                status,
                [(header::CONTENT_TYPE, "application/json")],
                Body::from(body),
            )
                .into_response(),
        }
    }
}

/// What a failed attempt means for the rotation.
struct Attempt {
    failure: Failure,
    retryable: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Lane {
    Music,
    Sound,
}

pub(super) async fn generate(
    state: &ApiState,
    body: &[u8],
    headers: &HeaderMap,
    field: &str,
) -> Option<Response> {
    let request: Value = serde_json::from_slice(body).ok()?;
    let lane = if field == "prompt" { Lane::Music } else { Lane::Sound };
    let model = request
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let target = (!model.is_empty())
        .then(|| busbar_chat::resolution::resolve_model(&state.chat, model).ok())
        .flatten();
    if model
        .split_once('/')
        .is_some_and(|(provider, _)| provider != "elevenlabs")
        || target.as_ref().is_some_and(|target| target.provider != "elevenlabs")
    {
        return None;
    }
    let config = busbar_providers::registry::get("elevenlabs")?;
    let (path, upstream_body, lock_model) = match lane {
        Lane::Music => (
            "/v1/music",
            json!({
                "prompt": request.get("prompt").cloned().unwrap_or(Value::Null),
                "duration_seconds": request.get("duration_seconds").cloned().unwrap_or(Value::Null),
                "model": model,
            }),
            if model.is_empty() { "music" } else { model }.to_owned(),
        ),
        Lane::Sound => (
            "/v1/sound-generation",
            json!({
                "text": request.get("text").cloned().unwrap_or(Value::Null),
                "duration_seconds": request.get("duration_seconds").cloned().unwrap_or(Value::Null),
                "prompt_influence": request.get("prompt_influence").cloned().unwrap_or(Value::Null),
            }),
            model
                .split_once('/')
                .map(|(_, name)| name.trim())
                .filter(|name| !name.is_empty())
                .unwrap_or("sound-generation")
                .to_owned(),
        ),
    };
    let kind = if lane == Lane::Music { "music" } else { "sound" };
    let connections = match crate::media::forward::media_connections(state, "elevenlabs", kind, model) {
        Ok(connections) => connections,
        // Go: music answers its fixed text, sound the selector's own message; both are a 503.
        Err(message) => {
            let message = if lane == Lane::Music { "no active connection for elevenlabs".to_owned() } else { message };
            return Some(media_error(StatusCode::SERVICE_UNAVAILABLE, message));
        }
    };
    let pinned = headers
        .get("x-connection-id")
        .or_else(|| headers.get("x-provider-connection-id"))
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty());
    let mut last: Option<Failure> = None;
    for connection in connections
        .iter()
        .filter(|connection| pinned.is_none_or(|id| id == connection.id))
    {
        // A cooling connection is not a candidate unless the caller pinned it.
        if pinned.is_none()
            && (state
                .repo
                .is_connection_model_locked(&connection.id, &lock_model)
                .unwrap_or(false)
                || busbar_db::repo::connection_blocked_until(&connection.data)
                    .is_some_and(|until| until > chrono::Utc::now()))
        {
            continue;
        }
        match attempt(state, config, connection, path, &upstream_body, lane, &lock_model).await {
            Ok(response) => return Some(response),
            Err(Attempt { failure, retryable }) => {
                if pinned.is_some() || !retryable {
                    return Some(failure.into_response());
                }
                last = Some(failure);
            }
        }
    }
    Some(match last {
        Some(failure) => failure.into_response(),
        None => media_error(
            StatusCode::SERVICE_UNAVAILABLE,
            match lane {
                Lane::Music => "no active connection for elevenlabs".to_owned(),
                Lane::Sound => "no active connections for provider: elevenlabs".to_owned(),
            },
        ),
    })
}

async fn attempt(
    state: &ApiState,
    config: &busbar_providers::registry::ProviderConfig,
    connection: &ProviderConnection,
    path: &str,
    upstream_body: &Value,
    lane: Lane,
    lock_model: &str,
) -> Result<Response, Attempt> {
    let fail = |status: StatusCode, message: String, retryable: bool| Attempt {
        failure: Failure::Message(status, message),
        retryable,
    };
    let data: Value = serde_json::from_str(&connection.data).unwrap_or(Value::Null);
    let key = data
        .get("apiKey")
        .and_then(Value::as_str)
        .filter(|key| !key.is_empty())
        .or_else(|| data.get("accessToken").and_then(Value::as_str))
        .unwrap_or_default();
    if key.is_empty() {
        return Err(fail(
            StatusCode::UNAUTHORIZED,
            match lane {
                Lane::Music => "no API key found for elevenlabs connection".to_owned(),
                Lane::Sound => "no API key found".to_owned(),
            },
            true,
        ));
    }
    let root = connection_root(&data)
        .or_else(|| {
            config
                .base_url
                .map(str::trim)
                .filter(|base| !base.is_empty() && lane == Lane::Music)
        })
        .unwrap_or("https://api.elevenlabs.io");
    let url = format!("{}{path}", root.trim_end_matches('/'));
    if let Err(message) = crate::media::forward::validate_target_url(&url).await {
        return Err(fail(StatusCode::FORBIDDEN, message, false));
    }
    crate::media::meter::note_connection(connection);
    let client = crate::media::forward_conn::connection_client(state, "elevenlabs", &data, false, &url)
        .map_err(|message| fail(StatusCode::BAD_GATEWAY, message, true))?;
    let mut upstream = client
        .post(&url)
        .header(header::CONTENT_TYPE, "application/json")
        .header(config.auth_header.unwrap_or("xi-api-key"), key);
    if lane == Lane::Music {
        for (name, value) in config.static_headers {
            upstream = upstream.header(*name, *value);
        }
    }
    let response = upstream.json(upstream_body).send().await.map_err(|error| {
        fail(
            StatusCode::BAD_GATEWAY,
            match lane {
                Lane::Music => format!("elevenlabs music request failed: {error}"),
                Lane::Sound => format!("upstream request failed: {error}"),
            },
            true,
        )
    })?;
    let status = response.status();
    if status != reqwest::StatusCode::OK {
        let raw = response.bytes().await.map_err(|error| {
            fail(StatusCode::BAD_GATEWAY, format!("read response: {error}"), true)
        })?;
        // Music classifies the first 300 bytes, sound the first 1024 (Go).
        let kept = &raw[..raw.len().min(if lane == Lane::Music { 300 } else { 1024 })];
        let snippet = String::from_utf8_lossy(kept).trim().to_owned();
        let classification = busbar_providers::errors::classify_error(
            status.as_u16(),
            &snippet,
            0,
            Some(if lane == Lane::Music { &raw[..] } else { kept }),
        );
        if classification.should_fallback && !crate::media::is_probe() {
            let _ = state.repo.lock_connection_model(
                &connection.id,
                lock_model,
                (classification.cooldown_ms / 1000).max(1) as i64,
                classification.new_backoff_level as i64,
            );
        }
        let failure = match lane {
            Lane::Music => Failure::Message(
                StatusCode::BAD_GATEWAY,
                format!("elevenlabs music failed with status {}: {snippet}", status.as_u16()),
            ),
            Lane::Sound => Failure::Raw(
                StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY),
                kept.to_vec(),
            ),
        };
        return Err(Attempt {
            failure,
            retryable: classification.should_fallback,
        });
    }
    let audio = response.bytes().await.map_err(|error| {
        fail(StatusCode::BAD_GATEWAY, format!("read response: {error}"), true)
    })?;
    let _ = state.repo.update_connection_last_used(&connection.id);
    if !crate::media::is_probe() {
        let _ = state.repo.unlock_connection_model(&connection.id, lock_model);
    }
    Ok((
        StatusCode::OK,
        [(header::CONTENT_TYPE, "audio/mpeg")],
        Body::from(audio),
    )
        .into_response())
}

#[cfg(test)]
#[path = "elevenlabs_audio_test.rs"]
mod tests;
