//! Which wire provider serves a requested Zed model, and the account catalogue that answers it
//! authoritatively (Go `zed_model.go` and the wire-provider helpers of `providers/zed.go`).

use std::collections::HashMap;
use std::sync::{Arc, LazyLock};

use http::{HeaderMap, HeaderValue, Method};
use busbar_core::{Error, Result};
use parking_lot::Mutex;
use serde_json::Value;

use super::auth::{Creds, MODELS_PATH, TokenError, flight, llm_token, now_unix};
use super::net::{Net, read_bounded};

/// Matches upstream's MODEL_CACHE_TTL_MS (one hour).
const CATALOG_TTL_SECS: i64 = 3600;
/// The cache is bounded by entry count: an unbounded map keyed by a credential hash would be a
/// memory leak on a router serving many accounts.
const CATALOG_CACHE_MAX: usize = 128;
const CATALOG_BODY_LIMIT: usize = 4 << 20;

/// The (provider, model) pair Zed's envelope carries: the provider names the nested body's
/// dialect, the model is the id inside it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(super) struct Wire {
    pub provider: String,
    pub model: String,
}

impl Wire {
    fn new(provider: &str, model: &str) -> Self {
        Self {
            provider: provider.to_owned(),
            model: model.to_owned(),
        }
    }
}

struct CatalogEntry {
    by_id: Arc<HashMap<String, String>>,
    expires_at: i64,
}

static CATALOGS: LazyLock<Mutex<HashMap<String, CatalogEntry>>> = LazyLock::new(Default::default);

/// Go `ZedWireProvider`: a model id mapped to the provider name Zed's wire protocol expects.
pub(super) fn wire_provider(model_id: &str) -> &'static str {
    normalize_wire_provider(model_family(model_id))
}

/// A provider family inferred from a model id; only the fallback when the live catalogue cannot
/// say which provider fronts a model.
fn model_family(model_id: &str) -> &'static str {
    let id = model_id.trim().to_ascii_lowercase();
    if id.starts_with("claude") {
        "anthropic"
    } else if id.starts_with("gemini") {
        "google"
    } else if id.starts_with("grok") || id.contains("xai") {
        "x_ai"
    } else if ["gpt", "o1", "o3", "o4"].iter().any(|p| id.starts_with(p)) {
        "open_ai"
    } else {
        ""
    }
}

/// Go `NormalizeZedWireProvider`: a catalogue `provider` value onto the exact wire spelling
/// cloud.zed.dev accepts; an unrecognized value fails the whole completion upstream.
pub(super) fn normalize_wire_provider(value: &str) -> &'static str {
    match value.trim().to_ascii_lowercase().as_str() {
        "anthropic" => "anthropic",
        "openai" | "open_ai" => "open_ai",
        "google" | "gemini" => "google",
        "xai" | "x_ai" | "x-ai" => "x_ai",
        _ => "",
    }
}

/// Removes a provider prefix a client may echo (`zed/claude-…`, `zed:claude-…`).
pub(super) fn strip_model_prefix(model: &str) -> String {
    let id = model.trim();
    ["zed/", "zed:", "zed."]
        .iter()
        .find_map(|prefix| id.strip_prefix(prefix))
        .unwrap_or(id)
        .trim()
        .to_owned()
}

/// Go `resolveZedWireModel`: the account's live catalogue first, the id-prefix inference when the
/// catalogue is unavailable or omits the model.
pub(super) async fn resolve_wire_model(net: &Net, creds: &Creds, requested: &str) -> Wire {
    let id = strip_model_prefix(requested);
    let fallback = Wire::new(wire_provider(&id), &id);
    if id.is_empty() {
        return fallback;
    }
    let key = creds.cache_key(&net.origin);
    let by_id = match cached_catalog(&key) {
        Some(by_id) => by_id,
        None => {
            let turn = flight(&format!("catalog|{key}"));
            let _turn = turn.lock().await;
            match cached_catalog(&key) {
                Some(by_id) => by_id,
                None => match fetch_catalog(net, creds).await {
                    Some(by_id) => store_catalog(key, by_id),
                    None => return fallback,
                },
            }
        }
    };
    match by_id.get(&id) {
        Some(provider) if !provider.is_empty() => Wire::new(provider, &id),
        _ => fallback,
    }
}

fn cached_catalog(key: &str) -> Option<Arc<HashMap<String, String>>> {
    CATALOGS
        .lock()
        .get(key)
        .filter(|entry| now_unix() < entry.expires_at)
        .map(|entry| entry.by_id.clone())
}

fn store_catalog(key: String, by_id: HashMap<String, String>) -> Arc<HashMap<String, String>> {
    let by_id = Arc::new(by_id);
    let mut catalogs = CATALOGS.lock();
    if catalogs.len() >= CATALOG_CACHE_MAX && !catalogs.contains_key(&key) {
        // Cheap bounded eviction: the catalogue is a pure optimization, losing one costs a fetch.
        if let Some(oldest) = catalogs
            .iter()
            .min_by_key(|(_, entry)| entry.expires_at)
            .map(|(key, _)| key.clone())
        {
            catalogs.remove(&oldest);
        }
    }
    catalogs.insert(
        key,
        CatalogEntry {
            by_id: by_id.clone(),
            expires_at: now_unix() + CATALOG_TTL_SECS,
        },
    );
    by_id
}

