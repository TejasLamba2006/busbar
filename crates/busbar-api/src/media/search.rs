use crate::ApiState;
use axum::{
    Json, Router,
    body::Body,
    extract::State,
    http::{Request, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};
use serde_json::{Value, json};

pub fn routes() -> Router<ApiState> {
    Router::new()
        .route("/embeddings", post(embeddings))
        .route("/v1/embeddings", post(embeddings))
        .route("/multimodal-embeddings", post(embeddings))
        .route("/v1/multimodal-embeddings", post(embeddings))
        .route("/rerank", post(rerank))
        .route("/v1/rerank", post(rerank))
        .route("/search", post(search))
        .route("/v1/search", post(search))
        .route("/scrape", post(scrape))
        .route("/v1/scrape", post(scrape))
        .route("/web/fetch", post(web_fetch))
        .route("/v1/web/fetch", post(web_fetch))
}

pub fn dashboard_routes() -> Router<ApiState> {
    Router::new()
}

async fn embeddings(State(state): State<ApiState>, request: Request<Body>) -> Response {
    super::forward::forward_request(&state, request, "embedding", |provider, config| {
        let base = config.base_url?;
        let url = if provider == "ollama-local" {
            super::embeddings::ollama_embedding_url(base)
        } else {
            super::embeddings::embedding_url(base)
        };
        Some((std::borrow::Cow::Owned(url), "POST"))
    })
    .await
}

async fn rerank(State(state): State<ApiState>, request: Request<Body>) -> Response {
    super::forward::forward_request(&state, request, "rerank", |_, config| {
        let base = config.base_url?;
        Some((
            std::borrow::Cow::Owned(super::embeddings::rerank_url(base)),
            "POST",
        ))
    })
    .await
}
async fn search(State(state): State<ApiState>, request: Request<Body>) -> Response {
    let model = default_search_model(&state, &request);
    let request = match default_model(request, model.as_deref()).await {
        Ok(request) => request,
        Err(response) => return response,
    };
    super::forward::forward_request(&state, request, "webSearch", |_, config| search_lane_url(config))
        .await
}

/// Go `HandleSearch`: the registry's dedicated `SearchURL` wins over the lane derived from the
/// base URL; the registry also picks the HTTP method.
pub(super) fn search_lane_url(
    config: &busbar_providers::registry::ProviderConfig,
) -> Option<(std::borrow::Cow<'static, str>, &'static str)> {
    let url = config.search_url.map(std::borrow::Cow::Borrowed).or_else(|| {
        super::forward::base_lane_url(config, "/v1/search").map(|(url, _)| url)
    })?;
    Some((
        url,
        match config.search_method {
            Some(busbar_providers::registry::HttpMethod::Get) => "GET",
            _ => "POST",
        },
    ))
}

async fn scrape(State(state): State<ApiState>, request: Request<Body>) -> Response {
    let model = default_combo(&state, "fetch-combo", "webFetch", "jina-reader");
    let request = match default_model(request, Some(&model)).await {
        Ok(request) => request,
        Err(response) => return response,
    };
    super::forward::forward_request(&state, request, "webFetch", |_, config| {
        let url = config.fetch_url.map(std::borrow::Cow::Borrowed).or_else(|| {
            super::forward::base_lane_url(config, "/v1/scrape").map(|(url, _)| url)
        })?;
        Some((
            url,
            match config.fetch_method {
                Some(busbar_providers::registry::HttpMethod::Get) => "GET",
                _ => "POST",
            },
        ))
    })
    .await
}

async fn web_fetch(State(state): State<ApiState>, request: Request<Body>) -> Response {
    let (parts, body) = request.into_parts();
    let body = match axum::body::to_bytes(body, 1 << 20).await {
        Ok(body) => body,
        Err(_) => return error(StatusCode::BAD_REQUEST, "missing or invalid url"),
    };
    let payload: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(_) => return error(StatusCode::BAD_REQUEST, "missing or invalid url"),
    };
    let target = payload
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or_default();
    match url::Url::parse(target) {
        Ok(parsed)
            if matches!(parsed.scheme(), "http" | "https") && parsed.host_str().is_some() => {}
        _ => return error(StatusCode::BAD_REQUEST, "invalid url format"),
    }
    if target_private(target).await {
        return (StatusCode::FORBIDDEN, Json(json!({"error":{"message":"private IP blocked by SSRF protection","type":"permission_denied","code":"address_forbidden"}}))).into_response();
    }
    let request = Request::from_parts(parts, Body::from(body));
    super::forward::forward_request(&state, request, "webFetch", |_, config| {
        Some((
            std::borrow::Cow::Borrowed(config.fetch_url?),
            match config.fetch_method {
                Some(busbar_providers::registry::HttpMethod::Get) => "GET",
                _ => "POST",
            },
        ))
    })
    .await
}

