use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::post,
};
use busbar_providers::registry;
use serde_json::{Value, json};

use crate::ApiState;

pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route("/systemone", post(systemone))
        .route("/v1/systemone", post(systemone))
}

/// `endpoint` is the gateway route Go forwards for (`/v1/videos/generations`, `.../edits`,
/// `.../extensions`). Only generations have a registry lane URL; edits and extensions are
/// served under the provider's base URL at their own path, never at `/generations`.
pub(crate) async fn video_request(
    state: &ApiState,
    request: axum::extract::Request,
    endpoint: &'static str,
) -> Response {
    forward_request(state, request, "video", |_, config| {
        if endpoint != "/v1/videos/generations" {
            return None;
        }
        // Go `mediaForwardURL`: the registry URL names the video collection, jobs are created under `/generations`.
        let url = config.video_url?;
        Some((
            if url.ends_with("/generations") {
                std::borrow::Cow::Borrowed(url)
            } else {
                std::borrow::Cow::Owned(format!("{}/generations", url.trim_end_matches('/')))
            },
            "POST",
        ))
    })
    .await
}

/// The gateway route a video request arrived on, in Go's `/v1/...` spelling.
fn video_lane(endpoint_path: &str) -> &'static str {
    if endpoint_path.ends_with("/videos/edits") {
        "/v1/videos/edits"
    } else if endpoint_path.ends_with("/videos/extensions") {
        "/v1/videos/extensions"
    } else {
        "/v1/videos/generations"
    }
}

pub(crate) async fn systemone(
    State(state): State<ApiState>,
    request: axum::extract::Request,
) -> Response {
    forward_request(&state, request, "systemone", |_, config| {
        Some((std::borrow::Cow::Borrowed(config.systemone_url?), "POST"))
    })
    .await
}

/// The account that accepted a video job, for a caller in this process that polls it later.
/// A response extension, so it never reaches the wire.
#[derive(Clone)]
pub(crate) struct ServedConnection(pub String);

/// Asks the provider of `connection_id` for the state of video job `job` (Busbar
/// `handleVideoGet`). `state` must be scoped to the calling key: a client reaches only the
/// accounts it may use.
pub(crate) async fn video_poll(state: &ApiState, connection_id: &str, job: &str) -> Response {
    let connection = state
        .repo
        .get_provider_connection_by_id(connection_id)
        .ok()
        .flatten()
        .filter(|connection| state.client().is_none_or(|client| connection.in_scope(Some(client))));
    let Some(connection) = connection else {
        return error(StatusCode::NOT_FOUND, "the account that runs this video job is gone");
    };
    let collection = busbar_providers::registry::get(&connection.provider).and_then(|config| {
        match config.video_url {
            Some(url) => Some(url.trim_end_matches('/').trim_end_matches("/generations").to_owned()),
            None => base_lane_url(config, "/v1/videos").map(|(url, _)| url.into_owned()),
        }
    });
    let Some(mut url) = collection.and_then(|collection| url::Url::parse(&collection).ok()) else {
        return error(StatusCode::BAD_REQUEST, "this provider has no video jobs to poll");
    };
    if let Ok(mut segments) = url.path_segments_mut() {
        segments.push(job);
    }
    super::forward_conn::attempt(
        state,
        &connection,
        &[],
        "application/json",
        "",
        "video",
        url.as_str(),
        "GET",
        &HeaderMap::new(),
    )
    .await
    .0
}

/// Marks a request whose model the gateway filled in, so a refusal does not name it.
#[derive(Clone)]
pub(super) struct DefaultedModel;

pub(crate) async fn forward_request(
    state: &ApiState,
    request: axum::extract::Request,
    kind: &str,
    endpoint: impl Fn(
        &str,
        &busbar_providers::registry::ProviderConfig,
    ) -> Option<(std::borrow::Cow<'static, str>, &'static str)>
    + Sync,
) -> Response {
    let (parts, body) = request.into_parts();
    let key = parts
        .extensions
        .get::<busbar_auth::AuthenticatedApiKey>()
        .map(|key| key.0.clone());
    let defaulted = parts.extensions.get::<DefaultedModel>().is_some();
    // A client account reaches its own connections only, however deep the lanes below look.
    let scoped = state.scoped(key.as_ref());
    let state = &scoped;
    // A lane that already resolved this request (image generations) hands its memo down.
    let memo = parts
        .extensions
        .get::<busbar_db::repo::RequestMemo>()
        .cloned()
        .unwrap_or_else(|| state.chat.request_memo());
    let content_type = parts
        .headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("application/json")
        .to_owned();
    let method = parts.method.to_string();
    let headers = parts.headers;
    // The server's path-aware body limit middleware already bounded this body.
    let body = match axum::body::to_bytes(body, usize::MAX).await {
        Ok(body) => body,
        Err(_) => return error(StatusCode::BAD_REQUEST, "failed to read request body"),
    };
    // Access first: a denied key must be answered 403, not told the cap (Go `HandleMediaForward`).
    if let Some(model) = request_model(
        serde_json::from_slice::<Value>(&body).ok().as_ref(),
        &body,
        &content_type,
        kind,
    ) && let Some(response) = model_access_denied(state, &memo, key.as_ref(), kind, model)
    {
        // The operator's default combo is not the caller's to learn.
        return if defaulted && response.status() == StatusCode::FORBIDDEN {
            error(StatusCode::FORBIDDEN, "This API key is not allowed to use this endpoint without naming a model")
        } else {
            response
        };
    }
    // Go `HandleEmbeddings`/`HandleRerank` parse the body themselves and never run the media caps.
    let usage = if matches!(kind, "embedding" | "rerank") {
        if serde_json::from_slice::<Value>(&body).is_err() {
            return error(StatusCode::BAD_REQUEST, "invalid JSON body");
        }
        None
    } else {
        match super::media_caps::measure(&body, &content_type) {
            Ok(usage) => Some(usage),
            Err(response) => return response,
        }
    };
    let mut response = forward(
        state,
        &memo,
        &body,
        &content_type,
        &method,
        &headers,
        parts.uri.path(),
        kind,
        &endpoint,
    )
    .await;
    if let Some(usage) = &usage {
        set_usage_headers(&mut response, usage);
    }
    response
}

