//! Chaos Mode: fan one task out to the active providers and compare the answers.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::State,
    http::{Request, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use busbar_db::repo::ProviderConnection;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tower::ServiceExt;

use crate::ApiState;
use crate::media::error_json::json_error;

const SETTINGS_KEY: &str = "chaosModeConfig";
const MAX_CONCURRENCY: usize = 10;
const DEFAULT_TIMEOUT_MS: i64 = 120_000;
const DEFAULT_MAX_TOKENS: i64 = 4096;
const TIMEOUT_RANGE: (i64, i64) = (5_000, 600_000);
const MAX_TOKENS_RANGE: (i64, i64) = (256, 128_000);
const MAX_OVERRIDES: usize = 200;
const MAX_SYSTEM_PROMPT: usize = 10_000;
const MAX_TASK_LEN: usize = 100_000;
const MAX_PROVIDERS: usize = 50;

const DEFAULT_SYSTEM_PROMPT: &str = "You are one of several AI models working in CHAOS MODE.\n\nYour job:\n1. Analyze the user's task thoroughly\n2. Produce the best possible response using your unique strengths\n3. Be concise but complete — your output will be combined with other models' outputs\n4. Do NOT refer to \"other models\" or \"CHAOS MODE\" in your response — just answer the task directly";
const COLLABORATIVE_SYSTEM_PROMPT: &str = "You are one of several AI models working in CHAOS MODE (collaborative).\n\nYour job:\n1. You will see the task AND the previous model's output\n2. Build upon, refine, critique, or extend the previous work\n3. Add new insights, fix issues, or provide an alternative perspective\n4. Do NOT refer to \"CHAOS MODE\" or other models explicitly — just contribute your part naturally";
const NO_MODEL_PARTICIPANT: &str = "No model set for this provider. Set a model for it on the Chaos Mode page or a default model on the connection.";
const NO_MODEL_RUN: &str = "No provider has a model set. Set a model for each provider on the Chaos Mode page or a default model on its connection.";
const NOT_ENABLED: &str = "Chaos Mode is not enabled. Enable it in Dashboard → Chaos Mode.";

pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route(
            "/api/chaos/config",
            get(get_config).put(put_config).delete(delete_config),
        )
        .route("/api/chaos/run", post(run))
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct Override {
    #[serde(default)]
    provider_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    model_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    enabled: Option<bool>,
}

impl Override {
    fn is_enabled(&self) -> bool {
        self.enabled.unwrap_or(true)
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Config {
    enabled: bool,
    default_mode: String,
    provider_overrides: Vec<Override>,
    #[serde(skip_serializing_if = "String::is_empty")]
    system_prompt: String,
    timeout_ms: i64,
    max_tokens: i64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            enabled: false,
            default_mode: "parallel".into(),
            provider_overrides: Vec::new(),
            system_prompt: String::new(),
            timeout_ms: DEFAULT_TIMEOUT_MS,
            max_tokens: DEFAULT_MAX_TOKENS,
        }
    }
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Wire {
    enabled: Option<bool>,
    default_mode: Option<String>,
    provider_overrides: Option<Vec<Override>>,
    system_prompt: Option<String>,
    timeout_ms: Option<i64>,
    max_tokens: Option<i64>,
}

fn normalize(wire: Wire) -> Result<Config, String> {
    let mut cfg = Config {
        enabled: wire.enabled.unwrap_or(false),
        ..Config::default()
    };
    if let Some(mode) = wire.default_mode.filter(|m| !m.is_empty()) {
        cfg.default_mode = mode;
    }
    if cfg.default_mode != "parallel" && cfg.default_mode != "collaborative" {
        return Err("defaultMode must be parallel or collaborative".into());
    }
    cfg.provider_overrides = wire.provider_overrides.unwrap_or_default();
    for item in &mut cfg.provider_overrides {
        item.enabled = Some(item.is_enabled());
    }
    if cfg.provider_overrides.len() > MAX_OVERRIDES {
        return Err(format!(
            "providerOverrides: too many entries (max {MAX_OVERRIDES})"
        ));
    }
    if cfg
        .provider_overrides
        .iter()
        .any(|o| o.provider_id.trim().is_empty())
    {
        return Err("providerOverrides: providerId is required".into());
    }
    cfg.system_prompt = wire.system_prompt.unwrap_or_default();
    if cfg.system_prompt.len() > MAX_SYSTEM_PROMPT {
        return Err(format!(
            "systemPrompt too long (max {MAX_SYSTEM_PROMPT} chars)"
        ));
    }
    if let Some(ms) = wire.timeout_ms.filter(|v| *v != 0) {
        cfg.timeout_ms = ms;
    }
    if !(TIMEOUT_RANGE.0..=TIMEOUT_RANGE.1).contains(&cfg.timeout_ms) {
        return Err(format!(
            "timeoutMs must be between {} and {}",
            TIMEOUT_RANGE.0, TIMEOUT_RANGE.1
        ));
    }
    if let Some(tokens) = wire.max_tokens.filter(|v| *v != 0) {
        cfg.max_tokens = tokens;
    }
    if !(MAX_TOKENS_RANGE.0..=MAX_TOKENS_RANGE.1).contains(&cfg.max_tokens) {
        return Err(format!(
            "maxTokens must be between {} and {}",
            MAX_TOKENS_RANGE.0, MAX_TOKENS_RANGE.1
        ));
    }
    Ok(cfg)
}

/// A malformed or invalid stored value reads as the defaults.
fn config_from_settings(state: &ApiState) -> Config {
    state
        .repo
        .get_settings_raw()
        .ok()
        .and_then(|raw| raw.get(SETTINGS_KEY).filter(|v| !v.is_null()).cloned())
        .and_then(|value| serde_json::from_value::<Wire>(value).ok())
        .and_then(|wire| normalize(wire).ok())
        .unwrap_or_default()
}

fn store(state: &ApiState, value: Value) -> Result<(), Response> {
    let mut update = Map::new();
    update.insert(SETTINGS_KEY.into(), value);
    state
        .repo
        .update_settings_raw(&update)
        .map_err(|e| json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
}

async fn get_config(State(state): State<ApiState>) -> Response {
    (
        StatusCode::OK,
        Json(json!({"config": config_from_settings(&state)})),
    )
        .into_response()
}

async fn read_body(request: axum::extract::Request) -> Result<axum::body::Bytes, Response> {
    to_bytes(request.into_body(), 1 << 20)
        .await
        .map_err(|_| json_error(StatusCode::BAD_REQUEST, "failed to read body"))
}

async fn put_config(State(state): State<ApiState>, request: axum::extract::Request) -> Response {
    let body = match read_body(request).await {
        Ok(body) => body,
        Err(response) => return response,
    };
    let Ok(wire) = serde_json::from_slice::<Wire>(&body) else {
        return json_error(StatusCode::BAD_REQUEST, "Invalid JSON body");
    };
    let cfg = match normalize(wire) {
        Ok(cfg) => cfg,
        Err(message) => return json_error(StatusCode::BAD_REQUEST, message),
    };
    if let Err(response) = store(&state, json!(cfg)) {
        return response;
    }
    (
        StatusCode::OK,
        Json(json!({"config": cfg, "message": "Chaos config updated"})),
    )
        .into_response()
}

async fn delete_config(State(state): State<ApiState>) -> Response {
    if let Err(response) = store(&state, Value::Null) {
        return response;
    }
    (
        StatusCode::OK,
        Json(json!({"config": config_from_settings(&state), "message": "Chaos config reset to defaults"})),
    )
        .into_response()
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RunInput {
    task: String,
    providers: Vec<String>,
    mode: String,
    #[serde(rename = "systemPrompt")]
    system_prompt: String,
    #[serde(rename = "maxTokens")]
    max_tokens: Option<i64>,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct ModelResult {
    provider_id: String,
    provider_name: String,
    model_id: String,
    status: &'static str,
    content: Option<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    error: String,
    duration_ms: i64,
}

struct Participant {
    id: String,
    name: String,
    provider: String,
    default_model: String,
}

fn connection_name(c: &ProviderConnection) -> String {
    c.name
        .clone()
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| c.provider.clone())
}

fn connection_default_model(c: &ProviderConnection) -> String {
    let Ok(data) = serde_json::from_str::<Value>(&c.data) else {
        return String::new();
    };
    let direct = data
        .get("defaultModel")
        .and_then(Value::as_str)
        .map(str::trim);
    if let Some(model) = direct.filter(|m| !m.is_empty()) {
        return model.to_owned();
    }
    data.get("providerSpecificData")
        .and_then(|p| p.get("defaultModel"))
        .and_then(Value::as_str)
        .map(|m| m.trim().to_owned())
        .unwrap_or_default()
}

fn resolve_model(p: &Participant, overrides: &[Override]) -> String {
    for o in overrides.iter().filter(|o| o.is_enabled()) {
        if (o.provider_id.eq_ignore_ascii_case(&p.provider)
            || o.provider_id.eq_ignore_ascii_case(&p.id))
            && !o.model_id.trim().is_empty()
        {
            return o.model_id.trim().to_owned();
        }
    }
    p.default_model.clone()
}

fn disabled_override(overrides: &[Override], key: &str) -> bool {
    overrides
        .iter()
        .any(|o| !o.is_enabled() && o.provider_id.eq_ignore_ascii_case(key))
}

type Selection = (Vec<Participant>, Vec<ModelResult>);

fn select_participants(
    state: &ApiState,
    input: &RunInput,
    cfg: &Config,
) -> Result<Selection, Response> {
    let conns = match state.repo.get_provider_connections("", true) {
        Ok(conns) if !conns.is_empty() => conns,
        _ => {
            return Err(json_error(
                StatusCode::BAD_REQUEST,
                "No active provider connections found",
            ));
        }
    };
    let enabled: Vec<&Override> = cfg
        .provider_overrides
        .iter()
        .filter(|o| o.is_enabled())
        .collect();
    let mut selected: Vec<&ProviderConnection> = Vec::new();
    let mut skipped: Vec<&ProviderConnection> = Vec::new();
    if !input.providers.is_empty() {
        let wanted: HashSet<String> = input.providers.iter().map(|p| p.to_lowercase()).collect();
        for c in &conns {
            let key = c.provider.to_lowercase();
            if wanted.contains(&key) {
                if disabled_override(&cfg.provider_overrides, &key) {
                    skipped.push(c);
                } else {
                    selected.push(c);
                }
            }
        }
        if selected.is_empty() && skipped.is_empty() {
            return Err(json_error(
                StatusCode::BAD_REQUEST,
                format!(
                    "None of the specified providers are active: {}",
                    input.providers.join(", ")
                ),
            ));
        }
    } else if !enabled.is_empty() {
        let keys: HashSet<String> = enabled
            .iter()
            .map(|o| o.provider_id.to_lowercase())
            .collect();
        selected = conns
            .iter()
            .filter(|c| {
                keys.contains(&c.provider.to_lowercase()) || keys.contains(&c.id.to_lowercase())
            })
            .collect();
        if selected.is_empty() {
            selected = conns.iter().collect();
        }
    } else {
        selected = conns.iter().collect();
    }
    let mut seen = HashSet::new();
    let participants = selected
        .into_iter()
        .filter(|c| {
            seen.insert(if c.provider.is_empty() {
                c.id.clone()
            } else {
                c.provider.clone()
            })
        })
        .map(|c| Participant {
            id: c.id.clone(),
            name: connection_name(c),
            provider: c.provider.clone(),
            default_model: connection_default_model(c),
        })
        .collect();
    let skipped = skipped
        .into_iter()
        .map(|c| ModelResult {
            provider_id: c.id.clone(),
            provider_name: connection_name(c),
            model_id: String::new(),
            status: "skipped",
            content: None,
            error: String::new(),
            duration_ms: 0,
        })
        .collect();
    Ok((participants, skipped))
}

async fn dispatch(
    state: &ApiState,
    p: &Participant,
    overrides: &[Override],
    system_prompt: &str,
    user_content: &str,
    timeout_ms: i64,
    max_tokens: i64,
) -> ModelResult {
    let start = Instant::now();
    let mut result = ModelResult {
        provider_id: p.id.clone(),
        provider_name: p.name.clone(),
        model_id: String::new(),
        status: "error",
        content: None,
        error: String::new(),
        duration_ms: 0,
    };
    let model = resolve_model(p, overrides);
    if model.is_empty() {
        result.error = NO_MODEL_PARTICIPANT.into();
        return result;
    }
    result.model_id = model.clone();
    let payload = json!({
        "model": model,
        "messages": [
            {"role": "system", "content": system_prompt},
            {"role": "user", "content": user_content},
        ],
        "stream": false,
        "max_tokens": max_tokens,
    });
    let request = Request::builder()
        .method("POST")
        .uri("/chat/completions")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(payload.to_string()))
        .expect("static chaos request is valid");
    let call = async {
        let response = busbar_chat::routes()
            .with_state(state.chat.clone())
            .oneshot(request)
            .await
            .expect("infallible chat router");
        let status = response.status();
        let bytes = to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap_or_default();
        (status, bytes)
    };
    let outcome = tokio::time::timeout(Duration::from_millis(timeout_ms as u64), call).await;
    result.duration_ms = start.elapsed().as_millis() as i64;
    let (status, bytes) = match outcome {
        Ok(pair) => pair,
        Err(_) => {
            result.error = format!("timeout ({timeout_ms}ms)");
            return result;
        }
    };
    if status != StatusCode::OK {
        let text = String::from_utf8_lossy(&bytes);
        let clipped: String = text.chars().take(500).collect();
        result.error = format!("API {}: {clipped}", status.as_u16());
        return result;
    }
    let parsed: Value = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(e) => {
            result.error = e.to_string();
            return result;
        }
    };
    let choice = parsed.pointer("/choices/0");
    let mut content = choice
        .and_then(|c| c.pointer("/message/content"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    if content.is_empty() {
        content = choice
            .and_then(|c| c.get("text"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
    }
    if content.is_empty() {
        content = String::from_utf8_lossy(&bytes).into_owned();
    }
    result.status = "success";
    result.content = Some(content);
    result
}

async fn run(State(state): State<ApiState>, request: axum::extract::Request) -> Response {
    let body = match read_body(request).await {
        Ok(body) => body,
        Err(response) => return response,
    };
    let Ok(input) = serde_json::from_slice::<RunInput>(&body) else {
        return json_error(StatusCode::BAD_REQUEST, "Invalid JSON body");
    };
    let bad = |message: String| json_error(StatusCode::BAD_REQUEST, message);
    if input.task.trim().is_empty() {
        return bad("Task is required".into());
    }
    if input.task.len() > MAX_TASK_LEN {
        return bad("task too long".into());
    }
    if input.providers.len() > MAX_PROVIDERS {
        return bad(format!("providers: too many (max {MAX_PROVIDERS})"));
    }
    if !input.mode.is_empty() && input.mode != "parallel" && input.mode != "collaborative" {
        return bad("mode must be parallel or collaborative".into());
    }
    if input.system_prompt.len() > MAX_SYSTEM_PROMPT {
        return bad(format!(
            "systemPrompt too long (max {MAX_SYSTEM_PROMPT} chars)"
        ));
    }
    if input
        .max_tokens
        .is_some_and(|t| !(MAX_TOKENS_RANGE.0..=MAX_TOKENS_RANGE.1).contains(&t))
    {
        return bad(format!(
            "maxTokens must be between {} and {}",
            MAX_TOKENS_RANGE.0, MAX_TOKENS_RANGE.1
        ));
    }
    let cfg = config_from_settings(&state);
    if !cfg.enabled {
        return bad(NOT_ENABLED.into());
    }
    let (participants, skipped) = match select_participants(&state, &input, &cfg) {
        Ok(pair) => pair,
        Err(response) => return response,
    };
    let has_model = participants
        .iter()
        .any(|p| !resolve_model(p, &cfg.provider_overrides).is_empty());
    if !has_model && skipped.is_empty() {
        return bad(NO_MODEL_RUN.into());
    }
    let mode = if input.mode.is_empty() {
        cfg.default_mode.clone()
    } else {
        input.mode.clone()
    };
    let max_tokens = input
        .max_tokens
        .filter(|t| *t != 0)
        .unwrap_or(cfg.max_tokens);
    let mut system_prompt = if input.system_prompt.is_empty() {
        cfg.system_prompt.clone()
    } else {
        input.system_prompt.clone()
    };
    if system_prompt.is_empty() {
        system_prompt = if mode == "collaborative" {
            COLLABORATIVE_SYSTEM_PROMPT
        } else {
            DEFAULT_SYSTEM_PROMPT
        }
        .into();
    }
    let started_at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let mut results = skipped.clone();
    if mode == "collaborative" {
        let mut context = input.task.clone();
        for p in &participants {
            let result = dispatch(
                &state,
                p,
                &cfg.provider_overrides,
                &system_prompt,
                &context,
                cfg.timeout_ms,
                max_tokens,
            )
            .await;
            if result.status == "success"
                && let Some(content) = result.content.as_deref().filter(|c| !c.is_empty())
            {
                context = format!(
                    "Task: {}\n\nPrevious model's output:\n{content}\n\n---\n\nPlease refine, extend, critique, or provide an alternative perspective on the above.",
                    input.task
                );
            }
            results.push(result);
        }
    } else {
        let gate = std::sync::Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENCY));
        let runs = participants.iter().map(|p| {
            let gate = gate.clone();
            let (state, system_prompt, overrides, task) =
                (&state, &system_prompt, &cfg.provider_overrides, &input.task);
            async move {
                let _permit = gate.acquire().await;
                dispatch(
                    state,
                    p,
                    overrides,
                    system_prompt,
                    task,
                    cfg.timeout_ms,
                    max_tokens,
                )
                .await
            }
        });
        let mut parallel = futures::future::join_all(runs).await;
        parallel.sort_by_key(|r| (r.status != "success", r.duration_ms));
        results.extend(parallel);
    }
    let mut response = json!({
        "task": input.task,
        "mode": mode,
        "startedAt": started_at,
        "totalProviders": participants.len() + skipped.len(),
        "totalResults": results.len(),
        "models": results,
    });
    if mode == "collaborative" {
        let contents: Vec<&str> = results
            .iter()
            .filter(|r| r.status == "success")
            .filter_map(|r| r.content.as_deref())
            .collect();
        if !contents.is_empty() {
            response["summary"] = json!(contents.join("\n\n---\n\n"));
        }
    }
    (StatusCode::OK, Json(response)).into_response()
}