/// Model id to normalized wire provider, enabled models only. `None` when the catalogue cannot be
/// read or is empty.
async fn fetch_catalog(net: &Net, creds: &Creds) -> Option<HashMap<String, String>> {
    let models = fetch_models(net, creds)
        .await
        .ok()
        .filter(|m| !m.is_empty())?;
    let mut by_id = HashMap::with_capacity(models.len());
    for model in models {
        if model.id.is_empty() || model.is_disabled {
            continue;
        }
        let provider = normalize_wire_provider(&model.provider);
        if !provider.is_empty() {
            by_id.insert(model.id, provider.to_owned());
        }
    }
    Some(by_id)
}

/// One entry of Zed's model catalogue (Go `providers.ZedModel`). Zed states the exact windows,
/// whether thinking can be turned off and which effort levels a model accepts, so the gateway
/// can publish the provider's own numbers instead of re-deriving them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ZedModel {
    pub provider: String,
    pub id: String,
    pub display_name: String,
    pub is_latest: bool,
    pub max_token_count: i64,
    pub max_token_count_in_max_mode: Option<i64>,
    pub max_output_tokens: i64,
    pub supports_tools: bool,
    pub supports_images: bool,
    pub supports_thinking: bool,
    pub supports_disabling_thinking: bool,
    pub supports_parallel_tool_calls: bool,
    pub supports_streaming_tools: bool,
    pub supports_server_side_compaction: bool,
    pub supports_max_mode: bool,
    pub supports_fast_mode: bool,
    pub is_disabled: bool,
    pub effort_levels: Vec<String>,
    pub effort_default: String,
}

impl ZedModel {
    fn from_json(model: &Value) -> Self {
        let text = |key: &str| {
            model
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let flag = |key: &str| model.get(key).and_then(Value::as_bool).unwrap_or(false);
        let count = |key: &str| model.get(key).and_then(Value::as_i64).unwrap_or(0);
        let mut effort_levels = Vec::new();
        let mut effort_default = String::new();
        for level in model
            .get("supported_effort_levels")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let value = level
                .get("value")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if value.is_empty() {
                continue;
            }
            effort_levels.push(value.to_owned());
            if level
                .get("is_default")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                effort_default = value.to_owned();
            }
        }
        Self {
            provider: text("provider"),
            id: text("id"),
            display_name: text("display_name"),
            is_latest: flag("is_latest"),
            max_token_count: count("max_token_count"),
            max_token_count_in_max_mode: model
                .get("max_token_count_in_max_mode")
                .and_then(Value::as_i64),
            max_output_tokens: count("max_output_tokens"),
            supports_tools: flag("supports_tools"),
            supports_images: flag("supports_images"),
            supports_thinking: flag("supports_thinking"),
            supports_disabling_thinking: flag("supports_disabling_thinking"),
            supports_parallel_tool_calls: flag("supports_parallel_tool_calls"),
            supports_streaming_tools: flag("supports_streaming_tools"),
            supports_server_side_compaction: flag("supports_server_side_compaction"),
            supports_max_mode: flag("supports_max_mode"),
            supports_fast_mode: flag("supports_fast_mode"),
            is_disabled: flag("is_disabled"),
            effort_levels,
            effort_default,
        }
    }
}

/// `GET /models` behind the layer-2 token (Go `ZedFetchModels`): the models the account may use.
pub(super) async fn fetch_models(net: &Net, creds: &Creds) -> Result<Vec<ZedModel>> {
    let token = llm_token(net, creds, None)
        .await
        .map_err(|error| match error {
            TokenError::Rejected(rejection) => Error::Transport(format!(
                "zed: llm token rejected with status {}: {}",
                rejection.status,
                String::from_utf8_lossy(&rejection.body).trim()
            )),
            TokenError::Failed(error) => error,
        })?;
    let mut headers = HeaderMap::new();
    headers.insert(
        http::header::AUTHORIZATION,
        HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|_| Error::bad_request("zed: llm token is not a valid header value"))?,
    );
    creds.apply_system_id(&mut headers);
    let response = net.send(Method::GET, MODELS_PATH, headers, None).await?;
    let status = response.status().as_u16();
    let raw = read_bounded(
        response,
        CATALOG_BODY_LIMIT,
        crate::stall::resolve_stall_timeout(),
    )
    .await?;
    if status != 200 {
        return Err(Error::Transport(format!(
            "zed: models rejected with status {status}: {}",
            String::from_utf8_lossy(&raw).trim()
        )));
    }
    let parsed: Value = serde_json::from_slice(&raw)
        .map_err(|error| Error::Transport(format!("zed: parse models response: {error}")))?;
    Ok(parsed
        .get("models")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(ZedModel::from_json)
        .collect())
}
