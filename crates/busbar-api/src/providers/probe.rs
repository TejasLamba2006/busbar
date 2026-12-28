use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
    routing::post,
};
use busbar_auth::client_routes::Principal;
use busbar_db::repo::ProviderConnection;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::time::Duration;

use super::validate_probe::{headers, probe_do, send_probe, through_relay};
use crate::ApiState;

const PROBE_TIMEOUT: Duration = Duration::from_secs(15);

pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route("/api/connections/{id}/test", post(test_connection))
        .route("/api/providers/{id}/test", post(test_connection))
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct ProbeRequest {
    provider: Option<String>,
    api_key: Option<String>,
    access_token: Option<String>,
    provider_specific_data: Option<Value>,
    #[serde(rename = "type")]
    provider_type: Option<String>,
    api_type: Option<String>,
    model_id: Option<String>,
    validate_only: bool,
}

struct ProbeOutcome {
    valid: bool,
    message: Option<String>,
    refreshed: bool,
    tokens: Option<busbar_auth::token_refresh::RefreshedToken>,
}

pub(super) struct OAuthClassification {
    pub valid: bool,
    pub status: u16,
    pub message: Option<String>,
}

async fn test_connection(
    State(state): State<ApiState>,
    principal: Principal,
    Path(id): Path<String>,
    body: axum::body::Bytes,
) -> impl IntoResponse {
    // A client tests what it stored; a body could point the probe anywhere.
    let body = match principal {
        Principal::Client(_) => axum::body::Bytes::new(),
        Principal::Master => body,
    };
    let Some(connection) = (match state.repo.get_provider_connection_by_id(&id) {
        Ok(value) => value,
        Err(error) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error":error.to_string()})),
            )
                .into_response();
        }
    }) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"valid":false,"error":"Connection not found"})),
        )
            .into_response();
    };
    let request = if body.is_empty() {
        ProbeRequest::default()
    } else {
        match serde_json::from_slice::<ProbeRequest>(&body) {
            Ok(request) => request,
            Err(_) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({"error":"invalid JSON"})),
                )
                    .into_response();
            }
        }
    };
    let mut data = serde_json::from_str::<Map<String, Value>>(&connection.data).unwrap_or_default();
    let mut psd = data
        .get("providerSpecificData")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    for key in [
        "baseUrl",
        "proxyPoolId",
        "connectionProxyEnabled",
        "connectionProxyUrl",
        "connectionNoProxy",
        "allowPrivateNetworking",
        "defaultModel",
    ] {
        if let Some(value) = data.get(key).filter(|_| !psd.contains_key(key)) {
            psd.insert(key.into(), value.clone());
        }
    }
    if let Some(Value::Object(incoming)) = request.provider_specific_data.as_ref() {
        psd.extend(incoming.clone());
    }
    let provider = request.provider.as_deref().unwrap_or(&connection.provider);
    let api_key = request
        .api_key
        .as_deref()
        .or_else(|| data.get("apiKey").and_then(Value::as_str))
        .unwrap_or_default();
    let access_token = request
        .access_token
        .as_deref()
        .or_else(|| data.get("accessToken").and_then(Value::as_str))
        .or_else(|| data.get("apiKey").and_then(Value::as_str))
        .unwrap_or_default();
    let outcome = run_connection_probe(
        &state,
        &connection,
        provider,
        api_key,
        access_token,
        &mut psd,
        &request,
    )
    .await;
    if !psd.is_empty() {
        data.insert("providerSpecificData".into(), Value::Object(psd.clone()));
    }

    if outcome.valid {
        // A passing test proves the account usable again: drop the ban-failure streak.
        let _ = state.repo.clear_connection_account_ban_lock(&connection.id);
        data.insert("testStatus".into(), json!("active"));
        if let Some(message) = &outcome.message {
            data.insert("lastError".into(), json!(message));
            data.insert("lastErrorAt".into(), json!(chrono::Utc::now().to_rfc3339()));
        } else {
            data.insert("lastError".into(), Value::Null);
            data.insert("lastErrorAt".into(), Value::Null);
        }
    } else if outcome.message.as_deref() == Some("Provider test not supported") {
        // An unsupported probe must not mark the connection broken.
        let status = data
            .get("testStatus")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if status.is_empty() || status == "error" {
            data.insert("testStatus".into(), json!("active"));
        }
        if data.get("lastError").and_then(Value::as_str) == Some("Provider test not supported") {
            data.insert("lastError".into(), Value::Null);
            data.insert("lastErrorAt".into(), Value::Null);
        }
    } else {
        data.insert("testStatus".into(), json!("error"));
        data.insert(
            "lastError".into(),
            json!(outcome.message.as_deref().unwrap_or("Invalid API key")),
        );
        data.insert("lastErrorAt".into(), json!(chrono::Utc::now().to_rfc3339()));
    }
    if outcome.refreshed
        && let Some(tokens) = &outcome.tokens
    {
        let previous = data
            .get("accessToken")
            .and_then(Value::as_str)
            .map(str::to_owned);
        data.insert("accessToken".into(), json!(tokens.access_token));
        if data
            .get("apiKey")
            .and_then(Value::as_str)
            .is_some_and(|api_key| previous.as_deref() == Some(api_key))
        {
            data.insert("apiKey".into(), json!(tokens.access_token));
        }
        if let Some(token) = &tokens.refresh_token {
            data.insert("refreshToken".into(), json!(token));
        }
        if let Some(expiry) = tokens
            .expires_at
            .and_then(|seconds| chrono::DateTime::from_timestamp(seconds, 0))
        {
            data.insert("expiresAt".into(), json!(expiry.to_rfc3339()));
        }
        data.extend(tokens.extra.clone());
    }
    if !psd.is_empty() {
        data.insert("providerSpecificData".into(), Value::Object(psd));
    }
    if let Err(error) = state.repo.update_provider_connection(
        &connection.id,
        connection.name.as_deref().unwrap_or_default(),
        connection.priority,
        connection.is_active == 1,
        &data,
    ) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":error.to_string()})),
        )
            .into_response();
    }
    let _ = state.repo.update_connection_expiry(
        &connection.id,
        &busbar_db::repo::ConnectionExpiryUpdate {
            expiry_type: None,
            expires_at: None,
            alert_days: None,
            note: None,
            stamp_check: true,
        },
    );
    Json(json!({"valid":outcome.valid,"error":outcome.message,"refreshed":outcome.refreshed}))
        .into_response()
}

