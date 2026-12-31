use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::get,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

use super::validate_probe::{Headers, probe_do};
use crate::ApiState;

pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route(
            "/api/providers/{id}/models",
            get(connection_models).delete(delete_provider_models),
        )
        .route("/api/providers/{id}/export-keys", get(export_provider_keys))
        .route(
            "/api/providers/{id}/overrides",
            get(provider_overrides).put(save_provider_overrides),
        )
        .route(
            "/api/providers/{id}/models/{model}/caps",
            get(model_caps_override).put(save_model_caps_override),
        )
}


async fn dashboard_privileged(headers: &HeaderMap, auth: &busbar_auth::AuthState) -> bool {
    let cli = headers
        .get(busbar_auth::CLI_TOKEN_HEADER)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| busbar_auth::valid_cli_token(value, &auth.cli_token));
    cli || busbar_auth::current_session(headers.clone(), auth).await
}

fn error(status: StatusCode, message: impl Into<String>) -> axum::response::Response {
    (status, Json(json!({"error":message.into()}))).into_response()
}

/// Go `HandleGetConnectionModels`: reopening the panel, a double click and the free-only press
/// right after a plain import all ask the same question within seconds, so concurrent callers
/// share one upstream call and the answer is replayed for a minute.
pub(super) async fn connection_models(
    State(state): State<ApiState>,
    Path(id): Path<String>,
) -> axum::response::Response {
    let produce = async {
        super::models_catalog_cache::Captured::from_response(
            write_connection_models(State(state.clone()), Path(id.clone()))
                .await
                .into_response(),
        )
        .await
    };
    super::models_catalog_cache::LIVE.serve(&id, produce).await
}

/// Discovery for one connection, uncached; model sync reads the catalogue through this.
///
/// A 401 written here is never the dashboard's own session expiry (the auth gate answers that
/// before this runs): it is an upstream provider rejecting the credential, or a local guard for a
/// credential-less connection. The SPA treats any 401 as a dead session, so it is served as a 502.
pub(super) async fn write_connection_models(
    State(state): State<ApiState>,
    Path(id): Path<String>,
) -> axum::response::Response {
    let mut response = discover_connection_models(state, id).await;
    if response.status() == StatusCode::UNAUTHORIZED {
        *response.status_mut() = StatusCode::BAD_GATEWAY;
    }
    response
}

/// Go `ClassifyUpstreamNetworkError` over a transport error's text: the status to answer with and
/// the wording the operator reads.
fn classify_upstream_network_error(error: &str) -> (StatusCode, String) {
    let lower = error.to_lowercase();
    let (status, text) = if lower.contains("timed out")
        || lower.contains("timeout")
        || lower.contains("deadline exceeded")
    {
        (
            StatusCode::GATEWAY_TIMEOUT,
            "Request timeout - provider node not responding".to_owned(),
        )
    } else if lower.contains("dns") || lower.contains("failed to lookup") || lower.contains("no such host") {
        (
            StatusCode::BAD_GATEWAY,
            "DNS lookup failed - invalid domain or network issue".to_owned(),
        )
    } else if lower.contains("connection refused") || lower.contains("connection reset") {
        (
            StatusCode::BAD_GATEWAY,
            "Connection refused - provider node offline or unreachable".to_owned(),
        )
    } else if lower.contains("certificate") {
        (
            StatusCode::BAD_GATEWAY,
            "SSL certificate verification failed".to_owned(),
        )
    } else {
        (StatusCode::BAD_GATEWAY, error.to_owned())
    };
    (status, text)
}

/// One catalogue probe; a transport failure or a non-200 answer is already the response to send.
async fn catalogue_probe(
    state: &ApiState,
    method: &str,
    url: &str,
    headers: Headers,
    body: Option<Vec<u8>>,
    failure: &str,
) -> Result<Vec<u8>, axum::response::Response> {
    match probe_do(&state.http, method, url, headers, body).await {
        Err(message) => {
            let (status, text) = classify_upstream_network_error(&message);
            Err(error(status, format!("{failure}: {text}")))
        }
        Ok((200, body)) => Ok(body),
        Ok((status, _)) => Err(error(
            StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY),
            format!("failed to fetch models: {status}"),
        )),
    }
}

/// Go `withModelCapabilities`: the capability block every live picker reads. Feeds spell it their
/// own way, so each entry gets `contextLength`, `isVL`, `isReasoning` and `thinking_levels`
/// resolved from the same tables as `/api/models/caps`; a value the feed already states (non-null)
/// is never overwritten. An entry without an `id`/`slug`/`model` is dropped. Typed rows go through
/// their serde names, and anything that is not an object is dropped.
pub(super) fn with_model_capabilities<T: serde::Serialize>(provider: &str, models: &[T]) -> Vec<Value> {
    models
        .iter()
        .filter_map(|model| {
            let Value::Object(mut item) = serde_json::to_value(model).ok()? else {
                return None;
            };
            let id = ["id", "slug", "model"]
                .into_iter()
                .find_map(|key| {
                    item.get(key)
                        .and_then(Value::as_str)
                        .filter(|id| !id.is_empty())
                })?
                .to_owned();
            let caps = busbar_providers::caps::get_capabilities_detail_for_model(provider, &id);
            let levels = busbar_providers::caps::get_thinking_levels(provider, &id);
            let mut set_missing = |key: &str, value: Value| {
                if item.get(key).is_none_or(Value::is_null) {
                    item.insert(key.to_owned(), value);
                }
            };
            set_missing("contextLength", json!(caps.context_window));
            // MiniMax advertises its own output limit per model; other pickers keep their shape.
            if provider == "minimax" && caps.max_output > 0 {
                set_missing("maxOutputTokens", json!(caps.max_output));
            }
            set_missing("isVL", json!(caps.vision));
            set_missing("isReasoning", json!(caps.reasoning));
            if !levels.is_empty() {
                set_missing("thinking_levels", json!(levels));
            }
            Some(Value::Object(item))
        })
        .collect()
}

