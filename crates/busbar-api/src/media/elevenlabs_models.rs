//! ElevenLabs live TTS model catalog for the dashboard example card
//! (`GET /api/media-providers/tts/elevenlabs/models`), cached 24h per API key.

use std::{
    collections::BTreeMap,
    sync::{LazyLock, Mutex},
    time::{Duration, SystemTime},
};

use axum::{
    Json, Router,
    extract::{Query, State},
    response::{IntoResponse, Response},
    routing::get,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::ApiState;

const MODELS_URL: &str = "https://api.elevenlabs.io/v1/models";
const CACHE_TTL: Duration = Duration::from_secs(24 * 60 * 60);
const MAX_BODY: usize = 4 << 20;

type ModelCache = BTreeMap<String, (SystemTime, Vec<Value>)>;
pub(super) static CACHE: LazyLock<Mutex<ModelCache>> = LazyLock::new(Default::default);

pub(super) fn routes() -> Router<ApiState> {
    Router::new().route("/api/media-providers/tts/elevenlabs/models", get(handler))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ModelsQuery {
    api_key: Option<String>,
}

/// The account's live TTS model catalog; served from the cache while fresh.
pub(super) async fn fetch_models(
    client: &reqwest::Client,
    url: &str,
    api_key: &str,
) -> Result<Vec<Value>, String> {
    if let Some((fetched, models)) = CACHE
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .get(api_key)
        && fetched.elapsed().is_ok_and(|age| age < CACHE_TTL)
    {
        return Ok(models.clone());
    }
    if api_key.is_empty() {
        return Err("no ElevenLabs API key configured".into());
    }
    let response = client
        .get(url)
        .header("xi-api-key", api_key)
        .send()
        .await
        .map_err(|error| error.to_string())?;
    if !response.status().is_success() || response.status().as_u16() != 200 {
        return Err(format!(
            "ElevenLabs models fetch failed: {}",
            response.status().as_u16()
        ));
    }
    let body = response.bytes().await.map_err(|error| error.to_string())?;
    let raw: Value = serde_json::from_slice(&body[..body.len().min(MAX_BODY)])
        .map_err(|error| error.to_string())?;
    let models: Vec<Value> = raw
        .get("models")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        // Only TTS-capable models; alpha-gated ones stay out until the account has access.
        .filter(|model| {
            model.get("can_do_text_to_speech").and_then(Value::as_bool) == Some(true)
                && model.get("requires_alpha_access").and_then(Value::as_bool) != Some(true)
        })
        .filter_map(|model| {
            let id = model
                .get("model_id")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())?;
            let name = model
                .get("name")
                .and_then(Value::as_str)
                .filter(|name| !name.is_empty())
                .unwrap_or(id);
            Some(json!({
                "id": id,
                "name": name,
                "description": model.get("description").and_then(Value::as_str).unwrap_or_default(),
                "provider": "elevenlabs",
                "kind": "tts",
            }))
        })
        .collect();
    CACHE
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .insert(api_key.to_owned(), (SystemTime::now(), models.clone()));
    Ok(models)
}

/// The builtin catalog served when the account has no key or the live fetch fails.
pub(super) fn static_models() -> Vec<Value> {
    busbar_providers::models::provider_model_kinds_for("elevenlabs")
        .into_iter()
        .flatten()
        .filter(|(_, kind)| kind.as_str() == "tts")
        .map(|(id, _)| json!({"id": id, "name": id, "provider": "elevenlabs", "kind": "tts"}))
        .collect()
}

async fn handler(State(state): State<ApiState>, Query(query): Query<ModelsQuery>) -> Response {
    let api_key = match query.api_key.filter(|key| !key.is_empty()) {
        Some(key) => key,
        None => state
            .repo
            .get_provider_connections_in_scope("elevenlabs", true, None)
            .ok()
            .and_then(|connections| {
                connections.into_iter().find_map(|connection| {
                    let data: Value = serde_json::from_str(&connection.data).ok()?;
                    data.get("apiKey")
                        .and_then(Value::as_str)
                        .or_else(|| data.get("accessToken").and_then(Value::as_str))
                        .filter(|key| !key.is_empty())
                        .map(str::to_owned)
                })
            })
            .unwrap_or_default(),
    };
    match fetch_models(&state.http, MODELS_URL, &api_key).await {
        Ok(models) if !models.is_empty() => {
            Json(json!({"models": models, "source": "live"})).into_response()
        }
        _ => Json(json!({"models": static_models(), "source": "static"})).into_response(),
    }
}

#[cfg(test)]
#[path = "elevenlabs_models_test.rs"]
mod elevenlabs_models_test;