async fn run_connection_probe(
    state: &ApiState,
    connection: &ProviderConnection,
    provider: &str,
    api_key: &str,
    access_token: &str,
    psd: &mut Map<String, Value>,
    request: &ProbeRequest,
) -> ProbeOutcome {
    let canonical = busbar_providers::registry::resolve_alias(provider);
    let route = resolve_probe_route(state, canonical, psd);
    let mut borrowed_failure = None;
    let mut proxy = route.proxy.as_deref();
    if let Some(url) = proxy
        && let Err(message) = probe_proxy_url(url).await
    {
        // An explicitly configured proxy keeps its hard fail: the operator pinned that egress.
        // A borrowed pool is only a convenience, so a down pool falls back to direct and the
        // failure rides along as a warning (Go `testSingleConnection`).
        if !route.borrowed {
            return failed(message);
        }
        borrowed_failure = Some(message);
        proxy = None;
    }
    let client = probe_client(state, proxy);
    let node = state.repo.get_provider_node_by_id(canonical).ok().flatten();
    let egress = match busbar_chat::service::resolve_connection_egress(
        &state.chat,
        connection,
        canonical,
        None,
        &busbar_db::repo::RequestMemo::new(),
    ) {
        Ok(egress) => egress,
        Err(error) => return failed(error.to_string()),
    };
    let relay = match egress.route {
        busbar_chat::egress::Route::Relay { url } => Some(url),
        _ => None,
    };
    let probe = run_provider_probe(
        state, &client, connection, canonical, node, api_key, access_token, psd, request,
    );
    let mut outcome = through_relay(relay, probe).await;
    if outcome.valid
        && let Some(message) = borrowed_failure
    {
        let prior = outcome.message.take().unwrap_or_default();
        outcome.message = Some(format!("{prior}{message} (tested directly without a proxy)"));
    }
    outcome
}

/// The provider's own check, on whatever route the caller set up.
#[allow(clippy::too_many_arguments)]
async fn run_provider_probe(
    state: &ApiState,
    client: &reqwest::Client,
    connection: &ProviderConnection,
    canonical: &str,
    node: Option<busbar_db::repo::ProviderNode>,
    api_key: &str,
    access_token: &str,
    psd: &mut Map<String, Value>,
    request: &ProbeRequest,
) -> ProbeOutcome {
    if canonical == "zed" {
        return probe_zed(&state.http, access_token, psd).await;
    }
    if let Some(node) = node {
        let base = psd
            .get("baseUrl")
            .and_then(Value::as_str)
            .or_else(|| node.data.get("baseUrl").and_then(Value::as_str))
            .unwrap_or_default();
        return probe_compatible(
            state,
            client,
            base,
            api_key,
            request.provider_type.as_deref().or(node.r#type.as_deref()),
            request.model_id.as_deref(),
            psd,
        )
        .await;
    }
    if connection.auth_type == "compatible"
        || canonical.starts_with("openai-compatible-")
        || canonical.starts_with("anthropic-compatible-")
        || psd.get("baseUrl").and_then(Value::as_str).is_some()
    {
        let base = psd
            .get("baseUrl")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let anthropic = canonical
            .starts_with("anthropic-compatible-")
            .then_some("anthropic-compatible");
        return probe_compatible(
            state,
            client,
            base,
            api_key,
            request.provider_type.as_deref().or(anthropic),
            request.model_id.as_deref(),
            psd,
        )
        .await;
    }
    if connection.auth_type == "oauth" {
        return probe_oauth(state, client, connection, canonical, access_token, &mut *psd).await;
    }
    let Some(config) = busbar_providers::registry::get(canonical) else {
        return unsupported();
    };
    // The shared key-probe matrix, dialled through the connection's own (proxy-bound) client.
    let canonical_psd = psd.clone();
    let outcome = super::vendor_validate::validate_provider_key(
        state,
        client,
        canonical,
        config,
        api_key,
        &canonical_psd,
    )
    .await;
    if !outcome.supported {
        return unsupported();
    }
    if outcome.valid {
        success()
    } else if outcome.message.is_empty() {
        failed("Invalid API key")
    } else {
        failed(outcome.message)
    }
}

/// The URL the proxy pre-check requests: `PROXY_PRECHECK_URL` or Google's 204 endpoint.
fn precheck_target() -> String {
    #[cfg(test)]
    if let Some(target) = precheck_test::get() {
        return target;
    }
    std::env::var("PROXY_PRECHECK_URL")
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "https://www.google.com/generate_204".to_owned())
}