/// Gateway-owned request usage; an upstream value for these headers never survives.
pub(super) fn set_usage_headers(response: &mut Response, usage: &super::media_caps::MediaInput) {
    if let Ok(items) = HeaderValue::from_str(&usage.items.to_string()) {
        response.headers_mut().insert("x-media-items", items);
    }
    if let Ok(bytes) = HeaderValue::from_str(&usage.bytes.to_string()) {
        response.headers_mut().insert("x-media-bytes", bytes);
    }
}

#[allow(clippy::too_many_arguments, clippy::type_complexity)] // Request context and endpoint callback stay local to this adapter.
async fn forward(
    state: &ApiState,
    memo: &busbar_db::repo::RequestMemo,
    body: &[u8],
    content_type: &str,
    request_method: &str,
    client_headers: &HeaderMap,
    endpoint_path: &str,
    kind: &str,
    endpoint: &(
         dyn Fn(
        &str,
        &busbar_providers::registry::ProviderConfig,
    ) -> Option<(std::borrow::Cow<'static, str>, &'static str)>
             + Sync
     ),
) -> Response {
    let payload = serde_json::from_slice::<Value>(body).ok();
    let model = request_model(payload.as_ref(), body, content_type, kind);
    let Some(model) = model else {
        return error(StatusCode::BAD_REQUEST, "missing model");
    };
    // The caller was gated once, before the first lane; a combo grants its members.
    let target = match busbar_chat::resolution::resolve_model_for_request(&state.chat, model, memo) {
        Ok(target) => target,
        Err(error) => return super::forward::error(StatusCode::BAD_REQUEST, error.to_string()),
    };

    if !target.combo_models.is_empty() {
        let mut last_response = None;
        for member in &target.combo_models {
            // A multipart body keeps the combo's name unless its field is replaced, which would
            // send every member back through this branch without end.
            let member_body = if content_type.to_ascii_lowercase().starts_with("multipart/form-data") {
                replace_multipart_model(body, content_type, member)
            } else {
                rewrite_model_field(body, member)
            };
            let lane = match kind {
                "image" => super::images::lane_dispatch(state, memo, member, &member_body, client_headers).await,
                "video" => super::images::video_lane_dispatch(state, memo, member, &member_body, client_headers).await,
                _ => None,
            };
            if let Some(response) = lane {
                if response.status().is_success() {
                    return response;
                }
                last_response = Some(response);
                continue;
            }
            let response = Box::pin(forward(
                state,
                memo,
                &member_body,
                content_type,
                request_method,
                client_headers,
                endpoint_path,
                kind,
                endpoint,
            ))
            .await;
            if response.status().is_success() {
                return response;
            }
            last_response = Some(response);
        }
        return last_response
            .unwrap_or_else(|| error(StatusCode::BAD_GATEWAY, "all combo models failed"));
    }
    if kind == "webSearch" && target.provider == "xquik" {
        let pinned_id = client_headers
            .get("x-connection-id")
            .or_else(|| client_headers.get("x-provider-connection-id"))
            .and_then(|value| value.to_str().ok())
            .filter(|value| !value.is_empty());
        let connections = match media_connections_for_request(
            state, memo, &target.provider, kind, &target.model, pinned_id.unwrap_or_default(),
        ) {
            Ok(connections) => connections,
            Err(message) => return error(StatusCode::NOT_FOUND, message),
        };
        for connection in connections {
            let (response, retryable, lock) = super::search_native::attempt_native(
                state, &connection, "xquik", body, client_headers,
            ).await.unwrap_or_else(|| (error(StatusCode::BAD_GATEWAY, "Xquik search lane unavailable"), false, None));
            if let Some((id, seconds, backoff)) = lock && !super::is_probe() {
                let _ = state.repo.lock_connection_model(&id, &format!("websearch:{}", target.provider), seconds, backoff);
            }
            if response.status().is_success() || !retryable || pinned_id.is_some() {
                return response;
            }
        }
        return error(StatusCode::NOT_FOUND, "no active connections for provider: xquik");
    }
    let custom_node = (kind == "embedding").then(|| super::embeddings::custom_node(&target.provider)).flatten();
    let config = match registry::get(&target.provider).or(custom_node) {
        Some(config) => config,
        None => {
            // Go selects a connection before it needs the provider config: no connection is a 404.
            if let Err(message) = media_connections_for_request(
                state, memo, &target.provider, kind, &target.model, "",
            ) {
                return super::forward::error(StatusCode::NOT_FOUND, message);
            }
            return super::forward::error(
                StatusCode::BAD_REQUEST,
                format!("unknown provider: {}", busbar_chat::resolution::public_provider_name(&state.repo, &target.provider)),
            );
        }
    };
    // A provider without a dedicated lane URL serves the lane under its base URL (Go `mediaForwardURL`).
    let lane_fallback = match kind {
        "video" => base_lane_url(config, video_lane(endpoint_path)),
        "systemone" => base_lane_url(config, "/v1/systemone"),
        _ => None,
    };
    // A custom node's address is on its connection.
    let node_url = custom_node.map(|_| (std::borrow::Cow::Borrowed(""), "POST"));
    let Some((configured_url, method)) = endpoint(&target.provider, config).or(lane_fallback).or(node_url)
    else {
        return super::forward::error(
            StatusCode::BAD_REQUEST,
            format!(
                "provider {} does not support this endpoint",
                busbar_chat::resolution::public_provider_name(&state.repo, &target.provider)
            ),
        );
    };
    let mut transformed = body.to_vec();
    if kind == "systemone"
        && endpoint_path.ends_with("systemone")
        && let Err(message) = validate_systemone_payload(&target.provider, &target.model, payload.as_ref())
    {
        return error(StatusCode::BAD_REQUEST, message);
    }
    if kind == "systemone" {
        transformed = rewrite_model_field(
            body,
            &busbar_providers::models::provider_model_upstream_id(&target.provider, &target.model),
        );
    }
    if kind == "embedding" {
        if target.provider == "gemini" {
            transformed = super::embeddings::forward_gemini_dimensions(body);
        } else if target.provider == "ollama-local" {
            transformed = super::embeddings::forward_ollama_dimensions(body);
        } else if target.provider == "github" {
            transformed = super::embeddings::wrap_input(body);
        } else if target.provider == "nvidia"
            && super::embeddings::nvidia_asymmetric_model(&target.model)
        {
            transformed = super::embeddings::forward_nvidia_input_type(body);
        }
    }
    let mut transformed = rewrite_model_field(&transformed, &target.model);
    // xAI rejects a bare-string start frame with 422: shape the image fields for every video job.
    if kind == "video"
        && matches!(
            busbar_providers::models::resolve_provider_alias(&target.provider),
            "xai" | "grok-cli"
        )
    {
        transformed = super::images::format_xai_video_payload(&transformed);
    }
    let body = transformed.as_slice();
    let pinned_id = client_headers
        .get("x-connection-id")
        .or_else(|| client_headers.get("x-provider-connection-id"))
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty())
        .or_else(|| (!target.connection_id.is_empty()).then_some(target.connection_id.as_str()));
    // The selector honours the pin (and falls back to the pool when the pinned account is
    // ineligible), so the list is not filtered again here.
    let connections = match media_connections_for_request(
        state, memo, &target.provider, kind, &target.model, pinned_id.unwrap_or_default(),
    ) {
        Ok(connections) => connections,
        Err(message) => return super::forward::error(StatusCode::NOT_FOUND, message),
    };
    if kind == "webSearch"
        && let Err(message) = validate_target_url(configured_url.as_ref()).await
    {
        return error(StatusCode::FORBIDDEN, message);
    }
    let lock_model = if kind == "webSearch" {
        format!("websearch:{}", target.provider)
    } else {
        target.model.clone()
    };
    let mut excluded = std::collections::HashSet::new();
    let mut last_response = None;
    let request_body: &[u8] = body;
    for connection in connections {
        if !excluded.insert(connection.id.clone()) {
            continue;
        }
        let locked = state
            .repo
            .is_connection_model_locked(&connection.id, &lock_model)
            .unwrap_or(false);
        if locked {
            continue;
        }
        let (response, retryable, lock) = if kind == "webSearch"
            && let Some((response, retryable, lock)) = super::search_native::attempt_native(
                state,
                &connection,
                &target.model,
                body,
                client_headers,
            )
            .await
        {
            (response, retryable, lock)
        } else {
            super::forward_conn::attempt(
                state,
                &connection,
                request_body,
                content_type,
                &target.model,
                kind,
                &configured_url,
                method,
                client_headers,
            )
            .await
        };
        if let Some((id, seconds, backoff)) = lock
            && !super::is_probe()
        {
            let _ = state
                .repo
                .lock_connection_model(&id, &lock_model, seconds, backoff);
        }
        if !retryable || pinned_id.is_some() {
            let mut response = response;
            if kind == "video" && response.status().is_success() {
                // A job lives on the account that took it: the caller polls with `x-connection-id`.
                if let Ok(id) = HeaderValue::from_str(&connection.id) {
                    response.headers_mut().insert("x-busbar-connection-id", id);
                }
                response.extensions_mut().insert(ServedConnection(connection.id));
            }
            return response;
        }
        last_response = Some(response);
    }
    last_response.unwrap_or_else(|| {
        error(
            StatusCode::NOT_FOUND,
            format!(
                "no active connections for provider: {}",
                busbar_chat::resolution::public_provider_name(&state.repo, &target.provider)
            ),
        )
    })
}

