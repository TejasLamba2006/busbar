use crate::ApiState;
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use busbar_tokensaver::{Intensity, RTKConfig, RawRetention, caveman, compress_text, filter_catalog};
use serde::Deserialize;
use serde_json::json;

pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route("/api/tokensaver/rtk/filters", get(filters))
        .route("/api/tokensaver/rtk/test", post(test_rtk))
        .route("/api/tokensaver/caveman/test", post(test_caveman))
}

fn error(message: &str) -> Response {
    crate::media::error_json::json_error(StatusCode::BAD_REQUEST, message)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Config {
    mode: busbar_tokensaver::Mode,
    intensity: Intensity,
    max_lines: usize,
    max_chars: usize,
    deduplicate: bool,
    categories: std::collections::BTreeMap<String, bool>,
    filters: std::collections::BTreeMap<String, bool>,
    raw_retention: RawRetention,
}

impl Default for Config {
    fn default() -> Self {
        let config = RTKConfig::default();
        Self {
            mode: config.mode,
            intensity: config.intensity,
            max_lines: config.max_lines,
            max_chars: config.max_chars,
            deduplicate: config.deduplicate,
            categories: config.categories,
            filters: config.filters,
            raw_retention: config.raw_retention,
        }
    }
}

impl From<Config> for RTKConfig {
    fn from(value: Config) -> Self {
        Self {
            mode: value.mode,
            intensity: value.intensity,
            max_lines: value.max_lines,
            max_chars: value.max_chars,
            deduplicate: value.deduplicate,
            categories: value.categories,
            filters: value.filters,
            raw_retention: value.raw_retention,
            tools: Default::default(),
        }
    }
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct TestRtk {
    text: String,
    command: String,
    tool: String,
    config: Option<Config>,
}

async fn body<T: for<'de> Deserialize<'de>>(body: Body) -> Result<T, Response> {
    let bytes = to_bytes(body, 1024 * 1024)
        .await
        .map_err(|_| error("failed to read body"))?;
    serde_json::from_slice(&bytes).map_err(|_| error("invalid JSON"))
}

async fn filters(State(state): State<ApiState>) -> Response {
    let raw = match state.repo.get_settings_raw() {
        Ok(value) => value,
        Err(err) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error":err.to_string()})),
            )
                .into_response();
        }
    };
    let mut cfg = RTKConfig::default();
    if let Some(categories) = raw
        .get("rtkCategories")
        .and_then(serde_json::Value::as_object)
    {
        cfg.categories.extend(
            categories
                .iter()
                .filter_map(|(key, value)| value.as_bool().map(|value| (key.clone(), value))),
        );
    }
    if let Some(filters) = raw.get("rtkFilters").and_then(serde_json::Value::as_object) {
        cfg.filters.extend(
            filters
                .iter()
                .filter_map(|(key, value)| value.as_bool().map(|value| (key.clone(), value))),
        );
    }
    (
        StatusCode::OK,
        Json(json!({"filters":filter_catalog(&cfg)})),
    )
        .into_response()
}

async fn test_rtk(State(state): State<ApiState>, request: axum::extract::Request) -> Response {
    let req = match body::<TestRtk>(request.into_body()).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let config = if let Some(config) = req.config {
        config.into()
    } else {
        let raw = match state.repo.get_settings_raw() {
            Ok(value) => value,
            Err(err) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({"error":err.to_string()})),
                )
                    .into_response();
            }
        };
        let mut config = RTKConfig::default();
        if let Some(mode) = raw.get("rtkMode").and_then(serde_json::Value::as_str) {
            config.mode = if mode == "advance" {
                busbar_tokensaver::Mode::Advance
            } else {
                busbar_tokensaver::Mode::Simple
            };
        }
        if let Some(intensity) = raw.get("rtkIntensity").and_then(serde_json::Value::as_str) {
            config.intensity = match intensity {
                "minimal" => Intensity::Minimal,
                "aggressive" => Intensity::Aggressive,
                _ => Intensity::Standard,
            };
        }
        if let Some(value) = raw.get("rtkMaxLines").and_then(serde_json::Value::as_u64)
            && value > 0
        {
            config.max_lines = value as usize;
        }
        if let Some(value) = raw.get("rtkMaxChars").and_then(serde_json::Value::as_u64)
            && value > 0
        {
            config.max_chars = value as usize;
        }
        if let Some(value) = raw
            .get("rtkDeduplicate")
            .and_then(serde_json::Value::as_bool)
        {
            config.deduplicate = value;
        }
        if let Some(values) = raw
            .get("rtkCategories")
            .and_then(serde_json::Value::as_object)
        {
            config.categories.extend(
                values
                    .iter()
                    .filter_map(|(k, v)| v.as_bool().map(|v| (k.clone(), v))),
            );
        }
        if let Some(values) = raw.get("rtkFilters").and_then(serde_json::Value::as_object) {
            config.filters.extend(
                values
                    .iter()
                    .filter_map(|(k, v)| v.as_bool().map(|v| (k.clone(), v))),
            );
        }
        config
    };
    let result = compress_text(&req.text, &req.command, &req.tool, &config);
    (StatusCode::OK, Json(result)).into_response()
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct TestCaveman {
    text: String,
    level: String,
    language: String,
    mode: String,
    preserve_keywords: String,
}

async fn test_caveman(request: axum::extract::Request) -> Response {
    let req = match body::<TestCaveman>(request.into_body()).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let level = if req.level.is_empty() {
        "full"
    } else {
        &req.level
    };
    let language = if req.language.is_empty() {
        "en"
    } else {
        &req.language
    };
    let (text, original, compressed) = if !req.text.trim().is_empty() && req.mode != "preview" {
        let output = caveman::compress_prompt(&req.text, &req.preserve_keywords);
        (output, req.text.len().div_ceil(4), 0)
    } else {
        let output = caveman::get_prompt(level, language).to_owned();
        let tokens = output.len().div_ceil(4);
        (output, tokens, tokens)
    };
    let compressed = if compressed == 0 {
        text.len().div_ceil(4)
    } else {
        compressed
    };
    let saved = original.saturating_sub(compressed);
    let pct = if original == 0 {
        0.0
    } else {
        (saved as f64 / original as f64 * 100.0 * 10.0).round() / 10.0
    };
    (StatusCode::OK, Json(json!({"text":text,"originalTokens":original,"compressedTokens":compressed,"savedPct":pct}))).into_response()
}