/// Pre-checks a proxy before probing through it (Go `probeProxyURL`).
async fn probe_proxy_url(proxy_url: &str) -> Result<(), String> {
    let proxy =
        reqwest::Proxy::all(proxy_url).map_err(|_| "invalid proxy URL format".to_owned())?;
    let target = precheck_target();
    let client = reqwest::Client::builder()
        .proxy(proxy)
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|error| format!("Proxy test failed: {error}"))?;
    let response = client
        .get(target)
        .send()
        .await
        .map_err(|error| format!("Proxy test failed: {error}"))?;
    if response.status().as_u16() >= 400 {
        return Err(format!(
            "Proxy test failed with status {}",
            response.status().as_u16()
        ));
    }
    Ok(())
}

async fn probe_zed(
    client: &reqwest::Client,
    access_token: &str,
    psd: &Map<String, Value>,
) -> ProbeOutcome {
    if access_token.is_empty() {
        return failed("No access token");
    }
    let user_id = psd
        .get("userId")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if user_id.is_empty() {
        return failed("Zed user id is missing — re-authorize this connection");
    }
    let base = psd
        .get("zedBaseUrl")
        .and_then(Value::as_str)
        .unwrap_or("https://cloud.zed.dev")
        .trim_end_matches('/');
    let system_id = psd
        .get("systemId")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let auth = format!("{user_id} {}", access_token.trim());
    let zed_client = busbar_executor::egress::with_outbound_proxy(
        reqwest::Client::builder().timeout(std::time::Duration::from_secs(30)),
    )
    .build()
        .unwrap_or_else(|_| client.clone());
    let mut identity = zed_client
        .get(format!("{base}/client/users/me"))
        .header("Authorization", &auth)
        .header("Accept", "application/json")
        .timeout(PROBE_TIMEOUT);
    if !system_id.is_empty() {
        identity = identity.header("x-zed-system-id", system_id);
    }
    let response = match send_probe(&zed_client, identity).await {
        Ok(response) => response,
        Err(error) => return failed(error.to_string()),
    };
    if response.status() == StatusCode::UNAUTHORIZED || response.status() == StatusCode::FORBIDDEN {
        return failed("Zed token invalid or revoked — re-authorize this connection");
    }
    if !response.status().is_success() {
        return failed(format!(
            "Zed account API returned {}",
            response.status().as_u16()
        ));
    }
    let mut exchange = zed_client.post(format!("{base}/client/llm_tokens")).header("Authorization", &auth).header("Content-Type", "application/json").timeout(PROBE_TIMEOUT).json(&json!({"organization_id":psd.get("organizationId").and_then(Value::as_str).unwrap_or_default()}));
    if !system_id.is_empty() {
        exchange = exchange.header("x-zed-system-id", system_id);
    }
    let exchange = match send_probe(&zed_client, exchange).await {
        Ok(response) => response,
        Err(error) => return failed(format!("Zed rejected the token exchange: {error}")),
    };
    if !exchange.status().is_success() {
        return failed(format!(
            "Zed rejected the token exchange: status {}",
            exchange.status().as_u16()
        ));
    }
    let token = match exchange.json::<Value>().await {
        Ok(value) => value
            .get("token")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        Err(error) => return failed(format!("Zed rejected the token exchange: {error}")),
    };
    if token.is_empty() {
        return failed("Zed returned an empty LLM token");
    }
    let mut models = zed_client
        .get(format!("{base}/models").as_str())
        .bearer_auth(token)
        .timeout(PROBE_TIMEOUT);
    if !system_id.is_empty() {
        models = models.header("x-zed-system-id", system_id);
    }
    let response = match send_probe(&zed_client, models).await {
        Ok(response) => response,
        Err(error) => return failed(format!("Zed catalogue unavailable: {error}")),
    };
    if !response.status().is_success() {
        return failed(format!(
            "Zed catalogue unavailable: status {}",
            response.status().as_u16()
        ));
    }
    let value = match response.json::<Value>().await {
        Ok(value) => value,
        Err(error) => return failed(format!("Zed catalogue unavailable: {error}")),
    };
    let usable = value
        .get("models")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .any(|model| {
            model
                .get("id")
                .and_then(Value::as_str)
                .is_some_and(|id| !id.is_empty())
                && model.get("is_disabled").and_then(Value::as_bool) != Some(true)
        });
    if !usable {
        return failed("Zed returned no usable models — check the subscription");
    }
    success()
}

