use axum::{
    Json,
    body::Body,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use busbar_db::repo::ProviderConnection;
use busbar_providers::registry::{self, AuthScheme};
use serde_json::{Value, json};

use busbar_chat::egress_client::EgressClient;

use super::guard::{Reach, check_literal_host, client as guarded_client};
use crate::ApiState;

/// The only client headers a provider sees. An allowlist: the gateway takes its own credentials in
/// several headers (`x-api-key`, `x-9r-cli-token`, ...) and none may travel on.
const FORWARDED_HEADERS: [&str; 12] = [
    "accept",
    "accept-language",
    "anthropic-beta",
    "anthropic-version",
    "http-referer",
    "idempotency-key",
    "openai-beta",
    "openai-organization",
    "openai-project",
    "user-agent",
    "x-request-id",
    "x-title",
];

#[allow(clippy::too_many_arguments)] // Parameters map directly to one upstream connection attempt.
pub(super) async fn attempt(
    state: &ApiState,
    connection: &ProviderConnection,
    body: &[u8],
    content_type: &str,
    model: &str,
    kind: &str,
    configured_url: &str,
    method: &str,
    client_headers: &HeaderMap,
) -> (Response, bool, Option<(String, i64, i64)>) {
    let custom_node = (kind == "embedding").then(|| super::embeddings::custom_node(&connection.provider)).flatten();
    let Some(config) = registry::get(&connection.provider).or(custom_node) else {
        return (error(StatusCode::BAD_REQUEST, "unknown provider"), false, None);
    };
    let data = refreshed_data(state, connection, false).await;
    let override_base = data.get("baseUrl").and_then(Value::as_str).unwrap_or_default();
    let credential = data
        .get("apiKey")
        .and_then(Value::as_str)
        .or_else(|| data.get("accessToken").and_then(Value::as_str))
        .filter(|value| !value.is_empty())
        .or(config.default_api_key)
        .unwrap_or_default();

    if credential.is_empty() && !config.no_auth && !config.local_by_design {
        return (error(StatusCode::UNAUTHORIZED, "no API key found"), true, None);
    }
    let mut target_url = data
        .get("baseUrl")
        .and_then(Value::as_str)
        .map(|base| {
            if kind == "rerank" {
                let api_type = data
                    .pointer("/providerSpecificData/apiType")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let lane = busbar_chat::lanes::compat::compatible_node_lane_url(
                    &connection.provider,
                    api_type,
                    base,
                );
                return super::embeddings::rerank_url(&lane);
            }
            super::forward::endpoint_override(base, configured_url, config.base_url, kind)
        })
        .unwrap_or_else(|| configured_url.to_owned());
    if kind == "webSearch"
        && let Some(psd) = data.get("providerSpecificData")
        && psd.get("baseUrl").and_then(Value::as_str).is_some_and(|base| !base.trim().is_empty())
    {
        match super::search_providers::resolve_search_url(config, Some(psd), &target_url).await {
            Ok(url) => target_url = url,
            Err(message) => return (error(StatusCode::BAD_REQUEST, message), false, None),
        }
    }
    if kind == "systemone" {
        let override_base = override_base.trim();
        if override_base.contains("/chat/completions") {
            // Go: a chat-lane base maps onto the sibling lane, the first occurrence only.
            target_url = override_base.trim_end_matches('/').replacen("/chat/completions", "/systemone", 1);
        } else if !override_base.is_empty() {
            target_url = build_systemone_url(
                override_base,
                config.systemone_url.unwrap_or_default(),
                config.systemone_path.unwrap_or_default(),
            );
        }
        let account_id = data
            .pointer("/providerSpecificData/accountId")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .or_else(|| std::env::var("CLOUDFLARE_ACCOUNT_ID").ok())
            .unwrap_or_default();
        if target_url.contains("/chat/completions") {
            target_url = target_url.replace("/chat/completions", "/systemone");
        } else if !target_url.contains("/ai/run/") && !target_url.ends_with("/systemone") {
            target_url = format!("{}/systemone", target_url.trim_end_matches('/'));
        }
        target_url = target_url.replace("{accountId}", &account_id);
        target_url = target_url.replace("{model}", model);
    }
    if target_url.contains("{model}") {
        target_url = target_url.replace("{model}", model);
    }
    let mut body = if kind == "webSearch" && method == "GET" {
        body.to_vec()
    } else if content_type.to_ascii_lowercase().starts_with("multipart/form-data") {
        super::forward::replace_multipart_model(body, content_type, model)
    } else {
        rewrite_model(body, model)
    };
    if kind == "systemone" {
        body = rewrite_systemone_model(state, &body, &connection.provider, model);
    }
    target_url = if custom_node.is_some() {
        let base = data.pointer("/providerSpecificData/baseUrl").and_then(Value::as_str).unwrap_or(override_base);
        if base.trim().is_empty() {
            return (error(StatusCode::BAD_REQUEST, "this provider has no base URL"), false, None);
        }
        super::embeddings::custom_node_url(base)
    } else if kind == "embedding"
        && busbar_providers::models::resolve_provider_alias(&connection.provider) == "gemini"
    {
        // Gemini serves embeddings only on its OpenAI-compatible surface; the generic lane
        // builder would dial `…/v1/embeddings` or double a stored `/embeddings` suffix.
        super::embeddings::gemini_openai_embeddings_url(if override_base.trim().is_empty() {
            config.base_url.unwrap_or_default()
        } else {
            override_base
        })
    } else {
        super::forward::lane_url(&target_url, &connection.provider, kind)
    };
    let mapped = if kind == "webSearch" {
        match super::search_providers::mapped_search(&connection.provider, &target_url, credential, &data, &body) {
            Ok(mapped) => mapped,
            Err(search_error) => return (error(StatusCode::BAD_REQUEST, search_error.to_string()), false, None),
        }
    } else {
        None
    };
    let search_mapped = mapped.is_some();
    if let Some((url, mapped)) = mapped {
        target_url = url;
        body = mapped;
    } else if kind == "webSearch" && method == "GET" {
        match super::search_providers::get_search_url(&connection.provider, &target_url, body.as_slice()) {
            Ok(url) => target_url = url,
            Err(search_error) => return (error(StatusCode::BAD_REQUEST, search_error.to_string()), false, None),
        }
        body.clear();
    }
    let mut fetch_format = None;
    if kind == "webFetch" {
        let request: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        let url = request.get("url").and_then(Value::as_str).unwrap_or_default().to_owned();
        let format = request.get("format").and_then(Value::as_str).unwrap_or("markdown").trim().to_ascii_lowercase();
        match connection.provider.as_str() {
            "jina-reader" | "jina" if !matches!(format.as_str(), "markdown" | "text" | "html") => return (error(StatusCode::BAD_REQUEST, "Unsupported format for jina-reader. Supported: markdown, text, html"), false, None),
            "tavily" if !matches!(format.as_str(), "markdown" | "text") => return (error(StatusCode::BAD_REQUEST, "Unsupported format for tavily. Supported: markdown, text"), false, None),
            _ => {}
        }
        match connection.provider.as_str() {
            "ollama" | "jina-reader" | "jina" => body = serde_json::to_vec(&json!({"url":url})).unwrap_or_default(),
            "tavily" => body = serde_json::to_vec(&json!({"urls":[url],"extract_depth":"basic","format":format})).unwrap_or_default(),
            "keenable" if method == "GET" => {
                let Ok(mut endpoint) = url::Url::parse(&target_url) else { return (error(StatusCode::BAD_REQUEST, "invalid fetch URL"), false, None) };
                endpoint.query_pairs_mut().append_pair("url", &url);
                if request.get("format").and_then(Value::as_str).is_some_and(|value| !value.is_empty()) {
                    endpoint.query_pairs_mut().append_pair("format", &format);
                }
                target_url = endpoint.into();
                body.clear();
            }
            _ => {}
        }
        if matches!(connection.provider.as_str(), "jina-reader" | "jina") { fetch_format = Some(format); }
    }
    if kind == "webFetch" && !super::guard::private_networking_allowed()
        && data.get("allowPrivateNetworking").and_then(Value::as_bool) != Some(true)
    {
        let payload: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        if let Some(url) = payload.get("url").and_then(Value::as_str)
            && super::guard::assert_public_url(url).await.is_err()
        {
            return (error(StatusCode::FORBIDDEN, "private IP blocked by SSRF protection"), false, None);
        }
    }
    if kind == "webSearch" && connection.provider == "keenable" {
        let request: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        if let Some(query) = request.get("query").and_then(Value::as_str) {
            body = serde_json::to_vec(&json!({"query":query})).unwrap_or_default();
        }
    }
    let allow_private = data.get("allowPrivateNetworking").and_then(Value::as_bool) == Some(true);
    let reach = Reach::for_connection(allow_private, config.local_by_design);
    if reach != Reach::Private {
        let literal = url::Url::parse(&target_url).map_err(|parse| parse.to_string()).and_then(|url| check_literal_host(&url, reach));
        if let Err(message) = literal { return (error(StatusCode::FORBIDDEN, message), false, None); }
    }
    // A local-by-design provider (ollama) is vetted by the loopback-only dial guard instead.
    if !allow_private
        && !config.local_by_design
        && let Err(message) = super::forward::validate_target_url(&target_url).await
    {
        return (error(StatusCode::FORBIDDEN, message), false, None);
    }
    if kind == "webFetch" && !allow_private {
        let payload: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        if let Some(url) = payload.get("url").and_then(Value::as_str)
            && let Err(message) = super::forward::validate_target_url(url).await
        { return (error(StatusCode::FORBIDDEN, message), false, None); }
    }
    crate::media::meter::note_connection(connection);
    let client = match connection_client(state, &connection.provider, &data, config.local_by_design, &target_url) {
        Ok(client) => client,
        Err(message) => return (error(StatusCode::BAD_GATEWAY, message), true, None),
    };
    let mut request = match method {
        "GET" => client.get(&target_url),
        "PUT" => client.put(&target_url).body(rewrite_model(&body, model)),
        "DELETE" => client.delete(&target_url),
        // Keenable rejects unknown params, so its search body stays query-only (no model rewrite), and
        // a mapped body is complete.
        _ if search_mapped || (kind == "webSearch" && connection.provider == "keenable") => client.post(&target_url).body(body.clone()),
        // Already carries the upstream model id; the rewrite below would put the listed one back.
        _ if kind == "systemone" => client.post(&target_url).body(body.clone()),
        _ => client.post(&target_url).body(if content_type.to_ascii_lowercase().starts_with("multipart/form-data") { super::forward::replace_multipart_model(&body, content_type, model) } else { rewrite_model(&body, model) }),
    };
    if let Ok(value) = header::HeaderValue::from_str(content_type) { request = request.header(header::CONTENT_TYPE, value); }
    if let Some(format) = fetch_format.as_deref() && let Ok(value) = header::HeaderValue::from_str(format) { request = request.header("x-respond-with", value); }
    // Go `tryJSONMediaLaneConn`: the Copilot embeddings endpoint is authenticated by the short-lived
    // token, set in place of the stored credential, for the GitHub provider only.
    let copilot_token = (kind == "embedding" && registry::resolve_alias(&connection.provider) == "github")
        .then(|| data.pointer("/providerSpecificData/copilotToken").and_then(Value::as_str))
        .flatten()
        .filter(|token| !token.is_empty());
    // Google's custom search takes the key in the URL only.
    if let Some(name) = config.auth_header && !credential.is_empty() && connection.provider != "google-pse" {
        let value = match (copilot_token, config.auth_scheme.unwrap_or(AuthScheme::Bearer)) {
            (Some(token), _) => format!("Bearer {token}"),
            (None, AuthScheme::Bearer) => format!("Bearer {credential}"),
            (None, AuthScheme::Raw) => credential.to_owned(),
        };
        request = request.header(name, value);
    }
    for (name, value) in config.static_headers { request = request.header(*name, *value); }
    if config.computed_headers == Some(registry::ComputedHeaders::GitHubCopilotChat) {
        for (name, value) in registry::github_copilot_chat_headers("", "") {
            if !name.eq_ignore_ascii_case("content-type") { request = request.header(name, value); }
        }
    }
    if kind == "systemone" && matches!(connection.provider.as_str(), "opencode" | "opencode-zen") {
        // One stable session per provider+connection (a separate namespace from the chat lanes): a fresh
        // session per request drains the free tier's egress budget and surfaces as 429.
        request = request.header(
            "x-opencode-session",
            busbar_executor::stable_opencode_session_id(&format!("media:{}:conn:{}", connection.provider, connection.id)),
        );
    }
    for (name, value) in client_headers {
        if FORWARDED_HEADERS.contains(&name.as_str()) {
            request = request.header(name, value);
        }
    }
    let jina_search = kind == "webSearch" && connection.provider == "jina-reader";
    if jina_search {
        // `headers` replaces the caller's Accept. Without no-content Jina fetches every result page.
        request = request.headers(header::HeaderMap::from_iter([
            (header::ACCEPT, header::HeaderValue::from_static("application/json")),
            (header::HeaderName::from_static("x-respond-with"), header::HeaderValue::from_static("no-content")),
        ]));
    }
    match request.send().await {
        Err(_) => (error(StatusCode::BAD_GATEWAY, "upstream request failed"), true, None),
        Ok(response) => {
            let status = StatusCode::from_u16(response.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
            let headers = response.headers().clone();
            if status.is_client_error() || status.is_server_error() {
                let bytes = match response.bytes().await { Ok(bytes) => bytes, Err(_) => return (error(StatusCode::BAD_GATEWAY, "upstream response read failed"), true, None) };
                let message = String::from_utf8_lossy(&bytes[..bytes.len().min(500)]).into_owned();
                let classification = busbar_providers::errors::classify_error_for_provider(status.as_u16(), &message, 0, &connection.provider, Some(&bytes));
                let can_retry = classification.should_fallback && !(kind == "video" && status.is_server_error());
                let lock = can_retry.then(|| (connection.id.clone(), classification.cooldown_ms.div_ceil(1000).max(1) as i64, classification.new_backoff_level as i64));
                return (upstream_response(status, &headers, bytes), can_retry, lock);
            }
            let lock_model = if kind == "webSearch" { format!("websearch:{}", connection.provider) } else { model.to_owned() };
            crate::media::stt::finish_success(state, connection, &lock_model);
            if kind == "systemone" || kind == "webFetch" || jina_search {
                let bytes = match response.bytes().await {
                    Ok(bytes) if kind == "systemone" => unwrap_systemone_result(bytes),
                    Ok(bytes) if jina_search => super::web_response::normalize_jina_search(bytes),
                    Ok(bytes) => super::web_response::normalize_fetch_response(&connection.provider, bytes),
                    Err(_) => return (error(StatusCode::BAD_GATEWAY, "upstream response read failed"), true, None),
                };
                (upstream_response(status, &headers, bytes), false, None)
            } else {
                (streaming_response(response), false, None)
            }
        }
    }
}

/// The first `cap` bytes of a response body (Go `io.LimitReader`): the rest is never read.
pub(super) async fn read_capped(mut response: reqwest::Response, cap: usize) -> reqwest::Result<Vec<u8>> {
    let mut out = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        let room = cap - out.len();
        out.extend_from_slice(&chunk[..chunk.len().min(room)]);
        if out.len() >= cap {
            break;
        }
    }
    Ok(out)
}

/// Connection data with an expired (or, when `force`, any) OAuth token refreshed
/// and persisted by the shared refresh entry. A failed refresh leaves the stored data untouched.
pub(super) async fn refreshed_data(
    state: &ApiState,
    connection: &ProviderConnection,
    force: bool,
) -> Value {
    let data: Value = serde_json::from_str(&connection.data).unwrap_or(Value::Null);
    let mode = if force {
        busbar_chat::service::RefreshMode::Forced {
            rejected_access_token: data
                .get("accessToken")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
        }
    } else {
        busbar_chat::service::RefreshMode::Expired { lead_seconds: 0 }
    };
    match busbar_chat::service::refresh_oauth_connection(&state.chat, &connection.id, mode).await {
        Ok(Some(row)) => serde_json::from_str(&row.data).unwrap_or(data),
        Ok(None) => data,
        Err(error) => {
            tracing::warn!(
                connection = %connection.id,
                error = %busbar_chat::service::refresh_failure_message(&connection.provider, &error),
                "media token refresh failed"
            );
            data
        }
    }
}

/// The client a media call to `target_url` leaves by: the connection's own proxy pool, its legacy
/// proxy, or the provider-level pool (Go `GetClientForConnection`). A pool that cannot serve
/// refuses the call: sending it direct would publish the host's real address, which is what the
/// assignment exists to prevent. An edge relay is dialled in place of the target, with the real
/// URL named in the relay headers.
pub(crate) fn connection_client(
    state: &ApiState,
    provider: &str,
    data: &Value,
    local_by_design: bool,
    target_url: &str,
) -> Result<EgressClient, String> {
    let reach = Reach::for_connection(
        data.get("allowPrivateNetworking").and_then(Value::as_bool) == Some(true),
        local_by_design,
    );
    let egress = busbar_chat::egress::resolve_call_egress(&state.repo, provider, &data.to_string(), target_url)
        .map_err(|refusal| refusal.message())?;
    match egress.route {
        busbar_chat::egress::Route::Direct => Ok(EgressClient::direct(guarded_client(reach))),
        busbar_chat::egress::Route::Proxy { url, .. } => {
            let proxy = reqwest::Proxy::all(&url).map_err(|_| "the assigned proxy cannot be dialed".to_owned())?;
            reqwest::Client::builder()
                .proxy(proxy)
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map(EgressClient::direct)
                .map_err(|error| format!("the assigned proxy cannot be dialed: {error}"))
        }
        busbar_chat::egress::Route::Relay { url } => reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map(|client| EgressClient::new(client, Some(url)))
            .map_err(|error| format!("the assigned edge relay cannot be dialed: {error}")),
    }
}

fn streaming_response(response: reqwest::Response) -> Response {
    let status = StatusCode::from_u16(response.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let headers = response.headers().clone();
    let mut output = Response::new(Body::from_stream(response.bytes_stream()));
    *output.status_mut() = status;
    for (name, value) in &headers {
        if !matches!(name, &header::CONTENT_LENGTH | &header::TRANSFER_ENCODING | &header::CONNECTION | &header::CONTENT_ENCODING) { output.headers_mut().append(name, value.clone()); }
    }
    output
}

fn build_systemone_url(override_url: &str, cfg_url: &str, cfg_path: &str) -> String {
    let base = override_url.trim().trim_end_matches('/');
    if base.is_empty() { return cfg_url.to_owned(); }
    if base.ends_with("/systemone") { return base.to_owned(); }
    if cfg_path.is_empty() { return format!("{base}/systemone"); }
    let path = cfg_path.trim_end_matches('/');
    if base.ends_with(path) { return base.to_owned(); }
    let prefix = path.rsplit_once('/').map_or("", |(prefix, _)| prefix);
    if !prefix.is_empty() && base.ends_with(prefix) { return format!("{base}{}", &path[prefix.len()..]); }
    format!("{base}{path}")
}

/// A custom model may be listed under its own id and served upstream under another.
fn rewrite_systemone_model(state: &ApiState, body: &[u8], provider: &str, model: &str) -> Vec<u8> {
    let custom = state
        .repo
        .get_custom_models()
        .unwrap_or_default()
        .into_iter()
        .find(|row| {
            row.model_type == "systemone"
                && row.id == model
                && busbar_providers::registry::resolve_alias(&row.provider_alias) == provider
                && !row.upstream_model_id.trim().is_empty()
        });
    let model = custom.map_or_else(
        || busbar_providers::models::provider_model_upstream_id(provider, model),
        |row| row.upstream_model_id.trim().to_owned(),
    );
    let Ok(mut value) = serde_json::from_slice::<Value>(body) else { return body.to_vec() };
    if let Some(object) = value.as_object_mut() { object.insert("model".into(), Value::String(model)); }
    serde_json::to_vec(&value).unwrap_or_else(|_| body.to_vec())
}

fn unwrap_systemone_result(body: bytes::Bytes) -> bytes::Bytes {
    let Ok(mut value) = serde_json::from_slice::<Value>(&body) else { return body };
    if value.get("answers").is_some_and(|answers| !answers.is_null()) { return body; }
    let Some(result) = value.get_mut("result").and_then(Value::as_object_mut) else { return body };
    if !result.get("answers").is_some_and(|answers| !answers.is_null()) { return body; }
    serde_json::to_vec(&Value::Object(std::mem::take(result))).map_or(body.clone(), bytes::Bytes::from)
}

fn rewrite_model(body: &[u8], model: &str) -> Vec<u8> { crate::handlerutil::update_model_in_body(body, model) }

fn upstream_response(status: StatusCode, headers: &HeaderMap, body: bytes::Bytes) -> Response {
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = status;
    for (name, value) in headers {
        if !matches!(name, &header::CONTENT_LENGTH | &header::TRANSFER_ENCODING | &header::CONNECTION) { response.headers_mut().append(name, value.clone()); }
    }
    response
}

fn error(status: StatusCode, message: impl Into<String>) -> Response {
    let message = message.into();
    let (kind, code) = match status {
        StatusCode::BAD_REQUEST => ("invalid_request_error", "bad_request"),
        StatusCode::UNAUTHORIZED => ("authentication_error", "invalid_api_key"),
        StatusCode::NOT_FOUND => ("invalid_request_error", "model_not_found"),
        StatusCode::FORBIDDEN => ("permission_error", "insufficient_quota"),
        StatusCode::BAD_GATEWAY => ("server_error", "bad_gateway"),
        _ => ("server_error", "internal_server_error"),
    };
    (status, Json(json!({"error":{"message":message,"type":kind,"code":code}}))).into_response()
}

#[cfg(test)]
mod tests {
    use super::{build_systemone_url, rewrite_model};
    use crate::{ApiState, media::forward_conn};
    use axum::http::{HeaderMap, StatusCode};
    use busbar_auth::token_refresh::NoRefresher;
    use busbar_db::{Db, repo::{Obj, Repo}, schema::ensure_core_schema};
    use serde_json::Value;
    use std::sync::Arc;

    // go: internal/handlers/media/media_systemone_url_test.go::TestBuildSystemoneURL
    #[test]
    fn derives_systemone_url_without_duplicate_registry_prefixes() {
        const LOCAL_URL: &str = "http://localhost:11434/v1/systemone";
        const LOCAL_PATH: &str = "/v1/systemone";
        for (override_url, cfg_url, cfg_path, expected) in [
            ("", LOCAL_URL, LOCAL_PATH, LOCAL_URL),
            ("http://localhost:11434", LOCAL_URL, LOCAL_PATH, "http://localhost:11434/v1/systemone"),
            ("http://localhost:11434/", LOCAL_URL, LOCAL_PATH, "http://localhost:11434/v1/systemone"),
            ("http://localhost:11434/v1", LOCAL_URL, LOCAL_PATH, "http://localhost:11434/v1/systemone"),
            ("http://localhost:11434/v1/", LOCAL_URL, LOCAL_PATH, "http://localhost:11434/v1/systemone"),
            ("http://localhost:11434/v1/systemone", LOCAL_URL, LOCAL_PATH, "http://localhost:11434/v1/systemone"),
            ("http://localhost:11434/v1/systemone/", LOCAL_URL, LOCAL_PATH, "http://localhost:11434/v1/systemone"),
            ("https://proxy.example/custom", "https://x/y", "", "https://proxy.example/custom/systemone"),
            ("https://proxy.example/custom/systemone", "https://x/y", "", "https://proxy.example/custom/systemone"),
            ("https://proxy.example/custom", "https://x/v1/systemone", "/v1/systemone", "https://proxy.example/custom/v1/systemone"),
        ] {
            assert_eq!(build_systemone_url(override_url, cfg_url, cfg_path), expected);
        }
    }

    #[test]
    fn rewrites_only_json_model_field() {
        let body = br#"{"model":"old","input":"payload old"}"#;
        let value = serde_json::from_slice::<Value>(&rewrite_model(body, "new")).unwrap();
        assert_eq!(value["model"], "new");
        assert_eq!(value["input"], "payload old");
    }

    /// A loopback HTTP server that records the head of its last request (lowercased) and answers 200.
    async fn recording_server() -> (String, Arc<std::sync::Mutex<String>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(std::sync::Mutex::new(String::new()));
        let record = seen.clone();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut buffer = vec![0; 8192];
                let read = stream.read(&mut buffer).await.unwrap_or(0);
                *record.lock().unwrap() = String::from_utf8_lossy(&buffer[..read]).to_lowercase();
                let _ = stream
                    .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok")
                    .await;
            }
        });
        (url, seen)
    }

    fn bound_connection(state: &ApiState, kind: &str, proxy_url: &str) -> Value {
        let pool = serde_json::json!({"name": "egress-pool", "proxyUrl": proxy_url, "type": kind});
        let id = state.repo.insert_proxy_pool(pool.as_object().unwrap()).unwrap();
        serde_json::json!({"apiKey": "test", "proxyPoolId": id})
    }

    #[tokio::test]
    async fn media_call_on_a_relay_pool_leaves_through_the_relay() {
        let (_dir, state) = crate::media::test_support::state();
        let (relay, seen) = recording_server().await;
        let data = bound_connection(&state, "vercel", &relay);
        let target = "https://provider.invalid/v1/audio/speech?fmt=mp3";
        let client = forward_conn::connection_client(&state, "openai", &data, false, target).unwrap();
        let response = client.post(target).body("payload").send().await.unwrap();
        assert_eq!(response.status(), 200);
        let head = seen.lock().unwrap().clone();
        assert!(head.starts_with("post / http/1.1"), "{head}");
        assert!(head.contains("x-relay-target: https://provider.invalid"), "{head}");
        assert!(head.contains("x-relay-path: /v1/audio/speech?fmt=mp3"), "{head}");
    }

    #[tokio::test]
    async fn media_call_on_a_proxy_pool_leaves_through_the_proxy() {
        let (_dir, state) = crate::media::test_support::state();
        let (proxy, seen) = recording_server().await;
        let data = bound_connection(&state, "http", &proxy);
        let target = "http://provider.invalid/v1/audio/speech";
        let client = forward_conn::connection_client(&state, "openai", &data, false, target).unwrap();
        client.post(target).body("payload").send().await.unwrap();
        let head = seen.lock().unwrap().clone();
        assert!(head.starts_with("post http://provider.invalid/v1/audio/speech http/1.1"), "{head}");
        assert!(!head.contains("x-relay-target"), "{head}");
    }

    #[tokio::test]
    async fn iso_gateway_credentials_never_reach_the_provider() {
        let (_dir, state) = crate::media::test_support::state();
        let (upstream, seen) = recording_server().await;
        crate::media::test_support::seed_connection(&state, "hdr", "openai", "apikey", 1, serde_json::json!({"apiKey": "sk-provider", "allowPrivateNetworking": true}));
        let connection = state.repo.get_provider_connection_by_id("hdr").unwrap().unwrap();
        let mut headers = HeaderMap::new();
        for (name, value) in [("authorization", "Bearer gw-secret"), ("x-api-key", "gw-secret"), ("x-goog-api-key", "gw-secret"), ("x-9r-cli-token", "cli-secret"), ("x-9r-password", "pw-secret"), ("cookie", "s=cookie-secret"), ("user-agent", "client-sdk/1"), ("openai-organization", "org-1")] {
            headers.insert(name, value.parse().unwrap());
        }
        let (response, ..) = forward_conn::attempt(&state, &connection, br#"{"model":"x"}"#, "application/json", "x", "embedding", &format!("{upstream}/v1/embeddings"), "POST", &headers).await;
        assert_eq!(response.status(), 200);
        let head = seen.lock().unwrap().clone();
        assert!(!head.contains("secret"), "{head}");
        assert!(head.contains("authorization: bearer sk-provider"), "{head}");
        assert!(head.contains("user-agent: client-sdk/1") && head.contains("openai-organization: org-1"), "{head}");
    }

    #[tokio::test]
    async fn iso_unreadable_connection_row_is_named_not_quoted() {
        let (_dir, state) = crate::media::test_support::state();
        crate::media::test_support::seed_connection(&state, "bad-row", "openai", "apikey", 1, serde_json::json!({"apiKey": "sk-owner-secret", "proxyPoolId": null}));
        let Err(error) = state.chat.get_best_connection("openai", "", &[], "x", &Default::default()) else { panic!("unreadable row") };
        assert!(!error.0.contains("sk-owner-secret"), "{}", error.0);
        assert!(error.0.contains("bad-row"), "{}", error.0);
    }

    #[tokio::test]
    async fn refuses_private_vendor_target_before_request() {
        let _closed = crate::media::guard::test_override::force(false);
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(dir.path().join("api.sqlite")).unwrap();
        ensure_core_schema(&db).unwrap();
        let repo = Arc::new(Repo::new(db.clone()));
        let mut data = Obj::new();
        data.insert("baseUrl".into(), serde_json::json!("http://127.0.0.1:11434/v1"));
        data.insert("apiKey".into(), serde_json::json!("test"));
        repo.create_provider_connection("media-ssrf", "openai", "apikey", "ssrf", Some(1), &data).unwrap();
        let state = ApiState::from(crate::ApiParts {
            config: Arc::new(busbar_core::config::Config::isolated()), db: db.clone(), repo: repo.clone(),
            auth: busbar_auth::AuthState { repo: repo.clone(), jwt_secret: Arc::from("test"), cli_token: Arc::from("test"), initial_password: None },
            http: reqwest::Client::new(), token_refresher: Arc::new(NoRefresher),
            process_runner: crate::system::process::default_runner(), chat: busbar_chat::ChatState::new(db, repo),
            console_log: crate::system::install_console_log(), shutdown: tokio::sync::broadcast::channel(1).0,
            draining: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        });
        let connection = state.repo.get_provider_connection_by_id("media-ssrf").unwrap().unwrap();
        let (response, retry, lock) = forward_conn::attempt(&state, &connection, br#"{"model":"x"}"#, "application/json", "x", "embedding", "https://api.openai.com/v1/embeddings", "POST", &HeaderMap::new()).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert!(!retry);
        assert!(lock.is_none());
    }
}