/// The connection id the caller pinned with `x-connection-id` / `x-provider-connection-id`, or `""`.
pub(crate) fn pinned_header(headers: &HeaderMap) -> &str {
    headers
        .get("x-connection-id")
        .or_else(|| headers.get("x-provider-connection-id"))
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
}

/// [`media_connections_for_request`] for a lane that has no request memo of its own (a fresh
/// one is made). An `Err` carries Go's message: no active connection, every one cooling down, or
/// a strict model assignment that leaves none.
pub(crate) fn media_connections(
    state: &ApiState,
    provider: &str,
    kind: &str,
    model: &str,
) -> Result<Vec<busbar_db::repo::ProviderConnection>, String> {
    media_connections_for_request(state, &state.chat.request_memo(), provider, kind, model, "")
}

/// [`media_connections`] on the request's memo: the connection list and the settings row are the
/// reads the resolution walk already paid (Go `buildProviderCtx` takes the request context).
///
/// The candidate order comes from the chat selector (Go `GetBestConnectionWithContext`): the
/// provider's rotation strategy picks and stamps the first account, and a cooling account, a
/// model lock, an exhausted quota, a media-disabled flag or a strict model assignment keeps an
/// account out. `pinned` (the caller's connection id, `""` for none) is honoured the way the
/// selector honours it. The accounts that qualify beside the winner follow in priority order,
/// for the lane's retries; they are not stamped.
/// shortcut: a retry does not rotate again (Go re-selects with the failed id excluded); revisit
/// if a lane needs strict strategy order after a failure.
pub(crate) fn media_connections_for_request(
    state: &ApiState,
    memo: &busbar_db::repo::RequestMemo,
    provider: &str,
    kind: &str,
    model: &str,
    pinned: &str,
) -> Result<Vec<busbar_db::repo::ProviderConnection>, String> {
    super::meter::note_target(provider, model);
    let settings = state.repo.settings_for_request(memo);
    let ctx = busbar_chat::connections::SelectCtx {
        is_probe: super::is_probe(),
        service_kind: kind.to_owned(),
        settings: settings.clone(),
        memo: Some(memo.clone()),
        ..Default::default()
    };
    let winner = state
        .chat
        .get_best_connection(provider, pinned, &[], model, &ctx)
        .map_err(|cause| cause.0)?
        .conn;
    super::meter::note_connection(&winner);
    let mut ordered = vec![winner.clone()];
    let rest = state
        .repo
        .provider_connections_for_request(memo, provider, true)
        .map_err(|cause| cause.to_string())?;
    let rest = busbar_chat::connections::filter_connections_for_model(provider, rest, model, settings.as_deref());
    ordered.extend(rest.into_iter().filter(|connection| {
        connection.id != winner.id
            && !state
                .chat
                .pinned_connection_ineligible(connection, &[], model, &ctx, settings.as_deref())
                .0
    }));
    Ok(ordered)
}