async fn probe_custom_json(
    client: &reqwest::Client,
    endpoint: &str,
    raw_config: Option<&Value>,
    api_key: &str,
    model: &str,
) -> Result<(), String> {
    let raw_config =
        raw_config.ok_or_else(|| "custom JSON configuration is required".to_owned())?;
    let config = busbar_policy::customjson::normalize(
        &serde_json::to_vec(raw_config).map_err(|error| error.to_string())?,
        endpoint,
    )?;
    let model = if model.is_empty() { "custom" } else { model };
    let input = json!({"model":model,"messages":[{"role":"user","content":"ping"}],"stream":false});
    let payload = busbar_policy::customjson::build_request(
        &config,
        model,
        &serde_json::to_vec(&input).map_err(|error| error.to_string())?,
    )?;
    let headers = busbar_policy::customjson::headers(&config, api_key)?;
    let method = config.method.parse().map_err(|error: http::method::InvalidMethod| error.to_string())?;
    let mut request = client.request(method, endpoint).timeout(PROBE_TIMEOUT).body(payload);
    for (name, value) in headers {
        request = request.header(name, value);
    }
    let response = send_probe(client, request).await?;
    let status = response.status();
    let body = response.bytes().await.map_err(|error| error.to_string())?;
    if !status.is_success() {
        let text = String::from_utf8_lossy(&body);
        return Err(format!(
            "Custom JSON request failed ({}): {}",
            status.as_u16(),
            text.chars().take(300).collect::<String>()
        ));
    }
    busbar_policy::customjson::extract_text(&config, &body)
        .map(|_| ())
        .map_err(|error| format!("Custom JSON response: {error}"))
}

pub(super) async fn probe_custom_json_configuration(
    client: &reqwest::Client,
    endpoint: &str,
    raw_config: &Value,
    api_key: &str,
    model: &str,
    validate_only: bool,
) -> Result<(), String> {
    if validate_only {
        busbar_policy::customjson::normalize(
            &serde_json::to_vec(raw_config).map_err(|error| error.to_string())?,
            endpoint,
        )?;
        Ok(())
    } else {
        probe_custom_json(client, endpoint, Some(raw_config), api_key, model).await
    }
}

async fn probe_compatible(
    state: &ApiState,
    client: &reqwest::Client,
    base: &str,
    key: &str,
    node_type: Option<&str>,
    model: Option<&str>,
    psd: &Map<String, Value>,
) -> ProbeOutcome {
    if base.trim().is_empty() {
        return failed("Missing base URL");
    }
    if psd.get("apiType").and_then(Value::as_str) == Some(busbar_policy::customjson::API_TYPE) {
        return match probe_custom_json(
            &state.http,
            base,
            psd.get("customJson"),
            key,
            model.unwrap_or_default(),
        )
        .await
        {
            Ok(()) => success(),
            Err(message) => failed(message),
        };
    }
    let base = base.trim().trim_end_matches('/');
    if node_type == Some("anthropic-compatible") || base.ends_with("/messages") {
        let base = base.trim_end_matches("/messages");
        let endpoint = if base.ends_with("/v1") {
            format!("{base}/messages")
        } else {
            format!("{base}/v1/messages")
        };
        let model = model
            .or_else(|| psd.get("assignedModel").and_then(Value::as_str))
            .filter(|model| !model.trim().is_empty())
            .unwrap_or(super::vendor_validate::ANTHROPIC_VALIDATION_MODEL);
        let body = json!({"model":model,"max_tokens":1,"messages":[{"role":"user","content":"Hi there, how are you?"}]});
        let response = probe_do(
            client,
            "POST",
            &endpoint,
            headers([
                ("x-api-key", key),
                ("anthropic-version", "2023-06-01"),
                ("content-type", "application/json"),
                ("Authorization", &format!("Bearer {key}")),
            ]),
            serde_json::to_vec(&body).ok(),
        )
        .await;
        return match response {
            Ok((401 | 403, _)) => failed("Invalid API key or base URL"),
            Ok(_) => success(),
            Err(error) => failed(error),
        };
    }
    let endpoint = super::vendor_validate::compatible_node_models_url(base);
    let response = probe_do(
        client,
        "GET",
        &endpoint,
        headers([("Authorization", &format!("Bearer {key}"))]),
        None,
    )
    .await;
    match response {
        Ok((status, _)) if (200..300).contains(&status) => success(),
        Ok(_) => failed("Invalid API key or base URL"),
        Err(error) => failed(error),
    }
}

