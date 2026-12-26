use std::net::SocketAddr;

use axum::{
    Json, Router,
    extract::{ConnectInfo, Path, Request, State},
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post, put},
};
use nr_db::repo::Obj;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    node_id::{
        MAX_PROVIDER_NODE_ID_LENGTH, apply_provider_node_rename, compose_provider_node_id,
        fill_blank_prefix, node_label, provider_node_literals, provider_node_prefix_conflict,
        provider_node_suffix_of, resolve_provider_node_id, stored_prefix, validate_node_id_suffix,
    },
    node_validate::{is_cloud_metadata_url, is_valid_http_url, private_networking_allowed},
};
use crate::{ApiState, media::error_json::json_error};

pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route("/api/provider-nodes", get(list_nodes).post(create_node))
        .route(
            "/api/provider-nodes/{id}",
            put(update_node).delete(delete_node),
        )
        .route(
            "/api/provider-nodes/availability",
            post(provider_node_availability),
        )
}

async fn list_nodes(State(state): State<ApiState>) -> impl IntoResponse {
    let nodes = match state.repo.get_provider_nodes() {
        Ok(nodes) => nodes,
        Err(err) => return json_error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    };
    let policies = match state.repo.list_provider_limits() {
        Ok(policies) => policies,
        Err(err) => return json_error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    };
    let mut out = Vec::with_capacity(nodes.len());
    for node in nodes {
        let data = node.data.as_object().cloned().unwrap_or_default();
        let (suffix, generated) = provider_node_suffix_of(&node.id);
        let policy = policies.get(&node.id).cloned().unwrap_or_default();
        let used = state.repo.provider_token_usage(&node.id).unwrap_or(0);
        let limits = match super::node_limits::limits_json(&state, &node.id, &policy, used) {
            Ok(limits) => limits,
            Err(message) => return json_error(StatusCode::INTERNAL_SERVER_ERROR, message),
        };
        let mut item = json!({
            "id": node.id,
            "type": node.r#type.unwrap_or_default(),
            "name": node.name.unwrap_or_default(),
            "urlSuffixGenerated": generated,
            "createdAt": node.created_at,
            "updatedAt": node.updated_at,
            "limits": limits,
        });
        let object = item.as_object_mut().expect("node object");
        if !suffix.is_empty() {
            object.insert("urlSuffix".into(), json!(suffix));
        }
        for (key, source) in [
            ("prefix", "prefix"),
            ("apiType", "apiType"),
            ("baseUrl", "baseUrl"),
        ] {
            if let Some(value) = data
                .get(source)
                .and_then(Value::as_str)
                .filter(|v| !v.is_empty())
            {
                object.insert(key.into(), json!(value));
            }
        }
        if let Some(custom) = data.get("customJson").filter(|value| !value.is_null()) {
            object.insert("customJson".into(), custom.clone());
        }
        out.push(item);
    }
    Json(json!({"nodes":out})).into_response()
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct NodeRequest {
    name: Option<String>,
    prefix: Option<String>,
    api_type: Option<String>,
    base_url: Option<String>,
    r#type: Option<String>,
    url_suffix: Option<String>,
    custom_json: Option<Value>,
}

fn trimmed(value: &Option<String>) -> String {
    value.as_deref().unwrap_or_default().trim().to_owned()
}

fn prefix_conflict_response(prefix: &str, conflict: &str) -> axum::response::Response {
    let message =
        format!("Prefix \"{prefix}\" is already used by {conflict}. Choose a different prefix.");
    (StatusCode::CONFLICT, Json(json!({"error": message, "code": "PREFIX_CONFLICT", "prefix": prefix, "conflict": conflict}))).into_response()
}

/// Validates a custom-JSON node's configuration before storing it, so a bad template fails fast.
fn normalized_custom_json(
    request: &NodeRequest,
    base_url: &str,
) -> Result<Value, axum::response::Response> {
    let raw = request
        .custom_json
        .as_ref()
        .filter(|value| !value.is_null());
    let bytes = raw
        .map(|raw| serde_json::to_vec(raw).unwrap_or_default())
        .unwrap_or_default();
    nr_policy::customjson::normalize(&bytes, base_url)
        .map(|config| serde_json::to_value(config).unwrap_or(Value::Null))
        .map_err(|message| json_error(StatusCode::BAD_REQUEST, message))
}

/// The `node` object both write handlers answer with; empty strings are omitted like Go's `omitempty`.
#[allow(clippy::too_many_arguments)]
fn node_payload(
    id: &str,
    node_type: &str,
    name: &str,
    prefix: &str,
    api_type: &str,
    base_url: &str,
    custom_json: &Value,
    suffix: &str,
    created_at: &str,
    updated_at: &str,
) -> Value {
    let mut node = json!({
        "id": id, "type": node_type, "name": name,
        "urlSuffixGenerated": suffix.is_empty(),
        "createdAt": created_at, "updatedAt": updated_at,
    });
    let object = node.as_object_mut().expect("node object");
    for (key, value) in [
        ("prefix", prefix),
        ("apiType", api_type),
        ("baseUrl", base_url),
        ("urlSuffix", suffix),
    ] {
        if !value.is_empty() {
            object.insert(key.into(), json!(value));
        }
    }
    if !custom_json.is_null() {
        object.insert("customJson".into(), custom_json.clone());
    }
    json!({"node": node})
}

fn request_is_local(request: &Request) -> bool {
    request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .is_some_and(|info| info.0.ip().is_loopback())
}

async fn create_node(State(state): State<ApiState>, request: Request) -> axum::response::Response {
    let local = request_is_local(&request);
    let Ok(body) = axum::body::to_bytes(request.into_body(), 10 << 20).await else {
        return json_error(StatusCode::BAD_REQUEST, "failed to read body");
    };
    let Ok(req) = serde_json::from_slice::<NodeRequest>(&body) else {
        return json_error(StatusCode::BAD_REQUEST, "invalid JSON");
    };
    let name = trimmed(&req.name);
    let mut prefix = trimmed(&req.prefix);
    let mut base_url = trimmed(&req.base_url);
    if name.is_empty() {
        return json_error(StatusCode::BAD_REQUEST, "name is required");
    }
    let node_type = req
        .r#type
        .clone()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "openai-compatible".into());
    // A blank prefix is fine for the chat-compatible types (filled below); custom-embedding is addressed as `<prefix>/<model>` everywhere.
    if prefix.is_empty() && node_type == "custom-embedding" {
        return json_error(StatusCode::BAD_REQUEST, "prefix is required");
    }
    let conflict = provider_node_prefix_conflict(&state, &prefix, "");
    if !conflict.is_empty() {
        return prefix_conflict_response(&prefix, &conflict);
    }
    let api_type = req
        .api_type
        .clone()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "chat".into());
    let (_, default_base_url) = provider_node_literals(&node_type, &api_type);
    if base_url.is_empty() {
        base_url = default_base_url.to_owned();
    }
    let custom_json =
        if node_type == "openai-compatible" && api_type == nr_policy::customjson::API_TYPE {
            match normalized_custom_json(&req, &base_url) {
                Ok(config) => config,
                Err(response) => return response,
            }
        } else {
            Value::Null
        };
    // Cloud metadata is always refused; a private/LAN base URL only while the operator has switched private networking off.
    if !is_valid_http_url(&base_url) {
        return json_error(
            StatusCode::BAD_REQUEST,
            "Base URL must be an absolute http(s) URL",
        );
    }
    if is_cloud_metadata_url(&base_url).await
        || (!local
            && !private_networking_allowed()
            && crate::media::guard::assert_public_url(&base_url)
                .await
                .is_err())
    {
        return json_error(StatusCode::BAD_REQUEST, "Base URL is not allowed");
    }
    let (id, suffix) = match resolve_provider_node_id(
        &state,
        &node_type,
        &api_type,
        req.url_suffix.as_deref().unwrap_or_default(),
        "",
    ) {
        Ok(resolved) => resolved,
        Err(response) => return response,
    };
    // Filled only now: the URL suffix it derives from is not settled until the id resolves.
    if node_type != "custom-embedding" {
        prefix = fill_blank_prefix(&state, &prefix, &suffix, "");
    }
    let mut data = Obj::new();
    data.insert("prefix".into(), json!(prefix));
    data.insert("apiType".into(), json!(api_type));
    data.insert("baseUrl".into(), json!(base_url));
    if !custom_json.is_null() {
        data.insert("customJson".into(), custom_json.clone());
    }
    if let Err(error) = state
        .repo
        .create_provider_node(&id, Some(&node_type), Some(&name), &data)
    {
        return json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
    }
    match state.repo.get_provider_node_by_id(&id) {
        Ok(Some(node)) => (
            StatusCode::CREATED,
            Json(node_payload(
                &node.id,
                &node_type,
                &name,
                &prefix,
                &api_type,
                &base_url,
                &custom_json,
                &suffix,
                &node.created_at,
                &node.updated_at,
            )),
        )
            .into_response(),
        Ok(None) => json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "created provider node missing",
        ),
        Err(error) => json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
    }
}