/// Per-key model gate: `Some(response)` refuses the request (403), or 503 when a policy lookup
/// fails (fail closed). Runs the native patterns, then Busbar's access list: search and fetch
/// name a provider, every other lane a model or a combo.
pub(crate) fn model_access_denied(
    state: &ApiState,
    memo: &busbar_db::repo::RequestMemo,
    key: Option<&busbar_db::repo::ApiKey>,
    kind: &str,
    model: &str,
) -> Option<Response> {
    let key = key?;
    let unavailable = |reason: String| {
        error(
            StatusCode::SERVICE_UNAVAILABLE,
            format!("Policy service temporarily unavailable: {reason}"),
        )
    };
    let denied = || {
        error(
            StatusCode::FORBIDDEN,
            busbar_chat::lanes::access::denial_message(model),
        )
    };
    // The key's own list and its plan's.
    let key_ref = busbar_chat::access_policy::KeyRef { id: key.id.clone(), plan_id: None };
    let allowed = match busbar_chat::access_policy::effective_allowed_models(&state.repo, &key_ref) {
        Ok(allowed) => allowed,
        Err(failure) => return Some(unavailable(failure.to_string())),
    };
    // Search and fetch name a provider: resolving it as a model would qualify it with another one.
    let candidates = if matches!(kind, "webSearch" | "webFetch") {
        busbar_chat::lanes::access::candidates(model, None)
    } else {
        busbar_chat::resolution::access_candidates_for_request(&state.chat, model, memo)
    };
    if !allowed.is_empty() && !busbar_chat::lanes::access::model_allowed(&allowed, &candidates) {
        return Some(denied());
    }
    let access = match busbar_chat::key_access::Access::open(&state.chat, memo, key) {
        Ok(Some(access)) => access,
        Ok(None) => return None,
        Err(failure) => return Some(unavailable(failure.to_string())),
    };
    let verdict = if matches!(kind, "webSearch" | "webFetch") {
        access.allows_provider(model)
    } else {
        access.allows_requested(model)
    };
    match verdict {
        Ok(true) => None,
        Ok(false) => Some(denied()),
        Err(failure) => Some(unavailable(failure.to_string())),
    }
}

/// The model a media request names (JSON or multipart), with the lane's default when it names none.
pub(super) fn request_model<'a>(
    payload: Option<&'a Value>,
    body: &'a [u8],
    content_type: &str,
    kind: &str,
) -> Option<&'a str> {
    payload
        .and_then(|value| value.get("model"))
        .and_then(Value::as_str)
        .or_else(|| multipart_model(body, content_type))
        .filter(|model| !model.is_empty())
        .map(|model| match (kind, model) {
            ("webSearch", "default" | "web" | "webSearch") => "search",
            ("webFetch", "fetch" | "default" | "web" | "webFetch") => "jina-reader",
            _ => model,
        })
        .or(match kind {
            "stt" => Some("whisper-1"),
            "sound" => Some("elevenlabs/music"),
            "webSearch" => Some("search"),
            "webFetch" => Some("jina-reader"),
            _ => None,
        })
}