async fn probe_oauth(
    state: &ApiState,
    client: &reqwest::Client,
    connection: &ProviderConnection,
    provider: &str,
    access_token: &str,
    psd: &mut Map<String, Value>,
) -> ProbeOutcome {
    let refreshable = oauth_refreshable(provider);
    let token_exists_only = matches!(
        provider,
        "cursor"
            | "codebuddy-cn"
            | "codebuddy-intl"
            | "windsurf"
            | "trae"
            | "devin"
            | "devin-cli"
            | "agy-acp"
            | "opencode-acp"
    );
    if access_token.is_empty() {
        return failed("No access token");
    }
    if token_exists_only {
        return success();
    }
    let mut token = if provider == "nous" {
        connection.data.parse::<Value>().ok().and_then(|data| data.get("apiKey").and_then(Value::as_str).map(str::to_owned)).filter(|key| !key.is_empty()).unwrap_or_else(|| access_token.to_owned())
    } else {
        access_token.to_owned()
    };
    let now = chrono::Utc::now();
    let token_expired = connection
        .data
        .parse::<Value>()
        .ok()
        .is_some_and(|data| {
            data.get("expiresAt")
                .and_then(Value::as_str)
                .is_some_and(|expiry| connection_token_expired(provider, Some(expiry), now))
        });
    let mut refreshed = false;
    let mut tokens = None;
    let expiry_only = matches!(
        provider,
        "claude" | "kiro" | "kimi" | "kimi-coding" | "minimax-code" | "minimax-code-global"
    );
    if refreshable && token_expired && data_has_refresh_token(connection) {
        match refresh_for_probe(state, connection, &token).await {
            Some(result) => {
                token.clone_from(&result.access_token);
                tokens = Some(result);
                refreshed = true;
            }
            None => {
                return ProbeOutcome {
                    valid: false,
                    message: Some("Token expired and refresh failed".into()),
                    refreshed: false,
                    tokens: None,
                };
            }
        }
    }
    if expiry_only {
        return if token_expired {
            failed("Token expired")
        } else {
            ProbeOutcome {
                valid: true,
                message: None,
                refreshed,
                tokens,
            }
        };
    }
    let Some(target) = oauth_probe_url(provider, psd).map(str::to_owned) else {
        return ProbeOutcome {
            valid: true,
            message: None,
            refreshed,
            tokens,
        };
    };
    let response = oauth_request(client, provider, psd, &target, &token).await;
    let (mut result, status) = classify_probe(response, provider, psd, refreshed).await;
    if refreshed {
        result.tokens = tokens;
    }
    if status == Some(401)
        && refreshable
        && !refreshed
        && let Some(fresh) = refresh_for_probe(state, connection, &token).await
    {
        let retry = oauth_request(client, provider, psd, &target, &fresh.access_token).await;
        (result, _) = classify_probe(retry, provider, psd, true).await;
        tokens = Some(fresh);
        result.refreshed = true;
        result.tokens = tokens;
        if !result.valid && !is_cloud_code_assist(provider) {
            result.message = Some("Token invalid or revoked".into());
        }
    }
    result
}

fn is_cloud_code_assist(provider: &str) -> bool {
    matches!(provider, "antigravity" | "agy" | "gemini-cli")
}

/// The probe verdict plus the HTTP status that produced it (`None` on a transport error).
async fn classify_probe(
    response: Result<reqwest::Response, String>,
    provider: &str,
    psd: &mut Map<String, Value>,
    refreshed: bool,
) -> (ProbeOutcome, Option<u16>) {
    if !is_cloud_code_assist(provider) {
        return classify_response(response, provider, refreshed).await;
    }
    match response {
        Ok(response) => {
            let status = response.status();
            let body = response.bytes().await.unwrap_or_default();
            let outcome = if busbar_providers::antigravity_ban::is_antigravity_tos_violation(status.as_u16(), &body) {
                if let Some(url) = busbar_providers::antigravity_ban::extract_appeal_url(&body) {
                    psd.insert("verificationUrl".into(), json!(url));
                }
                let message = serde_json::from_slice::<Value>(&body)
                    .ok()
                    .and_then(|payload| payload.pointer("/error/message").and_then(Value::as_str).map(str::to_owned))
                    .unwrap_or_else(|| "This account has been disabled in this account for violation of Terms of Service.".into());
                failed(busbar_providers::antigravity_ban::redact_appeal_urls(&message))
            } else if status.is_success() {
                success()
            } else {
                failed(format!("API returned {}", status.as_u16()))
            };
            (outcome, Some(status.as_u16()))
        }
        Err(error) => (failed(error.to_string()), None),
    }
}

/// Refreshes through the shared entry (one exchange per connection, whoever asks) and reports
/// the outcome as the new token material, or `None` when the credential did not change.
pub(super) fn connection_token_expired(
    provider: &str,
    expires_at: Option<&str>,
    now: chrono::DateTime<chrono::Utc>,
) -> bool {
    let lead = chrono::Duration::from_std(busbar_providers::oauth::refresh_lead(provider)).unwrap();
    expires_at
        .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
        .is_some_and(|expiry| now > expiry.with_timezone(&chrono::Utc) - lead)
}