async fn default_model(request: Request<Body>, model: Option<&str>) -> Result<Request<Body>, Response> {
    let (mut parts, body) = request.into_parts();
    let body = axum::body::to_bytes(body, 10 * 1024 * 1024)
        .await
        .map_err(|_| error(StatusCode::PAYLOAD_TOO_LARGE, "media body exceeds 10MB"))?;
    let mut payload: Value = serde_json::from_slice(&body)
        .map_err(|_| error(StatusCode::BAD_REQUEST, "invalid request body"))?;
    if payload
        .get("model")
        .and_then(Value::as_str)
        .is_none_or(|value| {
            value.is_empty() || matches!(value, "default" | "web" | "webSearch" | "fetch" | "scrape")
        })
        && let Some(object) = payload.as_object_mut()
    {
        let model = model.ok_or_else(|| error(StatusCode::BAD_REQUEST, NO_SEARCH_ACCOUNT))?;
        object.insert("model".into(), Value::String(model.to_owned()));
        parts.extensions.insert(super::forward::DefaultedModel);
    }
    let body = serde_json::to_vec(&payload)
        .map_err(|_| error(StatusCode::BAD_REQUEST, "invalid request body"))?;
    parts.headers.remove(axum::http::header::CONTENT_LENGTH);
    Ok(Request::from_parts(parts, Body::from(body)))
}

const NO_SEARCH_ACCOUNT: &str =
    "no model given and no search account to fall back on: add an account of a search provider, or name a model";

/// The model of a search that names none: the search combo, else the first account of a provider
/// that only searches. A provider that also chats needs a model name, so it is never guessed.
fn default_search_model(state: &ApiState, request: &Request<Body>) -> Option<String> {
    use busbar_providers::registry::{ServiceKind, get_metadata};
    let combo = default_combo(state, "search-combo", "webSearch", "");
    if !combo.is_empty() {
        return Some(combo);
    }
    let key = request.extensions().get::<busbar_auth::AuthenticatedApiKey>().map(|key| &key.0);
    let memo = state.scoped(key).chat.request_memo();
    state
        .repo
        .provider_connections_for_request(&memo, "", true)
        .ok()?
        .into_iter()
        .filter(|connection| {
            get_metadata(&connection.provider).is_some_and(|meta| {
                meta.service_kinds.contains(&ServiceKind::WebSearch) && !meta.service_kinds.contains(&ServiceKind::Llm)
            })
        })
        // Not `updatedAt`, which moves with use: the same account answers every time.
        .min_by_key(|connection| (connection.priority.unwrap_or(i64::MAX), connection.created_at.clone()))
        .map(|connection| connection.provider)
}

pub(super) fn default_combo(
    state: &ApiState,
    preferred: &str,
    kind: &str,
    fallback: &str,
) -> String {
    state
        .repo
        .get_combo_by_name(preferred)
        .ok()
        .flatten()
        .filter(|combo| !combo.models.is_empty())
        .map(|combo| combo.name)
        .or_else(|| {
            state
                .repo
                .get_combos()
                .ok()?
                .into_iter()
                .find(|combo| combo.kind.as_deref() == Some(kind) && !combo.models.is_empty())
                .map(|combo| combo.name)
        })
        .unwrap_or_else(|| fallback.to_owned())
}

async fn target_private(raw_url: &str) -> bool {
    let Ok(url) = url::Url::parse(raw_url) else {
        return true;
    };
    let Some(host) = url.host_str() else {
        return true;
    };
    if super::guard::private_networking_allowed() {
        return false;
    }
    if let Some(address) = busbar_resilience::netguard::parse_ip(host) {
        return busbar_resilience::netguard::is_private_ip(address);
    }
    tokio::net::lookup_host((host, url.port_or_known_default().unwrap_or(443)))
        .await
        .is_ok_and(|addresses| addresses.into_iter().any(|address| {
            busbar_resilience::netguard::is_private_ip(address.ip())
        }))
}

fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({"error":{"message":message,"type":"invalid_request_error","code":"bad_request"}}))).into_response()
}

#[cfg(test)]
mod search_lane_tests {
    use busbar_providers::registry::{HttpMethod, ProviderConfig};

    use super::search_lane_url;

    // go: internal/handlers/media/extras_endpoints_test.go::TestHandleSearch_HonorsSearchURL
    #[test]
    fn dedicated_search_url_wins_over_the_base_derived_lane() {
        let config = ProviderConfig {
            base_url: Some("http://upstream.example/v1"),
            search_url: Some("http://upstream.example/search"),
            ..ProviderConfig::EMPTY
        };
        assert_eq!(search_lane_url(&config).unwrap(), ("http://upstream.example/search".into(), "POST"));
        let base_only = ProviderConfig { search_url: None, ..config };
        assert_eq!(search_lane_url(&base_only).unwrap().0, "http://upstream.example/v1/search");
        let get = ProviderConfig { search_method: Some(HttpMethod::Get), ..config };
        assert_eq!(search_lane_url(&get).unwrap().1, "GET");
    }
}