fn rewrite_model_field(body: &[u8], model: &str) -> Vec<u8> {
    let Ok(mut payload) = serde_json::from_slice::<Value>(body) else {
        return body.to_vec();
    };
    let Some(object) = payload.as_object_mut() else {
        return body.to_vec();
    };
    object.insert("model".into(), Value::String(model.to_owned()));
    serde_json::to_vec(&payload).unwrap_or_else(|_| body.to_vec())
}

/// Whether lowercased part headers name the `model` field; `filename="model"` does not.
fn names_model_field(headers: &str) -> bool {
    headers
        .split([';', '\r', '\n'])
        .any(|parameter| parameter.trim() == "name=\"model\"")
}

pub(super) fn multipart_model<'a>(body: &'a [u8], content_type: &str) -> Option<&'a str> {
    let boundary = content_type.split(';').find_map(|part| {
        let (key, value) = part.trim().split_once('=')?;
        key.trim()
            .eq_ignore_ascii_case("boundary")
            .then(|| value.trim().trim_matches('"'))
    })?;
    let delimiter = format!("--{boundary}").into_bytes();
    let mut remaining = body;
    while let Some(start) = remaining
        .windows(delimiter.len())
        .position(|window| window == delimiter)
    {
        remaining = remaining.get(start + delimiter.len()..)?;
        if remaining.starts_with(b"--") {
            return None;
        }
        remaining = remaining.strip_prefix(b"\r\n").unwrap_or(remaining);
        let header_end = remaining
            .windows(4)
            .position(|window| window == b"\r\n\r\n")?;
        let headers = String::from_utf8_lossy(&remaining[..header_end]);
        let value_start = header_end + 4;
        let value_end = remaining
            .get(value_start..)?
            .windows(delimiter.len())
            .position(|window| window == delimiter)?;
        if names_model_field(&headers.to_ascii_lowercase()) {
            return std::str::from_utf8(&remaining[value_start..value_start + value_end])
                .ok()
                .map(str::trim);
        }
        remaining = &remaining[value_start + value_end..];
    }
    None
}

pub(super) fn replace_multipart_model(body: &[u8], content_type: &str, model: &str) -> Vec<u8> {
    let Some(boundary) = content_type.split(';').find_map(|part| {
        let (key, value) = part.trim().split_once('=')?;
        key.trim()
            .eq_ignore_ascii_case("boundary")
            .then(|| value.trim().trim_matches('"'))
    }) else {
        return body.to_vec();
    };
    let delimiter = format!("--{boundary}").into_bytes();
    let mut output = Vec::with_capacity(body.len());
    let mut remaining = body;
    while let Some(start) = remaining
        .windows(delimiter.len())
        .position(|window| window == delimiter)
    {
        output.extend_from_slice(&remaining[..start + delimiter.len()]);
        remaining = &remaining[start + delimiter.len()..];
        if remaining.starts_with(b"--") {
            output.extend_from_slice(remaining);
            return output;
        }
        let prefix = if remaining.starts_with(b"\r\n") {
            b"\r\n".as_slice()
        } else {
            &[]
        };
        output.extend_from_slice(prefix);
        remaining = &remaining[prefix.len()..];
        let Some(header_end) = remaining
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
        else {
            return body.to_vec();
        };
        output.extend_from_slice(&remaining[..header_end + 4]);
        let headers = String::from_utf8_lossy(&remaining[..header_end]).to_ascii_lowercase();
        remaining = &remaining[header_end + 4..];
        let Some(value_end) = remaining
            .windows(delimiter.len())
            .position(|window| window == delimiter)
        else {
            return body.to_vec();
        };
        if names_model_field(&headers) {
            output.extend_from_slice(model.as_bytes());
            if remaining[..value_end].ends_with(b"\r\n") {
                output.extend_from_slice(b"\r\n");
            }
        } else {
            output.extend_from_slice(&remaining[..value_end]);
        }
        remaining = &remaining[value_end..];
    }
    output.extend_from_slice(remaining);
    output
}

pub(crate) fn endpoint_override(
    base: &str,
    configured: &str,
    chat_base: Option<&str>,
    kind: &str,
) -> String {
    if kind == "embedding" {
        return lane_url(base, "", kind);
    }
    let configured_url = url::Url::parse(configured);
    let chat_url = chat_base.and_then(|value| url::Url::parse(value).ok());
    if let (Ok(configured_url), Some(chat_url)) = (&configured_url, chat_url)
        && let (Some(configured_host), Some(chat_host)) =
            (configured_url.host_str(), chat_url.host_str())
        && configured_host == chat_host
    {
        let base_path = chat_url
            .path()
            .split("/chat/completions")
            .next()
            .unwrap_or_default();
        let suffix = configured_url
            .path()
            .strip_prefix(base_path)
            .unwrap_or(configured_url.path());
        let base = base.trim_end_matches('/');
        let base = base.strip_suffix("/chat/completions").unwrap_or(base);
        let base = base.strip_suffix("/messages").unwrap_or(base);
        // Go `mediaForwardURL`: a custom base reaches the lane under `/v1` whether or not it spelled it.
        if base_path.trim_end_matches('/') == "/v1" {
            let base = base.strip_suffix("/v1").unwrap_or(base);
            return format!("{base}/v1{suffix}");
        }
        return format!("{base}{suffix}");
    }
    configured_url.map_or_else(
        |_| base.to_owned(),
        |configured_url| configured_url.to_string(),
    )
}