pub(super) fn oauth_refreshable(provider: &str) -> bool {
    matches!(
        provider,
        "claude" | "codex" | "gemini-cli" | "antigravity" | "agy" | "kiro" | "kimi"
            | "kimi-coding" | "opencode-go" | "opencode-zen" | "cline" | "clinepass"
            | "minimax-code" | "minimax-code-global"
    )
}

async fn refresh_for_probe(
    state: &ApiState,
    connection: &ProviderConnection,
    rejected: &str,
) -> Option<busbar_auth::token_refresh::RefreshedToken> {
    let mode = busbar_chat::service::RefreshMode::Forced {
        rejected_access_token: rejected.to_owned(),
    };
    let row = busbar_chat::service::refresh_oauth_connection(&state.chat, &connection.id, mode)
        .await
        .ok()
        .flatten()?;
    let fresh: Map<String, Value> = serde_json::from_str(&row.data).ok()?;
    let access = fresh.get("accessToken").and_then(Value::as_str)?;
    if access.is_empty() || access == rejected {
        return None;
    }
    let stale: Map<String, Value> = serde_json::from_str(&connection.data).unwrap_or_default();
    // What the exchange changed besides the standard token fields rides along as extra.
    let extra = fresh
        .iter()
        .filter(|(key, value)| {
            !matches!(
                key.as_str(),
                "accessToken" | "refreshToken" | "expiresAt" | "providerSpecificData"
            ) && stale.get(*key) != Some(*value)
        })
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    Some(busbar_auth::token_refresh::RefreshedToken {
        access_token: access.to_owned(),
        refresh_token: fresh
            .get("refreshToken")
            .and_then(Value::as_str)
            .filter(|token| !token.is_empty())
            .map(str::to_owned),
        expires_at: fresh
            .get("expiresAt")
            .and_then(Value::as_str)
            .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
            .map(|expiry| expiry.timestamp()),
        extra,
    })
}


async fn oauth_request(
    client: &reqwest::Client,
    provider: &str,
    psd: &Map<String, Value>,
    target: &str,
    token: &str,
) -> Result<reqwest::Response, String> {
    let mut request = client
        .request(oauth_method(provider), target)
        .timeout(PROBE_TIMEOUT);
    for (name, value) in oauth_headers(provider, psd) {
        request = request.header(name, value);
    }
    if oauth_auth_header(provider) == Some("none") {
        let token = url::form_urlencoded::byte_serialize(token.as_bytes()).collect::<String>();
        request = client
            .request(
                oauth_method(provider),
                format!("{target}?accessToken={token}"),
            )
            .timeout(PROBE_TIMEOUT);
    } else if oauth_auth_header(provider) == Some("x-api-key") {
        request = request
            .header("x-api-key", token)
            .header("Authorization", format!("Bearer {token}"));
    } else {
        request = request.bearer_auth(token);
    }
    if matches!(provider, "antigravity" | "agy" | "gemini-cli") {
        request = request.header("Content-Type", "application/json");
        if matches!(provider, "antigravity" | "agy") {
            request = request.header("User-Agent", "antigravity/1.0.0");
        } else {
            request = request.header(
                "User-Agent",
                "google-api-nodejs-client/9.15.1 gemini-cli/0.34.0",
            );
        }
    }
    if provider == "github" {
        request = request
            .header("User-Agent", "Busbar")
            .header("Accept", "application/vnd.github+json");
    }
    if matches!(provider, "muse") {
        request = request
            .header("Accept", "application/json")
            .header("x-api-version", "1.0.0");
    }
    if matches!(provider, "opencode-go" | "opencode-zen") {
        request = request
            .header("Accept", "application/json")
            .header("User-Agent", "opencode/1.18.31");
    }
    if provider == "codex" {
        request = request
            .header("originator", "codex_cli_rs")
            .header("Content-Type", "application/json")
            .header("User-Agent", busbar_chat::lanes::codex_version::identity_headers().0)
            .header("version", busbar_chat::lanes::codex_version::current())
            .json(&json!({"model":"gpt-5.3-codex","input":[],"stream":false,"store":false}));
    }
    if provider == "nous" {
        request = request.header("Content-Type", "application/json").json(&json!({"model":"poolside/laguna-xs-2.1:free","messages":[{"role":"user","content":"Hi there, how are you?"}],"max_tokens":1,"stream":false}));
    }
    if provider == "codex"
        && let Some(account_id) = psd.get("chatgptAccountId").and_then(Value::as_str).filter(|id| !id.is_empty())
    {
        request = request.header("chatgpt-account-id", account_id);
    }
    if matches!(provider, "grok-cli" | "xai") {
        request = request
            .header("x-xai-token-auth", "xai-grok-cli")
            .header("x-grok-client-identifier", "grok-cli")
            .header("x-grok-client-version", "1.0.0");
    }
    if provider == "freebuff" {
        request = request
            .header("User-Agent", "Freebuff-CLI/0.2.36")
            .header("Accept", "application/json");
    }
    if provider == "cline" || provider == "clinepass" {
        request = request.header("Accept", "application/json");
        if token.starts_with("eyJ") && !token.starts_with("workos:") {
            request = request.bearer_auth(format!("workos:{token}"));
        }
    }
    send_probe(client, request).await
}