async fn update_node(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    request: Request,
) -> axum::response::Response {
    let Ok(body) = axum::body::to_bytes(request.into_body(), 10 << 20).await else {
        return json_error(StatusCode::BAD_REQUEST, "failed to read body");
    };
    let req = if body.is_empty() {
        NodeRequest::default()
    } else {
        match serde_json::from_slice::<NodeRequest>(&body) {
            Ok(req) => req,
            Err(_) => return json_error(StatusCode::BAD_REQUEST, "invalid JSON"),
        }
    };
    let node = match state.repo.get_provider_node_by_id(&id) {
        Ok(Some(node)) => node,
        Ok(None) => return json_error(StatusCode::NOT_FOUND, "provider node not found"),
        Err(error) => return json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
    };
    let name = trimmed(&req.name);
    let mut prefix = trimmed(&req.prefix);
    let mut base_url = trimmed(&req.base_url);
    if name.is_empty() {
        return json_error(StatusCode::BAD_REQUEST, "name is required");
    }
    let node_type = node.r#type.clone().unwrap_or_default();
    if prefix.is_empty() && node_type == "custom-embedding" {
        return json_error(StatusCode::BAD_REQUEST, "prefix is required");
    }
    // Keeping the stored prefix is not a conflict, even when a provider added later claims it too:
    // otherwise no other field of such a node could be edited.
    if !stored_prefix(&node).eq_ignore_ascii_case(&prefix) {
        let conflict = provider_node_prefix_conflict(&state, &prefix, &id);
        if !conflict.is_empty() {
            return prefix_conflict_response(&prefix, &conflict);
        }
    }
    let requested_api_type = req.api_type.as_deref().unwrap_or_default();
    if node_type == "openai-compatible"
        && !matches!(requested_api_type, "chat" | "responses")
        && requested_api_type != nr_policy::customjson::API_TYPE
    {
        return json_error(
            StatusCode::BAD_REQUEST,
            "invalid OpenAI compatible API type",
        );
    }
    if base_url.is_empty() {
        return json_error(StatusCode::BAD_REQUEST, "base URL is required");
    }
    if node_type == "anthropic-compatible" {
        base_url = base_url
            .trim_end_matches('/')
            .trim_end_matches("/messages")
            .to_owned();
    }
    if node_type == "custom-embedding" {
        base_url = base_url
            .trim_end_matches('/')
            .trim_end_matches("/embeddings")
            .to_owned();
    }
    if is_cloud_metadata_url(&base_url).await {
        return json_error(StatusCode::BAD_REQUEST, "Base URL is not allowed");
    }
    let api_type = if node_type == "openai-compatible" {
        requested_api_type.to_owned()
    } else {
        node.data
            .get("apiType")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    let custom_json =
        if node_type == "openai-compatible" && api_type == nr_policy::customjson::API_TYPE {
            match normalized_custom_json(&req, &base_url) {
                Ok(config) => config,
                Err(response) => return response,
            }
        } else {
            Value::Null
        };
    // An apiType change does not rename the node: the id is immutable upstream and readers take apiType from the data blob.
    let (new_id, suffix) = match resolve_provider_node_id(
        &state,
        &node_type,
        &api_type,
        req.url_suffix.as_deref().unwrap_or_default(),
        &id,
    ) {
        Ok(resolved) => resolved,
        Err(response) => return response,
    };
    if let Err(response) = apply_provider_node_rename(&state, &id, &new_id) {
        return response;
    }
    if node_type != "custom-embedding" {
        prefix = fill_blank_prefix(&state, &prefix, &suffix, &id);
    }
    let mut data = Obj::new();
    data.insert("prefix".into(), json!(prefix));
    data.insert("apiType".into(), json!(api_type));
    data.insert("baseUrl".into(), json!(base_url));
    if !custom_json.is_null() {
        data.insert("customJson".into(), custom_json.clone());
    }
    if let Err(error) = state.repo.update_provider_node(&new_id, &name, &data) {
        return json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
    }
    sync_node_connections(
        &state,
        &new_id,
        &prefix,
        &api_type,
        &node_type,
        &base_url,
        &name,
        &custom_json,
    );
    match state.repo.get_provider_node_by_id(&new_id) {
        Ok(Some(updated)) => Json(node_payload(
            &updated.id,
            &node_type,
            &name,
            &prefix,
            &api_type,
            &base_url,
            &custom_json,
            &suffix,
            &updated.created_at,
            &updated.updated_at,
        ))
        .into_response(),
        Ok(None) => json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "updated provider node missing",
        ),
        Err(error) => json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
    }
}