/// The lane served under the provider's base URL, for providers with no dedicated lane URL (Go `mediaForwardURL`).
pub(crate) fn base_lane_url(
    config: &busbar_providers::registry::ProviderConfig,
    lane: &str,
) -> Option<(std::borrow::Cow<'static, str>, &'static str)> {
    let base = config.base_url?.trim_end_matches('/');
    let base = base.strip_suffix("/chat/completions").unwrap_or(base);
    let base = base.strip_suffix("/messages").unwrap_or(base);
    let base = base.strip_suffix("/v1").unwrap_or(base);
    Some((std::borrow::Cow::Owned(format!("{base}{lane}")), "POST"))
}

/// Go `mediaForwardURL` for a provider on its own base URL: a dedicated lane URL (image, TTS,
/// STT) wins; otherwise the lane sits under the base URL without doubling its `/v1`.
pub(crate) fn media_forward_url(
    config: &busbar_providers::registry::ProviderConfig,
    endpoint: &str,
) -> Option<(std::borrow::Cow<'static, str>, &'static str)> {
    let dedicated = match endpoint {
        "/v1/images/generations" | "/images/generations" | "/v1/images/edits" | "/images/edits" => {
            config.image_url
        }
        "/v1/audio/speech" | "/audio/speech" => config.tts_url,
        "/v1/audio/transcriptions" | "/audio/transcriptions" => config.stt_url,
        _ => None,
    };
    match dedicated.filter(|url| !url.is_empty()) {
        Some(url) => Some((std::borrow::Cow::Borrowed(url), "POST")),
        None => base_lane_url(config, endpoint),
    }
}

fn validate_systemone_payload(
    provider: &str,
    model: &str,
    payload: Option<&Value>,
) -> Result<(), String> {
    let shape = busbar_providers::models::provider_model_payload_shape(provider, model);
    let field = if shape == "fields" { "fields" } else { "questions" };
    if payload
        .and_then(|payload| payload.get(field))
        .is_none_or(Value::is_null)
    {
        return Err(format!("Missing required field: {field}"));
    }
    Ok(())
}

#[cfg(test)]
mod systemone_shape_tests {
    use super::validate_systemone_payload;
    use serde_json::json;

    // go: internal/handlers/media/media_systemone_fields_test.go::TestHandleSystemone_FieldsPayload
    #[test]
    fn systemone_models_require_declared_payload_shape() {
        assert!(validate_systemone_payload(
            "cloudflare-ai", "@cf/cloudflare/clairic", Some(&json!({"fields":{}}))
        ).is_ok());
        assert!(validate_systemone_payload(
            "cloudflare-ai", "@cf/cloudflare/clairic", Some(&json!({"questions":{}}))
        ).is_err());
        assert!(validate_systemone_payload(
            "cloudflare-ai", "@cf/cloudflare/clef", Some(&json!({"questions":{}}))
        ).is_ok());
        assert!(validate_systemone_payload(
            "cloudflare-ai", "@cf/cloudflare/clef", Some(&json!({"fields":{}}))
        ).is_err());
    }
}

/// Go `isVideoCreateEndpoint`: the video lanes that create a job (the Rust lane routes need no per-endpoint switch).
#[cfg(test)]
fn is_video_create_endpoint(endpoint: &str) -> bool {
    matches!(
        endpoint,
        "/v1/videos/generations"
            | "/videos/generations"
            | "/v1/videos/edits"
            | "/videos/edits"
            | "/v1/videos/extensions"
            | "/videos/extensions"
    )
}

#[cfg(test)]
mod video_endpoint_tests {
    use super::{is_video_create_endpoint, replace_multipart_model};

    // go: internal/handlers/media/media_multipart_test.go::TestIsVideoCreateEndpoint
    #[test]
    fn classifies_video_creation_routes() {
        for endpoint in ["/v1/videos/generations", "/videos/edits", "/v1/videos/extensions"] {
            assert!(is_video_create_endpoint(endpoint), "{endpoint}");
        }
        assert!(!is_video_create_endpoint("/v1/search"));
        assert!(!is_video_create_endpoint("/v1/images/generations"));
    }

    // go: internal/handlers/media/media_multipart_test.go::TestRewriteMultipartModelPart_ByteExact
    #[test]
    fn rewrites_multipart_model_without_touching_binary_parts() {
        let boundary = "test-boundary";
        let poison = b"binary\0ag/grok-video\xffdata";
        let mut body = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nag/grok-video\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"clip.mp4\"\r\nContent-Type: application/octet-stream\r\n\r\n"
        )
        .into_bytes();
        body.extend_from_slice(poison);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        let rewritten = replace_multipart_model(
            &body,
            &format!("multipart/form-data; boundary={boundary}"),
            "xai/grok-video",
        );
        let model = "name=\"model\"\r\n\r\nxai/grok-video\r\n";
        let file = "name=\"file\"; filename=\"clip.mp4\"\r\nContent-Type: application/octet-stream\r\n\r\n";
        assert!(rewritten.windows(model.len()).any(|window| window == model.as_bytes()));
        assert!(rewritten.windows(file.len()).any(|window| window == file.as_bytes()));
        assert!(rewritten.windows(poison.len()).any(|window| window == poison));
    }
}