fn data_has_refresh_token(connection: &ProviderConnection) -> bool {
    serde_json::from_str::<Value>(&connection.data)
        .ok()
        .and_then(|data| {
            data.get("refreshToken")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .is_some_and(|token| !token.is_empty())
}

fn oauth_method(provider: &str) -> reqwest::Method {
    if matches!(provider, "codex" | "nous") {
        reqwest::Method::POST
    } else {
        reqwest::Method::GET
    }
}

fn oauth_auth_header(provider: &str) -> Option<&'static str> {
    match provider {
        "iflow" => Some("none"),
        "anthropic" => Some("x-api-key"),
        _ => None,
    }
}

fn oauth_headers(provider: &str, _psd: &Map<String, Value>) -> Vec<(&'static str, &'static str)> {
    match provider {
        "github" => vec![
            ("User-Agent", "Busbar"),
            ("Accept", "application/vnd.github+json"),
        ],
        "opencode-go" | "opencode-zen" => vec![
            ("Accept", "application/json"),
            ("User-Agent", "opencode/1.18.31"),
        ],
        "muse" => vec![("Accept", "application/json"), ("x-api-version", "1.0.0")],
        "agentastic" => vec![
            ("originator", busbar_providers::agentastic::ORIGINATOR),
            ("User-Agent", busbar_providers::agentastic::USER_AGENT),
        ],
        "kimchi" => vec![
            ("Accept", "application/json"),
            ("User-Agent", "kimchi/0.1.40"),
        ],
        _ => Vec::new(),
    }
}

pub(super) fn oauth_probe_url<'a>(provider: &str, psd: &'a Map<String, Value>) -> Option<&'a str> {
    // Tests point the probe at a loopback server; stored data must never redirect a live token.
    let override_url = if cfg!(test) { psd.get("probeUrl").and_then(Value::as_str) } else { None };
    override_url
        .or(match provider {
            "opencode-go" | "opencode-zen" => Some("https://opencode.ai/console/api/user"),
            "agentastic" => Some(busbar_providers::agentastic::MODELS_URL),
            "codex" => Some("https://chatgpt.com/backend-api/codex/responses"),
            "github" => Some("https://api.github.com/user"),
            "gitlab" => Some("https://gitlab.com/api/v4/user"),
            "qoder" => Some("https://openapi.qoder.sh/api/v1/userinfo"),
            "qoder-cn" | "qoder-team" => Some("https://openapi.qoder.com.cn/api/v1/userinfo"),
            "kilocode" => Some("https://api.kilo.ai/api/profile"),
            "cline" | "clinepass" => Some("https://api.cline.bot/api/v1/users/me"),
            "gemini-cli" | "antigravity" | "agy" => {
                Some("https://cloudcode-pa.googleapis.com/v1internal:loadCodeAssist")
            }
            "iflow" => Some("https://iflow.cn/api/oauth/getUserInfo"),
            "nous" => Some("https://inference-api.nousresearch.com/v1/chat/completions"),
            "grok-cli" | "xai" => Some("https://cli-chat-proxy.grok.com/v1/user"),
            "freebuff" => Some("https://www.codebuff.com/api/v1/freebuff/session"),
            "kiro" => Some("https://q.us-east-1.amazonaws.com"),
            "claude" => Some("https://api.anthropic.com/v1/models"),
            "minimax-code" => {
                Some("https://agent.minimax.cn/mavis/api/v1/models?region=cn&buildEnv=prod")
            }
            "minimax-code-global" => {
                Some("https://agent.minimax.io/mavis/api/v1/models?region=en&buildEnv=prod")
            }
            "kimchi" => Some("https://api.cast.ai/v1/llm/openai/supported-providers"),
            "muse" => Some("https://api.meta.ai/v1/models"),
            _ => None,
        })
}

/// The proxy a probe dials through: `proxy` is `None` for a direct (or edge-relay) probe, and
/// `borrowed` marks a proxy taken from an active pool instead of the connection's own config.
pub(super) struct ProbeRoute {
    pub proxy: Option<String>,
    pub borrowed: bool,
}