/// Propagates edited node fields into the providerSpecificData of every attached connection.
#[allow(clippy::too_many_arguments)]
fn sync_node_connections(
    state: &ApiState,
    node_id: &str,
    prefix: &str,
    api_type: &str,
    node_type: &str,
    base_url: &str,
    node_name: &str,
    custom_json: &Value,
) {
    let Ok(connections) = state.repo.get_provider_connections(node_id, false) else {
        return;
    };
    for connection in connections {
        let mut data: Obj = serde_json::from_str(&connection.data).unwrap_or_default();
        let mut psd = data
            .get("providerSpecificData")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        psd.insert("prefix".into(), json!(prefix));
        if node_type == "openai-compatible" {
            psd.insert("apiType".into(), json!(api_type));
        } else {
            psd.remove("apiType");
        }
        // Switching a node back to Chat Completions or Responses removes the business template from every connection too.
        if custom_json.is_null() {
            psd.remove("customJson");
        } else {
            psd.insert("customJson".into(), custom_json.clone());
        }
        psd.insert("baseUrl".into(), json!(base_url));
        psd.insert("nodeName".into(), json!(node_name));
        data.insert("providerSpecificData".into(), Value::Object(psd));
        if let Ok(raw) = serde_json::to_string(&data) {
            let _ = state
                .repo
                .update_connection_data_context(&connection.id, &raw);
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AvailabilityRequest {
    prefix: Option<String>,
    url_suffix: Option<String>,
    r#type: Option<String>,
    api_type: Option<String>,
}

fn field(value: &str, status: &str, reason: &str, provider_id: &str) -> Value {
    let mut out = json!({"value": value, "status": status});
    if !reason.is_empty() {
        out["reason"] = json!(reason);
    }
    if !provider_id.is_empty() {
        out["providerId"] = json!(provider_id);
    }
    out
}

fn check_prefix(prefix: &str, node_type: &str, nodes: &[nr_db::repo::ProviderNode]) -> Value {
    if prefix.is_empty() {
        return if node_type == "custom-embedding" {
            field(
                prefix,
                "invalid",
                "Prefix is required for custom embedding providers.",
                "",
            )
        } else {
            field(
                prefix,
                "automatic",
                "A prefix will be assigned automatically when you save.",
                "",
            )
        };
    }
    if nr_providers::aliases::is_reserved_provider_prefix(prefix) {
        let lower = prefix.to_lowercase();
        let kind = if nr_providers::registry::aliases().any(|(alias, _)| alias == lower) {
            "provider alias"
        } else {
            "provider"
        };
        return field(
            prefix,
            "taken",
            &format!("Already used by {kind} \"{lower}\"."),
            "",
        );
    }
    for node in nodes {
        if node
            .data
            .get("prefix")
            .and_then(Value::as_str)
            .is_some_and(|stored| stored.trim().eq_ignore_ascii_case(prefix))
        {
            return field(
                prefix,
                "taken",
                &format!("Already used by provider node \"{}\".", node_label(node)),
                "",
            );
        }
    }
    field(prefix, "available", "", "")
}

fn check_url_suffix(
    suffix: &str,
    node_type: &str,
    api_type: &str,
    nodes: &[nr_db::repo::ProviderNode],
) -> Value {
    if suffix.is_empty() {
        return field(
            suffix,
            "random",
            "A random URL suffix will be assigned when you save.",
            "",
        );
    }
    let valid = match validate_node_id_suffix(suffix) {
        Ok(valid) => valid,
        Err(message) => return field(suffix, "invalid", &message, ""),
    };
    let id = compose_provider_node_id(node_type, api_type, &valid);
    if id.len() > MAX_PROVIDER_NODE_ID_LENGTH {
        return field(suffix, "invalid", "The provider id is too long.", &id);
    }
    if nodes.iter().any(|node| node.id == id) {
        return field(suffix, "taken", "This provider id is already in use.", &id);
    }
    field(suffix, "available", "", &id)
}

/// Advisory only: create checks again, because another request can claim a value after this answer.
async fn provider_node_availability(
    State(state): State<ApiState>,
    body: axum::body::Bytes,
) -> axum::response::Response {
    let Ok(request) = serde_json::from_slice::<AvailabilityRequest>(&body) else {
        return json_error(StatusCode::BAD_REQUEST, "invalid JSON");
    };
    let node_type = trimmed(&request.r#type);
    let node_type = if node_type.is_empty() {
        "openai-compatible".to_owned()
    } else {
        node_type
    };
    let api_type = trimmed(&request.api_type);
    let api_type = if api_type.is_empty() {
        "chat".to_owned()
    } else {
        api_type
    };
    let Ok(nodes) = state.repo.get_provider_nodes() else {
        return json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not check provider names",
        );
    };
    Json(json!({
        "prefix": check_prefix(&trimmed(&request.prefix), &node_type, &nodes),
        "urlSuffix": check_url_suffix(&trimmed(&request.url_suffix), &node_type, &api_type, &nodes),
    }))
    .into_response()
}

async fn delete_node(
    State(state): State<ApiState>,
    Path(id): Path<String>,
) -> axum::response::Response {
    match state.repo.delete_provider_node(&id) {
        Ok(()) => {
            crate::admin::combos_extra::reconcile_best_effort(&state, "provider node deleted");
            Json(json!({"status":"ok","id":id})).into_response()
        }
        Err(err) => json_error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    }
}