pub(super) fn lane_url(url: &str, provider: &str, kind: &str) -> String {
    if kind != "embedding" {
        return url.to_owned();
    }
    if provider == "ollama-local" {
        let root = url
            .trim_end_matches('/')
            .trim_end_matches("/v1/embeddings")
            .trim_end_matches("/v1");
        return format!("{root}/v1/embeddings");
    }
    let root = url
        .trim_end_matches('/')
        .trim_end_matches("/chat/completions")
        .trim_end_matches("/embeddings")
        .trim_end_matches("/v1");
    format!("{root}/v1/embeddings")
}

pub(crate) async fn validate_target_url(target: &str) -> Result<(), String> {
    if super::guard::private_networking_allowed() {
        return Ok(());
    }
    let url = url::Url::parse(target).map_err(|error| format!("invalid upstream URL: {error}"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("only http and https URLs are allowed".into());
    }
    let Some(host) = url.host_str() else {
        return Err("URL host is missing".into());
    };
    let addresses = match busbar_resilience::netguard::parse_ip(host) {
        Some(address) => vec![address],
        None => tokio::net::lookup_host((host, url.port_or_known_default().unwrap_or(443)))
            .await
            .map_err(|error| format!("resolve upstream host: {error}"))?
            .map(|address| address.ip())
            .collect(),
    };
    if addresses.is_empty()
        || addresses
            .iter()
            .any(|address| busbar_resilience::netguard::is_private_ip(*address))
    {
        return Err("upstream URL resolves to a private or reserved address".into());
    }
    Ok(())
}

pub(crate) fn error(status: StatusCode, message: impl Into<String>) -> Response {
    let message = message.into();
    let (kind, code) = match status {
        StatusCode::BAD_REQUEST => ("invalid_request_error", "bad_request"),
        StatusCode::NOT_FOUND => ("invalid_request_error", "model_not_found"),
        StatusCode::FORBIDDEN => ("permission_error", "insufficient_quota"),
        StatusCode::INTERNAL_SERVER_ERROR => ("server_error", "internal_server_error"),
        StatusCode::BAD_GATEWAY => ("server_error", "bad_gateway"),
        _ => ("invalid_request_error", "internal_error"),
    };
    (
        status,
        Json(json!({"error":{"message":message,"type":kind,"code":code}})),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::{endpoint_override, lane_url};

    #[tokio::test]
    async fn media_connections_honour_the_assigned_model_under_strict_assignment() {
        use crate::media::test_support::{seed_connection, state};
        use serde_json::json;

        let (_dir, state) = state();
        assert_eq!(
            super::media_connections(&state, "openai", "image", "dall-e-3").unwrap_err(),
            "no active connections for provider: openai"
        );
        seed_connection(&state, "conn-a", "openai", "apikey", 1, json!({"apiKey":"sk-a","assignedModel":"dall-e-3"}));
        seed_connection(&state, "conn-b", "openai", "apikey", 2, json!({"apiKey":"sk-b","providerSpecificData":{"assignedModel":"gpt-image-1"}}));
        seed_connection(&state, "conn-c", "openai", "apikey", 3, json!({"apiKey":"sk-c"}));
        let ids = |model: &str| -> Result<Vec<String>, String> {
            super::media_connections(&state, "openai", "image", model)
                .map(|connections| connections.into_iter().map(|connection| connection.id).collect())
        };

        // Without strict assignment every connection serves every model.
        assert_eq!(ids("dall-e-3").unwrap().len(), 3);

        let mut updates = serde_json::Map::new();
        updates.insert("providerStrategies".into(), json!({"openai": {"strictModelAssignment": true}}));
        state.repo.update_settings_raw(&updates).unwrap();
        assert_eq!(ids("dall-e-3").unwrap(), ["conn-a"]);
        assert_eq!(ids("gpt-image-1").unwrap(), ["conn-b"], "providerSpecificData.assignedModel counts too");
        assert_eq!(ids("").unwrap().len(), 3, "a request naming no model is not filtered");
        assert_eq!(
            ids("sora").unwrap_err(),
            "no connection assigned to model sora for provider openai under strict assignment"
        );
    }

    fn first_ids(state: &crate::ApiState, provider: &str, model: &str) -> Vec<String> {
        super::media_connections(state, provider, "image", model)
            .unwrap()
            .into_iter()
            .map(|connection| connection.id)
            .collect()
    }

    // Go `GetBestConnection` serves the media lanes: the rotation strategy picks the first account
    // and stamps it, so successive requests take turns.
    #[tokio::test]
    async fn media_connections_rotate_by_the_providers_strategy() {
        use crate::media::test_support::{seed_connection, state};
        use serde_json::json;

        let (_dir, state) = state();
        seed_connection(&state, "conn-a", "openai", "apikey", 1, json!({"apiKey":"sk-a"}));
        seed_connection(&state, "conn-b", "openai", "apikey", 2, json!({"apiKey":"sk-b"}));
        // Fill-first by default: the first account serves every request.
        assert_eq!(first_ids(&state, "openai", "dall-e-3")[0], "conn-a");
        assert_eq!(first_ids(&state, "openai", "dall-e-3")[0], "conn-a");

        let mut updates = serde_json::Map::new();
        updates.insert(
            "providerStrategies".into(),
            json!({"openai": {"rotateStrategy": "round-robin", "stickyLimit": 1}}),
        );
        state.repo.update_settings_raw(&updates).unwrap();
        let turns: Vec<String> = (0..4).map(|_| first_ids(&state, "openai", "dall-e-3").remove(0)).collect();
        // The stamp left by the fill-first requests is none: round-robin starts at the first row.
        assert_eq!(turns[0], "conn-a", "{turns:?}");
        assert_ne!(turns[0], turns[1], "{turns:?}");
        assert_eq!(turns[0], turns[2], "{turns:?}");
        assert_eq!(turns[1], turns[3], "{turns:?}");
        // The other account still follows for the lane's retries.
        assert_eq!(first_ids(&state, "openai", "dall-e-3").len(), 2);
    }

    #[tokio::test]
    async fn systemone_custom_model_is_sent_under_its_upstream_id() {
        use crate::media::test_support::{post, seed_connection, serve, state};
        use busbar_db::SqlExt;
        use serde_json::json;

        let seen = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        let record = seen.clone();
        let upstream = serve(axum::Router::new().fallback(move |body: String| {
            *record.lock().unwrap() = body;
            async { axum::Json(json!({"ok": true})) }
        }))
        .await;
        let (_dir, state) = state();
        seed_connection(
            &state,
            "conn-a",
            "nano-gpt",
            "apikey",
            1,
            json!({"apiKey":"sk-a","allowPrivateNetworking":true,"baseUrl":format!("http://{upstream}")}),
        );
        state
            .repo
            .db()
            .with(|c| {
                c.execute(
                    "INSERT INTO kv(scope,key,value) VALUES('customModels','nano-gpt|judge|systemone',?)",
                    [r#"{"providerAlias":"nano-gpt","id":"judge","type":"systemone","upstreamModelId":"vendor/judge-v2"}"#],
                )
                .db()
                .map(drop)
            })
            .unwrap();
        let body = json!({"model":"nano-gpt/judge","state":"x","questions":{}}).to_string();
        let (status, _, reply) = post(
            super::routes(),
            &state,
            "/v1/systemone",
            "application/json",
            body.into_bytes(),
            &[],
        )
        .await;
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&reply));
        let sent: serde_json::Value = serde_json::from_str(&seen.lock().unwrap()).unwrap();
        assert_eq!(sent["model"], "vendor/judge-v2");
    }

    // A parked account is not a candidate: not first, and not a retry either.
    #[tokio::test]
    async fn media_connections_skip_an_account_in_cooldown() {
        use crate::media::test_support::{seed_connection, state};
        use serde_json::json;

        let (_dir, state) = state();
        let stamp = |offset: chrono::Duration| {
            (chrono::Utc::now() + offset).to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
        };
        seed_connection(
            &state,
            "conn-a",
            "openai",
            "apikey",
            1,
            json!({"apiKey":"sk-a","rateLimitedUntil":stamp(chrono::Duration::hours(1))}),
        );
        seed_connection(&state, "conn-b", "openai", "apikey", 2, json!({"apiKey":"sk-b"}));
        assert_eq!(first_ids(&state, "openai", "dall-e-3"), ["conn-b"]);

        // Once the cooldown ran out the higher-priority account is back in front.
        let mut data = serde_json::Map::new();
        data.insert("apiKey".into(), json!("sk-a"));
        data.insert("rateLimitedUntil".into(), json!(stamp(chrono::Duration::hours(-1))));
        state.repo.update_provider_connection("conn-a", "conn-a", Some(1), true, &data).unwrap();
        assert_eq!(first_ids(&state, "openai", "dall-e-3"), ["conn-a", "conn-b"]);

        // Every account parked: Go's cooldown message instead of an empty list.
        let mut parked = serde_json::Map::new();
        for (id, priority) in [("conn-a", 1), ("conn-b", 2)] {
            parked.insert("apiKey".into(), json!("sk"));
            parked.insert("rateLimitedUntil".into(), json!(stamp(chrono::Duration::hours(1))));
            state.repo.update_provider_connection(id, id, Some(priority), true, &parked).unwrap();
        }
        let error = super::media_connections(&state, "openai", "image", "dall-e-3").unwrap_err();
        assert!(error.contains("all in cooldown"), "{error}");
    }

    #[test]
    fn builds_endpoint_paths_from_override_base_once() {
        let boundary = "test-boundary";
        let source = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nold\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"x.bin\"\r\n\r\nold\r\n--{boundary}--\r\n"
        );
        let rebuilt = super::replace_multipart_model(
            source.as_bytes(),
            &format!("multipart/form-data; boundary={boundary}"),
            "new",
        );
        let text = String::from_utf8(rebuilt).unwrap();
        assert!(text.contains("name=\"model\"\r\n\r\nnew\r\n"));
        assert!(text.contains("name=\"file\"; filename=\"x.bin\"\r\n\r\nold\r\n"));
        assert_eq!(
            endpoint_override(
                "https://vendor.example/v1",
                "https://vendor.example/v1/audio/speech",
                Some("https://vendor.example/v1/chat/completions"),
                "tts"
            ),
            "https://vendor.example/v1/audio/speech"
        );
        assert_eq!(
            lane_url(
                "https://vendor.example/v1/chat/completions",
                "openai",
                "embedding"
            ),
            "https://vendor.example/v1/embeddings"
        );
        assert_eq!(
            lane_url("http://localhost:11434/v1", "ollama-local", "embedding"),
            "http://localhost:11434/v1/embeddings"
        );
    }
}