async fn discover_connection_models(state: ApiState, id: String) -> axum::response::Response {
    let Some(connection) = (match state.repo.get_provider_connection_by_id(&id) {
        Ok(value) => value,
        Err(err) => return error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    }) else {
        return error(StatusCode::NOT_FOUND, "connection not found");
    };
    let data: Value = serde_json::from_str(&connection.data).unwrap_or(Value::Null);
    let psd = data.get("providerSpecificData").and_then(Value::as_object);
    let token = data
        .get("accessToken")
        .or_else(|| data.get("apiKey"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let provider = busbar_providers::registry::resolve_alias(&connection.provider);
    if matches!(provider, "antigravity" | "gemini-cli") {
        return gemini_connection_models(&state, &connection, &data, provider).await;
    }
    if provider == "cline" || provider == "clinepass" {
        return cline_connection_models(&state, &connection, &data, provider).await;
    }
    if matches!(provider, "codebuddy-cn" | "codebuddy-intl") {
        return codebuddy_models(&state, &connection, provider);
    }
    if provider == "github" {
        return copilot_connection_models(&state, &connection, &data).await;
    }
    if provider == "minimax" {
        return minimax_connection_models(&state, &connection, token).await;
    }
    if matches!(provider, "qoder" | "qoder-cn" | "qoder-team") {
        return qoder_connection_models(&state, &connection, &data).await;
    }
    if provider == "workbuddy" {
        return match super::workbuddy_catalog::fetch(&state, &connection).await {
            Ok(payload) => Json(payload).into_response(),
            Err((status, message)) => error(status, message),
        };
    }
    if provider == "zed" {
        return zed_connection_models(&state, &connection, &data).await;
    }
    if matches!(provider, "bedrock" | "bedrock-xai") {
        return bedrock_connection_models(&connection, &data, provider).await;
    }
    let node = match state.repo.get_provider_node_by_id(provider) {
        Ok(value) => value,
        Err(err) => return error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    };
    // Go `HandleGetConnectionModels`: a compatible node is recognised by its provider-id prefix.
    let node_type = node
        .as_ref()
        .and_then(|node| node.r#type.as_deref())
        .filter(|kind| !kind.is_empty())
        .unwrap_or(if connection.provider.starts_with("openai-compatible-") {
            "openai-compatible"
        } else if connection.provider.starts_with("anthropic-compatible-") {
            "anthropic-compatible"
        } else {
            ""
        });
    let base = psd
        .and_then(|data| data.get("baseUrl"))
        .and_then(Value::as_str)
        .or_else(|| {
            node.as_ref()
                .and_then(|node| node.data.get("baseUrl"))
                .and_then(Value::as_str)
        })
        .unwrap_or_default()
        .trim_end_matches('/');
    let (url, auth) = if matches!(node_type, "openai-compatible" | "anthropic-compatible") {
        let url = if node_type == "anthropic-compatible" {
            format!("{}/models", base.trim_end_matches("/messages"))
        } else {
            super::vendor_validate::compatible_node_models_url(base)
        };
        (
            url,
            if node_type == "anthropic-compatible" {
                "anthropic"
            } else {
                "bearer"
            },
        )
    } else if let Some(url) = psd
        .and_then(|data| data.get("modelsUrl"))
        .and_then(Value::as_str)
    {
        (
            url.to_owned(),
            if provider == "anthropic" {
                "anthropic"
            } else {
                "bearer"
            },
        )
    } else if provider == "claude" {
        (
            "https://api.anthropic.com/v1/models?limit=1000".into(),
            "claude-oauth",
        )
    } else if provider == "anthropic" {
        ("https://api.anthropic.com/v1/models".into(), "anthropic")
    } else if let Some(url) = live_models_url(provider) {
        (
            url.to_owned(),
            if provider == "muse" { "muse" } else { "bearer" },
        )
    } else {
        return error(
            StatusCode::BAD_REQUEST,
            format!(
                "provider {} does not support models listing",
                connection.provider
            ),
        );
    };
    if token.is_empty() {
        return error(
            StatusCode::UNAUTHORIZED,
            if provider == "claude" {
                "no valid token found"
            } else {
                "no API key configured"
            },
        );
    }
    let mut headers = Headers::new();
    if let Some(extra) = psd
        .and_then(|psd| psd.get("headers"))
        .and_then(Value::as_object)
    {
        for (name, value) in extra {
            if let Some(value) = value.as_str() {
                headers.insert(name.clone(), value.to_owned());
            }
        }
    }
    let bearer = format!("Bearer {token}");
    match auth {
        "anthropic" => {
            headers.insert("x-api-key".into(), token.to_owned());
            headers.insert("Authorization".into(), bearer);
            headers.insert("anthropic-version".into(), "2023-06-01".into());
        }
        "claude-oauth" => {
            headers.insert("Authorization".into(), bearer);
            headers.insert("Anthropic-Version".into(), "2023-06-01".into());
            headers.insert("Anthropic-Beta".into(), "oauth-2025-04-20".into());
        }
        _ if provider == "agentastic" => {
            headers.insert("Authorization".into(), bearer);
            headers.insert("originator".into(), busbar_providers::agentastic::ORIGINATOR.into());
            headers.insert("User-Agent".into(), busbar_providers::agentastic::USER_AGENT.into());
        }
        _ if provider == "free-pi" => {
            headers.insert("Authorization".into(), bearer);
            headers.insert("x-freepi-cost-exp".into(), "1".into());
            headers.insert("User-Agent".into(), busbar_providers::free_pi::USER_AGENT.into());
        }
        "muse" => {
            headers.insert("Authorization".into(), bearer);
            headers.insert("x-api-version".into(), "1.0.0".into());
        }
        _ => {
            headers.insert("Authorization".into(), bearer);
        }
    }
    let body = match catalogue_probe(&state, "GET", &url, headers, None, "failed to fetch models").await {
        Ok(body) => body,
        Err(response) => return response,
    };
    let Ok(value) = serde_json::from_slice::<Value>(&body) else {
        return error(StatusCode::BAD_GATEWAY, "invalid JSON from provider");
    };
    let feed = |key: &str| {
        value
            .get(key)
            .and_then(Value::as_array)
            .filter(|items| !items.is_empty())
            .cloned()
    };
    let mut models = feed("data").or_else(|| feed("models")).unwrap_or_default();
    // Go `connections_models.go`: Nous's catalogue is filtered to text models and answered under
    // routed `nous/` selectors.
    if provider == "nous" {
        let routed = busbar_providers::nous::normalize_routed_nous_models(&Value::Array(models));
        return Json(json!({"provider":connection.provider,"connectionId":connection.id,"models":routed})).into_response();
    }
    // A compatible node's own catalogue is served as it came.
    if matches!(node_type, "openai-compatible" | "anthropic-compatible") {
        return Json(json!({"provider":connection.provider,"connectionId":connection.id,"models":models})).into_response();
    }
    if provider == "claude" || provider == "anthropic" {
        for model in &mut models {
            let Some(object) = model.as_object_mut() else {
                continue;
            };
            let Some(model_id) = object.get("id").and_then(Value::as_str).map(str::to_owned) else {
                continue;
            };
            let name = object
                .get("display_name")
                .and_then(Value::as_str)
                .filter(|name| !name.is_empty())
                .map_or(model_id, str::to_owned);
            object.insert("name".into(), json!(name));
        }
    }
    if provider == "free-pi" {
        // The catalogue names carry a usage tag ("Gemini 4 Argon · premium").
        for model in &mut models {
            if let Some(Value::String(name)) = model.get_mut("name")
                && let Some(cut) = name.find(" · ")
            {
                name.truncate(cut);
            }
        }
    }
    let models = with_model_capabilities(provider, &models);
    Json(json!({"provider":connection.provider,"connectionId":connection.id,"models":models})).into_response()
}

/// Refresh Models on a Bedrock connection: the inference profiles the account can invoke now.
async fn bedrock_connection_models(
    connection: &busbar_db::repo::ProviderConnection,
    data: &Value,
    provider: &str,
) -> axum::response::Response {
    let api_key = data.get("apiKey").and_then(Value::as_str).unwrap_or_default();
    let empty = serde_json::Map::new();
    let psd = data
        .get("providerSpecificData")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    match busbar_executor::list_inference_profiles(provider, api_key, psd, "").await {
        Ok(profiles) => {
            let models: Vec<Value> = profiles
                .into_iter()
                .map(|(id, name)| json!({"id": id, "name": name}))
                .collect();
            let models = with_model_capabilities(provider, &models);
            Json(json!({"provider":connection.provider,"connectionId":connection.id,"models":models}))
                .into_response()
        }
        Err((status, message)) => error(
            StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY),
            message,
        ),
    }
}

#[derive(serde::Deserialize)]
struct GeminiCatalogResponse {
    #[serde(default)]
    models: BTreeMap<String, GeminiCatalogModel>,
}
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct GeminiCatalogModel {
    #[serde(default)]
    display_name: String,
    #[serde(default)]
    supports_images: bool,
    #[serde(default)]
    supports_thinking: bool,
    #[serde(default)]
    is_internal: bool,
}

async fn gemini_connection_models(
    state: &ApiState,
    connection: &busbar_db::repo::ProviderConnection,
    data: &Value,
    provider: &str,
) -> axum::response::Response {
    let token = data
        .get("accessToken")
        .or_else(|| data.get("apiKey"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    if token.is_empty() {
        return error(StatusCode::UNAUTHORIZED, "no valid token found");
    }
    let psd = data.get("providerSpecificData").and_then(Value::as_object);
    let project = psd
        .and_then(|psd| psd.get("projectId"))
        .and_then(Value::as_str)
        .unwrap_or(if provider == "antigravity" {
            "antigravity"
        } else {
            ""
        });
    let endpoint = if provider == "antigravity" {
        "https://daily-cloudcode-pa.googleapis.com/v1internal:fetchAvailableModels"
    } else {
        "https://cloudcode-pa.googleapis.com/v1internal:fetchAvailableModels"
    };
    let body = match catalogue_probe(
        state,
        "POST",
        endpoint,
        gemini_catalog_headers(provider, token),
        Some(json!({"project":project}).to_string().into_bytes()),
        &format!("failed to fetch {provider} models"),
    )
    .await
    {
        Ok(body) => body,
        Err(response) => return response,
    };
    let payload = match serde_json::from_slice::<GeminiCatalogResponse>(&body) {
        Ok(value) => value,
        Err(_) => {
            return error(
                StatusCode::BAD_GATEWAY,
                format!("invalid JSON from {provider} models"),
            );
        }
    };
    let models = gemini_catalog_models(provider, payload);
    Json(json!({"provider":connection.provider,"connectionId":connection.id,"models":models}))
        .into_response()
}

/// Go `HandleConnectionModels` antigravity / gemini-cli branch request: antigravity sends its CLI
/// identity (one User-Agent), gemini-cli the Google client string.
fn gemini_catalog_headers(provider: &str, token: &str) -> Headers {
    let mut headers = Headers::from([
        ("Content-Type".to_owned(), "application/json".to_owned()),
        ("Authorization".to_owned(), format!("Bearer {token}")),
    ]);
    if provider == "antigravity" {
        headers.insert(
            "User-Agent".into(),
            busbar_providers::antigravity_profile::ANTIGRAVITY_CLI_USER_AGENT.into(),
        );
        headers.insert("X-Client-Name".into(), "antigravity".into());
        headers.insert(
            "X-Client-Version".into(),
            busbar_providers::antigravity_profile::ANTIGRAVITY_CLI_VERSION.into(),
        );
    } else {
        headers.insert(
            "User-Agent".into(),
            "google-api-nodejs-client/9.15.1 gemini-cli/0.34.0".into(),
        );
    }
    headers
}

/// The picker rows, sorted by id. Antigravity shares one filter with the quota panel; gemini-cli
/// keeps the old internal/`chat_`/`tab_` check.
fn gemini_catalog_models(provider: &str, payload: GeminiCatalogResponse) -> Vec<Value> {
    let mut models = payload
        .models
        .into_iter()
        .filter(|(id, model)| {
            if provider == "antigravity" {
                busbar_providers::models::is_discoverable_antigravity_model(id)
            } else {
                !model.is_internal && !id.starts_with("chat_") && !id.starts_with("tab_")
            }
        })
        .map(|(id, model)| {
            json!({
                "id":id,"name":if model.display_name.is_empty(){id.clone()}else{model.display_name},
                "capabilities":{"vision":model.supports_images,"reasoning":model.supports_thinking}
            })
        })
        .collect::<Vec<_>>();
    models.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
    models
}

#[cfg(test)]
mod gemini_catalog_tests {
    use super::*;

    // go: internal/handlers/dashboard/connections_models.go::HandleConnectionModels (antigravity)
    #[test]
    fn antigravity_picker_filters_sorts_and_reads_camel_case_fields() {
        let payload: GeminiCatalogResponse = serde_json::from_str(
            r#"{"models":{
                "gemini-3-pro":{"displayName":"Gemini 3 Pro","supportsImages":true,"supportsThinking":true},
                "claude-sonnet-4-5":{"supportsImages":false},
                "chat_20706":{},
                "gemini-3-pro-image-preview":{},
                "tab_flash_lite_preview":{}
            }}"#,
        )
        .expect("catalog payload");
        let models = gemini_catalog_models("antigravity", payload);
        let ids: Vec<_> = models.iter().filter_map(|m| m["id"].as_str()).collect();
        assert_eq!(ids, ["claude-sonnet-4-5", "gemini-3-pro"]);
        assert_eq!(models[0]["name"], "claude-sonnet-4-5");
        assert_eq!(models[1]["name"], "Gemini 3 Pro");
        assert_eq!(models[1]["capabilities"], json!({"vision":true,"reasoning":true}));
    }

    #[test]
    fn gemini_cli_picker_drops_internal_models_by_flag() {
        let payload: GeminiCatalogResponse = serde_json::from_str(
            r#"{"models":{"gemini-2.5-pro":{},"hidden":{"isInternal":true},"chat_1":{}}}"#,
        )
        .expect("catalog payload");
        let ids: Vec<_> = gemini_catalog_models("gemini-cli", payload)
            .iter()
            .filter_map(|m| m["id"].as_str().map(str::to_owned))
            .collect();
        assert_eq!(ids, ["gemini-2.5-pro"]);
    }

    #[test]
    fn antigravity_request_carries_one_cli_identity() {
        let headers = gemini_catalog_headers("antigravity", "tok");
        let agents: Vec<_> = headers
            .iter()
            .filter(|(name, _)| name.eq_ignore_ascii_case("user-agent"))
            .collect();
        assert_eq!(agents.len(), 1, "{agents:?}");
        assert_eq!(
            agents[0].1,
            busbar_providers::antigravity_profile::ANTIGRAVITY_CLI_USER_AGENT
        );
        assert_eq!(headers["X-Client-Name"], "antigravity");
    }
}

#[derive(serde::Deserialize)]
struct ZedCatalogResponse {
    #[serde(default)]
    models: Vec<ZedCatalogEntry>,
}
#[derive(serde::Deserialize)]
struct ZedCatalogEntry {
    provider: Option<String>,
    id: String,
    #[serde(default)]
    display_name: String,
    #[serde(default)]
    is_latest: bool,
    #[serde(default)]
    max_token_count: u64,
    #[serde(default)]
    max_output_tokens: u64,
    #[serde(default)]
    supports_tools: bool,
    #[serde(default)]
    supports_images: bool,
    #[serde(default)]
    supports_thinking: bool,
    #[serde(default)]
    supports_disabling_thinking: bool,
    #[serde(default)]
    supports_parallel_tool_calls: bool,
    #[serde(default)]
    supports_streaming_tools: bool,
    #[serde(default)]
    supports_max_mode: bool,
    #[serde(default)]
    supports_fast_mode: bool,
    #[serde(default)]
    is_disabled: bool,
    #[serde(default)]
    supported_effort_levels: Vec<ZedEffortLevel>,
}
#[derive(serde::Deserialize, serde::Serialize)]
struct ZedEffortLevel {
    name: String,
    value: String,
    #[serde(default)]
    is_default: bool,
}

pub(super) fn copilot_entry_is_routable(item: &CopilotEntry) -> bool {
    let id = item
        .id
        .as_deref()
        .or(item.model.as_deref())
        .unwrap_or_default()
        .trim();
    if id.is_empty() {
        return false;
    }
    if item
        .policy
        .as_ref()
        .and_then(|policy| policy.state.as_deref())
        .is_some_and(|state| {
            !state.trim().is_empty() && !state.trim().eq_ignore_ascii_case("enabled")
        })
    {
        return false;
    }
    let kind = item
        .capabilities
        .as_ref()
        .and_then(|capabilities| capabilities.r#type.as_deref())
        .unwrap_or_default()
        .trim();
    if !kind.is_empty() {
        return kind.eq_ignore_ascii_case("chat");
    }
    item.supported_endpoints.as_ref().is_some_and(|endpoints| {
        endpoints
            .iter()
            .any(|endpoint| endpoint.endpoint.to_lowercase().contains("chat"))
    })
}

pub(super) fn parse_copilot_catalog(raw: &[u8]) -> Vec<CopilotEntry> {
    #[derive(serde::Deserialize)]
    #[serde(untagged)]
    enum Catalog {
        Wrapped(CopilotResponse),
        Bare(Vec<CopilotEntry>),
    }
    let entries = match serde_json::from_slice::<Catalog>(raw) {
        Ok(Catalog::Wrapped(response)) => response.data.or(response.models).unwrap_or_default(),
        Ok(Catalog::Bare(entries)) => entries,
        Err(_) => return Vec::new(),
    };
    let mut models = entries
        .into_iter()
        .filter(copilot_entry_is_routable)
        .collect::<Vec<_>>();
    models.sort_by_cached_key(|item| {
        item.id
            .as_deref()
            .or(item.model.as_deref())
            .unwrap_or_default()
            .trim()
            .to_owned()
    });
    models
}

pub(super) fn copilot_token_from_data(data: &Value) -> Option<&str> {
    [
        data.pointer("/providerSpecificData/copilotToken"),
        data.get("accessToken"),
        data.get("apiKey"),
    ]
    .into_iter()
    .flatten()
    .filter_map(Value::as_str)
    .map(str::trim)
    .find(|token| !token.is_empty())
}

#[derive(serde::Deserialize)]
pub(super) struct CopilotResponse {
    pub(super) data: Option<Vec<CopilotEntry>>,
    pub(super) models: Option<Vec<CopilotEntry>>,
}
#[derive(serde::Deserialize)]
pub(super) struct CopilotEntry {
    pub(super) id: Option<String>,
    pub(super) model: Option<String>,
    pub(super) name: Option<String>,
    pub(super) capabilities: Option<CopilotCapabilities>,
    pub(super) supported_endpoints: Option<Vec<CopilotEndpoint>>,
    pub(super) policy: Option<CopilotPolicy>,
}

#[derive(serde::Deserialize)]
pub(super) struct CopilotEndpoint {
    pub(super) endpoint: String,
}
#[derive(serde::Deserialize)]
pub(super) struct CopilotCapabilities {
    pub(super) r#type: Option<String>,
    pub(super) family: Option<String>,
}
#[derive(serde::Deserialize)]
pub(super) struct CopilotPolicy {
    pub(super) state: Option<String>,
}

async fn copilot_connection_models(
    state: &ApiState,
    connection: &busbar_db::repo::ProviderConnection,
    data: &Value,
) -> axum::response::Response {
    let Some(token) = copilot_token_from_data(data).filter(|token| !token.is_empty()) else {
        return error(
            StatusCode::UNAUTHORIZED,
            "failed to fetch Copilot models: no Copilot credential found",
        );
    };
    let response = match state
        .http
        .get("https://api.githubcopilot.com/models")
        .bearer_auth(token)
        .header("User-Agent", "Busbar")
        .header("Accept", "application/vnd.github+json")
        .timeout(std::time::Duration::from_secs(15))
        .send()
        .await
    {
        Ok(response) => response,
        Err(err) => {
            return error(
                StatusCode::BAD_GATEWAY,
                format!("failed to fetch Copilot models: {err}"),
            );
        }
    };
    if !response.status().is_success() {
        return error(
            response.status(),
            format!(
                "failed to fetch Copilot models: upstream status {}",
                response.status().as_u16()
            ),
        );
    }
    let body = match response.bytes().await {
        Ok(body) => body,
        Err(err) => {
            return error(
                StatusCode::BAD_GATEWAY,
                format!("failed to fetch Copilot models: {err}"),
            );
        }
    };
    let models = parse_copilot_catalog(&body).into_iter().filter_map(|item| {
        let id = item.id.or(item.model)?;
        let id = id.trim();
        if id.is_empty() { return None; }
        let name = item.name.filter(|name| !name.trim().is_empty()).unwrap_or_else(|| id.to_owned());
        let caps = busbar_providers::caps::get_capabilities_detail_for_model("github", id);
        let family = item.capabilities.as_ref().and_then(|c| c.family.as_deref()).is_some_and(|f| !f.is_empty());
        Some(json!({"id":id,"name":name,"contextLength":caps.context_window,"isVL":caps.vision,"isReasoning":family || caps.reasoning}))
    }).collect::<Vec<_>>();
    Json(json!({"provider":connection.provider,"connectionId":connection.id,"models":models}))
        .into_response()
}

#[derive(serde::Deserialize)]
pub(super) struct QoderFeed {
    pub(super) chat: Vec<QoderEntry>,
}
#[derive(serde::Deserialize)]
pub(super) struct QoderEntry {
    pub key: String,
    #[serde(default)]
    pub display_name: String,
    pub max_input_tokens: Option<Value>,
    pub max_output_tokens: Option<Value>,
    #[serde(default)]
    pub is_vl: bool,
    #[serde(default)]
    pub is_reasoning: bool,
    #[serde(default)]
    pub is_free: bool,
    pub enable: Option<bool>,
    #[serde(default)]
    pub description: String,
}

fn qoder_model_item(entry: &QoderEntry, id: &str) -> Value {
    let name = if entry.display_name.is_empty() { &entry.key } else { &entry.display_name };
    let mut item = json!({
        "id": id,
        "name": name,
        "contextLength": qoder_number(entry.max_input_tokens.as_ref(), 131_072),
        "isVL": entry.is_vl,
        "isReasoning": entry.is_reasoning,
        "maxOutputTokens": qoder_number(entry.max_output_tokens.as_ref(), 0),
        "description": entry.description,
        "isFree": entry.is_free,
    });
    if entry.enable == Some(false) {
        item["hidden"] = json!(true);
    }
    item
}

pub fn qoder_models(entries: Vec<QoderEntry>) -> Vec<Value> {
    let mut used = entries.iter().filter(|entry| !entry.key.is_empty()).map(|entry| entry.key.clone()).collect::<std::collections::HashSet<_>>();
    let mut output = entries.iter().filter(|entry| !entry.key.is_empty()).map(|entry| qoder_model_item(entry, &entry.key)).collect::<Vec<_>>();
    let mut aliases = entries.iter().filter(|entry| !entry.key.is_empty()).collect::<Vec<_>>();
    aliases.sort_by(|left, right| left.key.cmp(&right.key));
    for entry in aliases {
        let id = busbar_executor::qoder_advertised_id(&entry.display_name, &entry.key);
        if !id.is_empty() && used.insert(id.clone()) {
            output.push(qoder_model_item(entry, &id));
        }
    }
    output
}

fn qoder_number(value: Option<&Value>, default: u64) -> u64 {
    value
        .and_then(|value| {
            value
                .as_u64()
                .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
        })
        .unwrap_or(default)
}

async fn qoder_connection_models(
    state: &ApiState,
    connection: &busbar_db::repo::ProviderConnection,
    data: &Value,
) -> axum::response::Response {
    let psd = data.get("providerSpecificData");
    let token = data
        .get("apiKey")
        .or_else(|| data.get("accessToken"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    if token.is_empty() {
        return error(
            StatusCode::UNAUTHORIZED,
            "failed to fetch Qoder models: Qoder credential is empty",
        );
    }
    let user_id = psd
        .and_then(|psd| {
            psd.get("userId")
                .or_else(|| psd.get("user_id"))
                .or_else(|| psd.get("id"))
        })
        .and_then(Value::as_str)
        .unwrap_or_default();
    if user_id.is_empty() {
        return error(
            StatusCode::BAD_GATEWAY,
            "failed to fetch Qoder models: Qoder user id is missing — re-authorize this connection",
        );
    }
    let host = if connection.provider == "qoder" {
        "https://api3.qoder.sh"
    } else {
        "https://gateway.qoder.com.cn"
    };
    let mut request = state
        .http
        .get(format!("{host}/algo/api/v2/model/list"))
        .bearer_auth(token)
        .header("Accept", "application/json")
        .header("Accept-Encoding", "identity")
        .header("x-user-id", user_id)
        .timeout(std::time::Duration::from_secs(15));
    if let Some(machine_id) = psd
        .and_then(|psd| psd.get("machineId").or_else(|| psd.get("machine_id")))
        .and_then(Value::as_str)
    {
        request = request.header("x-machine-id", machine_id);
    }
    let response = match request.send().await {
        Ok(response) => response,
        Err(err) => {
            return error(
                StatusCode::BAD_GATEWAY,
                format!("failed to fetch Qoder models: {err}"),
            );
        }
    };
    if !response.status().is_success() {
        return error(
            StatusCode::BAD_GATEWAY,
            format!(
                "failed to fetch Qoder models: Qoder model list returned {}",
                response.status().as_u16()
            ),
        );
    }
    let feed = match response.json::<QoderFeed>().await {
        Ok(feed) => feed,
        Err(_) => {
            return error(
                StatusCode::BAD_GATEWAY,
                "failed to fetch Qoder models: Qoder model list was not JSON",
            );
        }
    };
    let models = qoder_models(feed.chat);
    Json(json!({"provider":connection.provider,"connectionId":connection.id,"models":models}))
        .into_response()
}

#[derive(serde::Deserialize)]
struct MiniMaxFeed {
    #[serde(default)]
    data: Vec<MiniMaxModel>,
}
#[derive(serde::Deserialize)]
struct MiniMaxModel {
    #[serde(default)]
    id: String,
    #[serde(default)]
    display_name: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    context_length: u64,
    #[serde(default)]
    max_output_tokens: u64,
}

/// MiniMax live-discovery endpoints (upstream `open-sse/services/minimaxModels.js`).
const MINIMAX_OPENAI_URL: &str = "https://api.minimax.io/v1/models";
const MINIMAX_ANTHROPIC_URL: &str = "https://api.minimax.io/anthropic/v1/models";

/// One MiniMax feed as id/name rows. Any failure (transport, non-200, malformed body, no rows)
/// yields `None` so the other feed, or the static fallback, decides.
async fn minimax_feed_items(state: &ApiState, url: &str, headers: Headers) -> Option<Vec<Value>> {
    let (200, body) = probe_do(&state.http, "GET", url, headers, None).await.ok()? else {
        return None;
    };
    let feed: MiniMaxFeed = serde_json::from_slice(&body).ok()?;
    let items: Vec<Value> = feed
        .data
        .into_iter()
        .filter(|model| !model.id.trim().is_empty())
        .map(|model| {
            let name = [&model.display_name, &model.name, &model.id]
                .into_iter()
                .find(|name| !name.is_empty())
                .cloned()
                .unwrap_or_default();
            let mut item = json!({"id":model.id,"name":name});
            if model.context_length > 0 {
                item["contextLength"] = json!(model.context_length);
            }
            if model.max_output_tokens > 0 {
                item["maxOutputTokens"] = json!(model.max_output_tokens);
            }
            item
        })
        .collect();
    (!items.is_empty()).then_some(items)
}

async fn minimax_connection_models(
    state: &ApiState,
    connection: &busbar_db::repo::ProviderConnection,
    token: &str,
) -> axum::response::Response {
    if token.is_empty() {
        return error(StatusCode::UNAUTHORIZED, "no API key configured");
    }
    // Both authenticated feeds are probed, merged by id (a feed's display name wins) and layered
    // over the static registry, so non-chat entries (TTS/image) survive. Both feeds failing yields
    // the static list plus a warning.
    let (openai, anthropic) = tokio::join!(
        minimax_feed_items(
            state,
            MINIMAX_OPENAI_URL,
            Headers::from([("Authorization".to_owned(), format!("Bearer {token}"))]),
        ),
        minimax_feed_items(
            state,
            MINIMAX_ANTHROPIC_URL,
            Headers::from([
                ("x-api-key".to_owned(), token.to_owned()),
                ("anthropic-version".to_owned(), "2023-06-01".to_owned()),
            ]),
        ),
    );
    let static_ids: Vec<String> = busbar_providers::models::provider_models_for("minimax")
        .unwrap_or_default()
        .iter()
        .map(|id| id.to_string())
        .collect();
    let mut payload = json!({"provider":connection.provider,"connectionId":connection.id});
    if openai.is_none() && anthropic.is_none() {
        let items: Vec<Value> = static_ids.iter().map(|id| json!({"id":id,"name":id})).collect();
        payload["models"] = json!(with_model_capabilities("minimax", &items));
        payload["warning"] = json!("MiniMax returned no live models; falling back to static catalog.");
        return Json(payload).into_response();
    }
    let live: Vec<Value> = openai
        .into_iter()
        .flatten()
        .chain(anthropic.into_iter().flatten())
        .collect();
    let id_of = |item: &Value| item["id"].as_str().unwrap_or_default().to_owned();
    let mut by_id = BTreeMap::<String, Value>::new();
    for item in &live {
        let id = id_of(item);
        match by_id.get_mut(&id) {
            Some(existing) => {
                if let Some(name) = item["name"].as_str().filter(|name| !name.is_empty() && *name != id) {
                    existing["name"] = json!(name);
                }
            }
            None => {
                by_id.insert(id, item.clone());
            }
        }
    }
    // A live row for a statically known id replaces the placeholder; ids only the static
    // catalogue knows stay untouched.
    let mut items: Vec<Value> = static_ids
        .iter()
        .map(|id| by_id.remove(id).unwrap_or_else(|| json!({"id":id,"name":id})))
        .collect();
    let mut seen: std::collections::HashSet<String> = static_ids.into_iter().collect();
    for item in &live {
        let id = id_of(item);
        if seen.insert(id.clone())
            && let Some(row) = by_id.get(&id)
        {
            items.push(row.clone());
        }
    }
    payload["models"] = json!(with_model_capabilities("minimax", &items));
    Json(payload).into_response()
}

async fn zed_connection_models(
    state: &ApiState,
    connection: &busbar_db::repo::ProviderConnection,
    data: &Value,
) -> axum::response::Response {
    let psd = data.get("providerSpecificData").and_then(Value::as_object);
    let token = data
        .get("accessToken")
        .or_else(|| data.get("apiKey"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    if token.is_empty() {
        return error(StatusCode::UNAUTHORIZED, "no valid token found");
    }
    let user_id = psd
        .and_then(|psd| psd.get("userId"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    if user_id.is_empty() {
        return error(
            StatusCode::BAD_GATEWAY,
            "failed to fetch Zed models: zed user id is missing — re-authorize this connection",
        );
    }
    let base = psd
        .and_then(|psd| psd.get("zedBaseUrl"))
        .and_then(Value::as_str)
        .unwrap_or("https://cloud.zed.dev")
        .trim_end_matches('/');
    let system_id = psd
        .and_then(|psd| psd.get("systemId"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let auth = format!("{user_id} {}", token.trim());
    let mut exchange = state.http.post(format!("{base}/client/llm_tokens")).header("Authorization", &auth).header("Content-Type", "application/json").timeout(std::time::Duration::from_secs(30)).json(&json!({"organization_id":psd.and_then(|psd| psd.get("organizationId")).and_then(Value::as_str).unwrap_or_default()}));
    if !system_id.is_empty() {
        exchange = exchange.header("x-zed-system-id", system_id);
    }
    let response = match exchange.send().await {
        Ok(response) => response,
        Err(err) => {
            return error(
                StatusCode::BAD_GATEWAY,
                format!("failed to fetch Zed models: {err}"),
            );
        }
    };
    if !response.status().is_success() {
        return error(
            StatusCode::BAD_GATEWAY,
            format!(
                "failed to fetch Zed models: zed: llm token rejected with status {}",
                response.status().as_u16()
            ),
        );
    }
    let token = match response.json::<Value>().await {
        Ok(value) => value
            .get("token")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        Err(err) => {
            return error(
                StatusCode::BAD_GATEWAY,
                format!("failed to fetch Zed models: {err}"),
            );
        }
    };
    if token.is_empty() {
        return error(
            StatusCode::BAD_GATEWAY,
            "failed to fetch Zed models: zed: llm token response carried no token",
        );
    }
    let mut request = state
        .http
        .get(format!("{base}/models"))
        .bearer_auth(token)
        .timeout(std::time::Duration::from_secs(30));
    if !system_id.is_empty() {
        request = request.header("x-zed-system-id", system_id);
    }
    let response = match request.send().await {
        Ok(response) => response,
        Err(err) => {
            return error(
                StatusCode::BAD_GATEWAY,
                format!("failed to fetch Zed models: {err}"),
            );
        }
    };
    if !response.status().is_success() {
        return error(
            StatusCode::BAD_GATEWAY,
            format!(
                "failed to fetch Zed models: zed: models request returned {}",
                response.status().as_u16()
            ),
        );
    }
    let catalog = match response.json::<ZedCatalogResponse>().await {
        Ok(value) => value,
        Err(err) => {
            return error(
                StatusCode::BAD_GATEWAY,
                format!("failed to fetch Zed models: {err}"),
            );
        }
    };
    let models = catalog.models.into_iter().filter(|model| !model.is_disabled && !model.id.is_empty()).map(|model| {
        let display_name = if model.display_name.is_empty() { model.id.clone() } else { model.display_name.clone() };
        let mut item = json!({
        "id":model.id,"name":display_name,
        "contextLength":model.max_token_count,"maxOutputTokens":model.max_output_tokens,"isVL":model.supports_images,
        "isReasoning":model.supports_thinking,"description":model.provider,"provider":model.provider,
        "supportsTools":model.supports_tools,"thinkingCanDisable":model.supports_disabling_thinking,
        "thinkingLevels":model.supported_effort_levels.iter().map(|level| level.value.clone()).collect::<Vec<_>>(),
        "thinkingDefault":model.supported_effort_levels.iter().find(|level| level.is_default).map(|level| level.value.clone()),
        "parallelToolCalls":model.supports_parallel_tool_calls,"streamingTools":model.supports_streaming_tools,
        "maxMode":model.supports_max_mode,"fastMode":model.supports_fast_mode,"isLatest":model.is_latest
        });
        if let Some(description) = &model.provider { item["description"] = json!(description); item["provider"] = json!(description); }
        if let Some(default) = model.supported_effort_levels.iter().find(|level| level.is_default) { item["thinkingDefault"] = json!(default.value); }
        item
    }).collect::<Vec<_>>();
    Json(json!({"provider":connection.provider,"connectionId":connection.id,"models":models}))
        .into_response()
}

fn codebuddy_models(
    state: &ApiState,
    connection: &busbar_db::repo::ProviderConnection,
    provider: &str,
) -> axum::response::Response {
    let Some(catalog) = busbar_providers::models::provider_models_for(provider) else {
        return Json(json!({"provider":connection.provider,"connectionId":connection.id,"models":[],"warning":"CodeBuddy exposes no /models endpoint — using the built-in catalogue."})).into_response();
    };
    let models = catalog.iter().filter(|id| is_discoverable_codebuddy_model(id)).map(|id| {
        let caps = busbar_providers::caps::get_capabilities_detail_for_model(provider, id);
        json!({"id":id,"name":id,"contextLength":caps.context_window,"isVL":caps.vision,"isReasoning":caps.reasoning,"thinking_levels":busbar_providers::caps::get_thinking_levels(provider,id)})
    }).collect::<Vec<_>>();
    let _ = state;
    Json(json!({"provider":connection.provider,"connectionId":connection.id,"models":models,"warning":"CodeBuddy exposes no /models endpoint — using the built-in catalogue."})).into_response()
}

#[derive(serde::Deserialize)]
struct ClineFreeTierFeed {
    free: Vec<Value>,
}

async fn cline_free_tier_feed(state: &ApiState) -> Option<Vec<Value>> {
    state.http.get("https://api.cline.bot/api/v1/ai/cline/recommended-models")
        .header("Accept", "application/json")
        .timeout(std::time::Duration::from_secs(15))
        .send().await.ok()?
        .error_for_status().ok()?
        .json::<ClineFreeTierFeed>().await.ok()
        .map(|feed| feed.free)
}

#[derive(serde::Deserialize)]
struct ClineFeed {
    data: Option<Vec<ClineModel>>,
    models: Option<Vec<ClineModel>>,
    #[serde(rename = "clinePass")]
    cline_pass: Option<Vec<ClineModel>>,
}
#[derive(serde::Deserialize)]
struct ClineModel {
    id: String,
    name: Option<String>,
    #[serde(default)]
    input_context_length: u64,
    #[serde(default)]
    context_length: u64,
    #[serde(default)]
    architecture: Option<ClineArchitecture>,
}
#[derive(serde::Deserialize)]
struct ClineArchitecture {
    #[serde(default)]
    output_modalities: Vec<String>,
    #[serde(default)]
    modality: String,
}

fn cline_has_text_output(item: &ClineModel) -> bool {
    let Some(architecture) = item.architecture.as_ref() else { return true; };
    if !architecture.output_modalities.is_empty() {
        return architecture.output_modalities.iter().any(|modality| modality.trim().eq_ignore_ascii_case("text"));
    }
    architecture.modality.split_once("->")
        .is_none_or(|(_, output)| output.trim().eq_ignore_ascii_case("text"))
}

fn is_discoverable_codebuddy_model(model: &str) -> bool {
    let id = model.trim();
    if id.is_empty() { return false; }
    let lower = id.to_ascii_lowercase();
    !["image", "imagen", "audio", "tts", "embedding", "embed", "video", "veo", "rerank"]
        .iter()
        .any(|term| lower == *term || lower.starts_with(&format!("{term}-")) || lower.ends_with(&format!("-{term}")) || lower.contains(&format!("-{term}-")))
}

#[cfg(test)]
mod cline_catalog_tests {
    use super::*;

    // go: internal/handlers/dashboard/codebuddy_cline_catalog_test.go::TestIsDiscoverableCodebuddyModel
    #[test]
    fn codebuddy_discoverability_respects_non_chat_boundaries() {
        for (id, want) in [
            ("glm-5.2", true), ("minimax-m3", true), ("deepseek-v4.1-flash", true),
            ("", false), ("glm-image", false), ("image", false), ("veo-3", false),
            ("kokoro-tts", false), ("text-embedding-3", false), ("rerank-v3", false),
            ("bge-reranker", true), ("bge-rerank-v3", false),
        ] {
            assert_eq!(is_discoverable_codebuddy_model(id), want, "{id}");
        }
    }

    // go: internal/handlers/dashboard/codebuddy_cline_catalog_test.go::TestParseClineCatalogNamespaces
    #[test]
    fn cline_catalog_filters_namespace_and_non_text_models() {
        let full: ClineFeed = serde_json::from_str(r#"{"data":[{"id":"cline-free/deepseek-v4.1-flash","name":"Free DeepSeek"},{"id":"z-ai/glm-5.3-flash","name":"GLM"},{"id":"cline-pass/opus","name":"Opus"},{"id":"acme/embed-only","architecture":{"output_modalities":["embedding"]}}]}"#).unwrap();
        let ids = full.data.unwrap().into_iter().filter(|item| !item.id.trim().is_empty() && !item.id.starts_with("cline-pass/") && cline_has_text_output(item)).map(|item| item.id).collect::<Vec<_>>();
        assert_eq!(ids, ["cline-free/deepseek-v4.1-flash", "z-ai/glm-5.3-flash"]);
        let pass: ClineFeed = serde_json::from_str(r#"{"clinePass":[{"id":"cline-pass/opus"},{"id":"cline-free/x"}]}"#).unwrap();
        assert_eq!(pass.cline_pass.unwrap().into_iter().filter(|item| item.id.starts_with("cline-pass/")).map(|item| item.id).collect::<Vec<_>>(), ["cline-pass/opus"]);
    }

    // go: internal/handlers/dashboard/codebuddy_cline_catalog_test.go::TestParseClineCatalogMissingArchitectureIsAdmitted
    #[test]
    fn cline_catalog_admits_missing_architecture() {
        let item: ClineModel = serde_json::from_str(r#"{"id":"acme/unknown-shape","name":"Unknown"}"#).unwrap();
        assert!(cline_has_text_output(&item));
    }

    // go: internal/handlers/dashboard/codebuddy_cline_catalog_test.go::TestParseClineCatalogLegacyModality
    #[test]
    fn cline_catalog_legacy_modality_uses_output_side() {
        let text: ClineModel = serde_json::from_str(r#"{"id":"acme/legacy","architecture":{"modality":"text+image->text"}}"#).unwrap();
        let image: ClineModel = serde_json::from_str(r#"{"id":"acme/legacy-img","architecture":{"modality":"text->image"}}"#).unwrap();
        assert!(cline_has_text_output(&text));
        assert!(!cline_has_text_output(&image));
    }
}

async fn cline_connection_models(
    state: &ApiState,
    connection: &busbar_db::repo::ProviderConnection,
    data: &Value,
    provider: &str,
) -> axum::response::Response {
    let is_pass = provider == "clinepass";
    let token = data
        .get("accessToken")
        .or_else(|| data.get("apiKey"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    if token.is_empty() {
        return error(StatusCode::UNAUTHORIZED, "no valid token found");
    }
    let token = if token.starts_with("eyJ") && !token.starts_with("workos:") {
        format!("workos:{token}")
    } else {
        token.to_owned()
    };
    let endpoint = if is_pass {
        "https://api.cline.bot/api/v1/ai/cline/recommended-models"
    } else {
        "https://api.cline.bot/api/v1/ai/cline/models"
    };
    let mut request = state
        .http
        .get(endpoint)
        .bearer_auth(token)
        .header("Accept", "application/json")
        .timeout(std::time::Duration::from_secs(15));
    for (name, value) in busbar_providers::registry::cline_identity_headers(
        env!("CARGO_PKG_VERSION"),
        busbar_providers::registry::node_platform_for(std::env::consts::OS),
        "v22.0.0",
        &std::collections::BTreeMap::from([("Accept".into(), "application/json".into())]),
    ) {
        request = request.header(name, value);
    }
    let response = match request.send().await {
        Ok(response) => response,
        Err(err) => {
            return cline_static_fallback(
                connection,
                provider,
                &format!(
                    "Live Cline catalogue unreachable ({err}) — using the built-in fallback catalogue."
                ),
            );
        }
    };
    if !response.status().is_success() {
        return cline_static_fallback(
            connection,
            provider,
            &format!(
                "Cline catalogue returned HTTP {} — using the built-in fallback catalogue.",
                response.status().as_u16()
            ),
        );
    }
    let feed = match response.json::<ClineFeed>().await {
        Ok(feed) => feed,
        Err(_) => {
            return cline_static_fallback(
                connection,
                provider,
                "Cline catalogue contained no usable chat models — using the built-in fallback catalogue.",
            );
        }
    };
    let rows = if is_pass {
        feed.cline_pass.unwrap_or_default()
    } else {
        feed.data.or(feed.models).unwrap_or_default()
    };
    let mut seen = std::collections::BTreeSet::new();
    let mut models = rows.into_iter().filter(|item| !item.id.trim().is_empty() && seen.insert(item.id.trim().to_owned()) && (is_pass == item.id.trim().starts_with("cline-pass/")) && (is_pass || cline_has_text_output(item))).map(|item| {
        let id = item.id.trim().to_owned();
        let name = item.name.filter(|name| !name.trim().is_empty()).map(|name| name.trim().to_owned()).unwrap_or_else(|| id.clone());
        let caps = busbar_providers::caps::get_capabilities_detail_for_model(provider,&id);
        let context = if item.input_context_length > 0 { item.input_context_length } else if item.context_length > 0 { item.context_length } else { u64::from(caps.context_window) };
        json!({"id":id,"name":name,"contextLength":context,"isVL":caps.vision,"isReasoning":caps.reasoning})
    }).collect::<Vec<_>>();
    if !is_pass {
        if let Some(free_rows) = cline_free_tier_feed(state).await {
            for row in free_rows {
                let Some(id) = row.get("id").and_then(Value::as_str).map(str::trim).filter(|id| !id.is_empty()) else { continue; };
                if seen.insert(id.to_owned()) {
                    let name = row.get("name").and_then(Value::as_str).filter(|name| !name.is_empty()).unwrap_or(id);
                    models.push(json!({"id":id,"name":name}));
                }
            }
        }
        for id in [
            "cline-free/deepseek-v4.1-flash",
            "cline-free/muse-spark-1.3-contributor",
            "google/pixel-canary",
            "openrouter/pixel-canary",
        ] {
            if seen.insert(id.to_owned()) { models.push(json!({"id":id,"name":id})); }
        }
        models.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
    }
    if models.is_empty() {
        return cline_static_fallback(
            connection,
            provider,
            "Cline catalogue contained no usable chat models — using the built-in fallback catalogue.",
        );
    }
    Json(json!({"provider":connection.provider,"connectionId":connection.id,"models":models}))
        .into_response()
}

fn cline_static_fallback(
    connection: &busbar_db::repo::ProviderConnection,
    provider: &str,
    warning: &str,
) -> axum::response::Response {
    let ids: &[&str] = if provider == "clinepass" {
        &[]
    } else {
        &[
            "cline-free/deepseek-v4.1-flash",
            "cline-free/muse-spark-1.3-contributor",
            "stealth/union-alpha",
            "z-ai/glm-5.3-flash",
            "openai/gpt-6-astra",
            "moonshotai/kimi-k3",
            "anthropic/claude-opus-5",
            "x-ai/grok-4.5",
            "deepseek/deepseek-v4-flash",
            "google/gemini-3.1-pro-preview",
        ]
    };
    Json(json!({"provider":connection.provider,"connectionId":connection.id,"models":ids.iter().map(|id|json!({"id":id,"name":id})).collect::<Vec<_>>(),"warning":warning})).into_response()
}

fn live_models_url(provider: &str) -> Option<&'static str> {
    Some(match provider {
        "agentastic" => busbar_providers::agentastic::MODELS_URL,
        "adaptionlabs" => "https://api.prod.adaptionlabs.ai/api/v1/models",
        "free-pi" => "https://api.freepi.ai/client-version",
        "tokenharbor" => "https://tokenharbor.ai/v1/models",
        "dahl" => "https://inference.dahl.global/v1/models",
        "directionally-local" => "https://api.dl.new/v1/models",
        "atria" => "https://api.atria-asi.ai/v1/models",
        "agnes" => "https://apihub.agnes-ai.com/v1/models",
        "bai" => "https://api.b.ai/v1/models",
        "muse" => "https://api.meta.ai/v1/models",
        "sumopod" => "https://ai.sumopod.com/v1/models",
        "helbi" => "https://api.helbi.id/v1/models",
        "totu-ai" => "https://totu-ai.com/v1/models",
        "nodecode" => "https://api.nodecode.ai/v1/models",
        "atlara" => "https://api.atlara.ai/v1/models",
        "orcarouter" => "https://api.orcarouter.ai/v1/models",
        "nous" => "https://inference-api.nousresearch.com/v1/models",
        "commandcode" | "commandcode-goat" => "https://api.commandcode.ai/provider/v1/models",
        "vercel-ai-gateway" => "https://ai-gateway.vercel.sh/v1/models",
        "wellflow" => "https://api.wellflow.dev/v1/models",
        "bypassed" => "https://api.bypassed.sh/v1/models",
        "chutes" => "https://llm.chutes.ai/v1/models",
        "nvidia" => "https://integrate.api.nvidia.com/v1/models",
        "ollama" => "https://ollama.com/api/tags",
        "openrouter" => "https://openrouter.ai/api/v1/models",
        "jarvislabs" => "https://models.jarvislabs.net/v1/models",
        "hcnsec" => "https://api.hcnsec.cn/v1/models",
        _ => return None,
    })
}

async fn export_provider_keys(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if !dashboard_privileged(&headers, &state.auth).await {
        return (StatusCode::FORBIDDEN, Json(json!({"error":"Forbidden: dashboard credentials required to export raw provider keys"}))).into_response();
    }
    match state.repo.get_provider_connections(&id, false) {
        Ok(rows) => {
            let connections = rows
                .into_iter()
                .map(|row| {
                    let data: Value = serde_json::from_str(&row.data).unwrap_or(Value::Null);
                    let key = data
                        .get("apiKey")
                        .or_else(|| data.get("accessToken"))
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let name = row
                        .name
                        .filter(|name| !name.is_empty())
                        .or(row.email.filter(|email| !email.is_empty()))
                        .unwrap_or(row.id.clone());
                    json!({"id":row.id,"name":name,"authType":row.auth_type,"key":key})
                })
                .collect::<Vec<_>>();
            Json(json!({"connections":connections})).into_response()
        }
        Err(err) => error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    }
}

async fn provider_overrides(
    State(state): State<ApiState>,
    Path(provider): Path<String>,
) -> impl IntoResponse {
    let canonical = busbar_providers::registry::resolve_alias(&provider).to_owned();
    let stored = match busbar_db::settings::get_provider_override(state.repo.db(), &canonical) {
        Ok(value) => value,
        Err(err) => return error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    };
    let headers = stored.map(|value| value.headers).unwrap_or_default();
    let builtin_headers = busbar_providers::registry::get(&canonical)
        .map(|config| {
            config
                .static_headers
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect::<std::collections::BTreeMap<_, _>>()
        })
        .unwrap_or_default();
    Json(json!({"provider":canonical,"headers":headers,"builtinHeaders":builtin_headers,"blockedHeaders":[]})).into_response()
}

async fn save_provider_overrides(
    State(state): State<ApiState>,
    Path(provider): Path<String>,
    body: axum::body::Bytes,
) -> impl IntoResponse {
    let canonical = busbar_providers::registry::resolve_alias(&provider).to_owned();
    let payload: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(_) => return error(StatusCode::BAD_REQUEST, "invalid JSON"),
    };
    let headers = match payload.get("headers") {
        None => BTreeMap::new(),
        Some(Value::Object(values)) => {
            let mut headers = BTreeMap::new();
            for (name, value) in values {
                let Some(value) = value.as_str() else {
                    return error(
                        StatusCode::BAD_REQUEST,
                        "provider override headers must be strings",
                    );
                };
                headers.insert(name.clone(), value.to_owned());
            }
            headers
        }
        Some(_) => return error(StatusCode::BAD_REQUEST, "headers must be an object"),
    };
    let overrides = match busbar_db::settings::normalize_provider_overrides(&headers) {
        Ok(overrides) => overrides,
        Err(err) => return error(StatusCode::BAD_REQUEST, err.to_string()),
    };
    match busbar_db::settings::set_provider_override(state.repo.db(), &canonical, overrides.as_ref()) {
        Ok(()) => {
            Json(json!({
                "provider": canonical,
                "headers": overrides.map_or_else(BTreeMap::new, |value| value.headers),
            }))
            .into_response()
        }
        Err(err) => error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    }
}

async fn model_caps_override(
    State(state): State<ApiState>,
    Path((provider, model)): Path<(String, String)>,
) -> impl IntoResponse {
    let (provider, model) = (provider.trim(), model.trim());
    if provider.is_empty() || model.is_empty() {
        return error(StatusCode::BAD_REQUEST, "missing provider id or model");
    }
    let canonical = busbar_providers::registry::resolve_alias(provider);
    let stored = match state.repo.get_model_cap_override(canonical, model) {
        Ok(row) => row
            .and_then(|row| serde_json::from_str::<Value>(&row.caps_override).ok())
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({})),
        Err(err) => return error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    };
    Json(json!({
        "provider":canonical,"model":model,"capsOverride":stored,
        "detected":detected_caps(canonical, model),
        "fields":CAPS_OVERRIDE_FIELDS.iter().map(|(key,label,desc,kind)| json!({"key":key,"label":label,"desc":desc,"type":kind})).collect::<Vec<_>>(),
        "maxTokens":busbar_providers::caps::MODEL_CAPS_OVERRIDE_MAX_TOKENS,
    }))
    .into_response()
}

/// Go always emits `maxOutput` (0 when unknown); the Rust detail skips it then.
fn detected_caps(provider: &str, model: &str) -> Value {
    let mut detected = serde_json::to_value(busbar_providers::caps::get_capabilities_detail_for_model(provider, model))
        .unwrap_or_else(|_| json!({}));
    if let Value::Object(map) = &mut detected {
        map.entry("maxOutput").or_insert(json!(0));
    }
    detected
}

/// Go `providers.CapsOverrideFields`: what the model editor offers to pin.
const CAPS_OVERRIDE_FIELDS: [(&str, &str, &str, &str); 12] = [
    ("vision", "Vision", "Reads image input", "boolean"),
    ("pdf", "PDF", "Reads PDF / documents", "boolean"),
    ("audioInput", "Audio input", "Reads audio input", "boolean"),
    ("videoInput", "Video input", "Reads video input", "boolean"),
    ("imageOutput", "Image output", "Generates images", "boolean"),
    ("audioOutput", "Audio output", "Generates audio", "boolean"),
    ("search", "Web search", "Built-in web search / grounding", "boolean"),
    ("tools", "Tool calling", "Function / tool calling", "boolean"),
    ("reasoning", "Reasoning", "Thinking / reasoning", "boolean"),
    ("forcedToolChoice", "Forced tool choice", "Accepts forced/hosted tool_choice pins", "boolean"),
    ("contextWindow", "Context window", "Max input tokens", "number"),
    ("maxOutput", "Max output", "Max output tokens", "number"),
];

async fn save_model_caps_override(
    State(state): State<ApiState>,
    Path((provider, model)): Path<(String, String)>,
    body: axum::body::Bytes,
) -> impl IntoResponse {
    let (provider, model) = (provider.trim(), model.trim());
    if provider.is_empty() || model.is_empty() {
        return error(StatusCode::BAD_REQUEST, "missing provider id or model");
    }
    if body.len() > 32 * 1024 {
        return error(StatusCode::BAD_REQUEST, "failed to read body");
    }
    let payload = match serde_json::from_slice::<Value>(&body) {
        Ok(value) if value.is_object() => value,
        _ => return error(StatusCode::BAD_REQUEST, "invalid JSON"),
    };
    // An absent field is a client bug, not a clear; Go treats it as {}.
    let requested = payload
        .get("capsOverride")
        .filter(|value| !value.is_null())
        .cloned()
        .unwrap_or_else(|| json!({}));
    let normalized = match busbar_providers::caps::decode_caps_override(requested.to_string().as_bytes()) {
        Ok(value) => value,
        Err(err) => return error(StatusCode::BAD_REQUEST, err.to_string()),
    };
    let canonical = busbar_providers::registry::resolve_alias(provider);
    let mut saved = serde_json::to_value(&normalized).unwrap_or_else(|_| json!({}));
    if let Value::Object(map) = &mut saved {
        map.retain(|_, value| !value.is_null());
    }
    let result = if normalized.is_empty() {
        saved = json!({});
        state.repo.delete_model_cap_override(canonical, model)
    } else {
        state
            .repo
            .set_model_cap_override(canonical, model, &saved.to_string())
    };
    match result {
        Ok(()) => {
            // Go InvalidateModelCapsOverrideCache: the next capability read sees the saved row.
            crate::admin::load_model_caps_overrides(&state.repo);
            Json(json!({"provider":canonical,"model":model,"capsOverride":saved,"detected":detected_caps(canonical, model)})).into_response()
        }
        Err(err) => error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    }
}

async fn delete_provider_models(
    State(state): State<ApiState>,
    Path(provider): Path<String>,
) -> impl IntoResponse {
    let rows = match state.repo.get_kv_scope("customModels") {
        Ok(rows) => rows,
        Err(err) => return error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    };
    let mut removed = Vec::new();
    let mut disabled = Vec::new();
    for (key, value) in rows {
        let model: Value = serde_json::from_str(&value).unwrap_or(Value::Null);
        let alias = key.split('|').next().unwrap_or_default();
        if alias == provider
            || model.get("providerAlias").and_then(Value::as_str) == Some(&provider)
        {
            if let Err(err) = state.repo.delete_kv("customModels", &key) {
                return error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string());
            }
            let (_, model_id) = crate::admin::combos_prune::custom_row_info(&key, &value);
            if !model_id.is_empty() {
                disabled.push(model_id);
            }
            removed.push(key);
        }
    }
    removed.sort();
    let mut removed_aliases = Vec::new();
    if let Ok(aliases) = state.repo.get_model_aliases() {
        let prefix = format!("{provider}/");
        for (alias, target) in aliases {
            if target.starts_with(&prefix) {
                if let Err(err) = state.repo.delete_kv("modelAliases", &alias) {
                    return error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string());
                }
                removed_aliases.push(alias);
            }
        }
    }
    removed_aliases.sort();
    crate::admin::combos_prune::append_disabled_models(&state, &provider, &disabled);
    state.chat.live_catalog.invalidate(&provider);
    crate::admin::combos_prune::prune_deleted_models(&state, &provider, &disabled);
    Json(json!({"status":"ok","provider":provider,"removedModels":removed,"removedAliases":removed_aliases,"count":removed.len()+removed_aliases.len()})).into_response()
}