/// Resolves the connection's proxy the way Go `probeHTTPClient` does: its proxy pool first, then
/// the per-connection proxy fields, and a connection with neither borrows one from the active
/// standard pools so the test proves the egress production traffic will use. Edge-relay pools
/// are not dialled as proxies (the relay is applied separately), and local-by-design providers
/// never borrow: their probe targets the operator's own machine.
pub(super) fn resolve_probe_route(
    state: &ApiState,
    provider: &str,
    psd: &Map<String, Value>,
) -> ProbeRoute {
    let direct = ProbeRoute { proxy: None, borrowed: false };
    if let Some(pool) = psd
        .get("proxyPoolId")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .and_then(|id| state.repo.get_proxy_pool(id).ok().flatten())
        .filter(|pool| pool.is_active)
    {
        if pool.is_edge_relay() {
            return direct;
        }
        let url = pool.next_url();
        if !url.is_empty() {
            return ProbeRoute { proxy: Some(url.to_owned()), borrowed: false };
        }
    }
    if psd.get("connectionProxyEnabled").and_then(Value::as_bool) == Some(true)
        && let Some(url) = psd
            .get("connectionProxyUrl")
            .and_then(Value::as_str)
            .filter(|url| !url.is_empty())
    {
        return ProbeRoute { proxy: Some(url.to_owned()), borrowed: false };
    }
    if busbar_providers::registry::get(provider).is_some_and(|config| config.local_by_design) {
        return direct;
    }
    let borrowed = state.repo.active_pool_ids().ok().and_then(|ids| {
        ids.iter().find_map(|id| {
            let pool = state.repo.get_proxy_pool(id).ok().flatten()?;
            let url = pool.next_url();
            (!pool.is_edge_relay() && !url.is_empty()).then(|| url.to_owned())
        })
    });
    ProbeRoute { borrowed: borrowed.is_some(), proxy: borrowed }
}

/// The client a probe dials with: through `proxy` when it names a usable proxy, else direct.
pub(super) fn probe_client(state: &ApiState, proxy: Option<&str>) -> reqwest::Client {
    // The default identity only applies to requests that name none of their own; an absent one
    // would go out anonymous and Cloudflare-fronted providers answer that with a 403 challenge.
    let mut builder = reqwest::Client::builder()
        .timeout(PROBE_TIMEOUT)
        .user_agent(busbar_policy::constants::DEFAULT_CLIENT_USER_AGENT);
    if let Some(proxy) = proxy.and_then(|raw| reqwest::Proxy::all(raw).ok()) {
        builder = builder.proxy(proxy);
    }
    busbar_executor::egress::with_outbound_proxy(builder)
        .build()
        .unwrap_or_else(|_| state.http.clone())
}

async fn classify_response(
    response: Result<reqwest::Response, String>,
    provider: &str,
    refreshed: bool,
) -> (ProbeOutcome, Option<u16>) {
    match response {
        Ok(response) => {
            let status = response.status().as_u16();
            let grok_cli = matches!(provider, "grok-cli" | "xai");
            let codex = provider == "codex";
            let soft_fail = (status == 402 && grok_cli).then_some("Connected, but Grok Build credits are exhausted (spending limit). Add credits or upgrade SuperGrok.");
            let classification = classify_oauth_status(status, if grok_cli { &[402] } else if codex { &[400] } else { &[] }, soft_fail);
            let outcome = ProbeOutcome { valid: classification.valid, message: classification.message, refreshed, tokens: None };
            (outcome, Some(classification.status))
        }
        Err(error) => (ProbeOutcome { valid: false, message: Some(error.to_string()), refreshed, tokens: None }, None),
    }
}

pub(super) fn classify_oauth_status(status: u16, accepted: &[u16], soft_fail: Option<&str>) -> OAuthClassification {
    let successful = (200..300).contains(&status);
    if successful || accepted.contains(&status) {
        return OAuthClassification { valid: true, status, message: (!successful).then(|| soft_fail.map(str::to_owned)).flatten() };
    }
    let message = match status {
        401 => "Token invalid or revoked".to_owned(),
        403 => "Access denied".to_owned(),
        _ => format!("API returned {status}"),
    };
    OAuthClassification { valid: false, status, message: Some(message) }
}

fn success() -> ProbeOutcome {
    ProbeOutcome {
        valid: true,
        message: None,
        refreshed: false,
        tokens: None,
    }
}
fn failed(message: impl Into<String>) -> ProbeOutcome {
    ProbeOutcome {
        valid: false,
        message: Some(message.into()),
        refreshed: false,
        tokens: None,
    }
}
fn unsupported() -> ProbeOutcome {
    failed("Provider test not supported")
}

/// Per-thread stand-in for `t.Setenv("PROXY_PRECHECK_URL", ...)`: tests run in parallel and
/// `std::env::set_var` is unsound, but a test's probe future runs on the test's own thread.
#[cfg(test)]
pub(super) mod precheck_test {
    use std::cell::RefCell;

    thread_local! {
        static TARGET: RefCell<Option<String>> = const { RefCell::new(None) };
    }

    pub(super) fn get() -> Option<String> {
        TARGET.with(|target| target.borrow().clone())
    }

    pub(in crate::providers) struct Restore;

    impl Drop for Restore {
        fn drop(&mut self) {
            TARGET.with(|target| *target.borrow_mut() = None);
        }
    }

    pub(in crate::providers) fn force(target: &str) -> Restore {
        TARGET.with(|slot| *slot.borrow_mut() = Some(target.to_owned()));
        Restore
    }
}
