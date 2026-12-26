use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post, put},
};
use chrono::Utc;
use nr_db::repo::ProviderConnection;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::usage_eligible::{is_usage_eligible_connection, usage_provider_rank};
use crate::ApiState;

pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route(
            "/api/connections",
            get(list_connections).post(create_connection),
        )
        .route("/api/providers", get(list_providers))
        .route("/api/providers/client", get(list_providers))
        .route(
            "/api/connections/{id}",
            put(update_connection).delete(delete_connection),
        )
        .route(
            "/api/providers/{id}",
            put(update_connection).delete(delete_connection),
        )
        .route("/api/connections/{id}/reorder", post(reorder_connection))
        .route("/api/providers/{id}/reorder", post(reorder_connection))
}

fn error(status: StatusCode, message: impl Into<String>) -> axum::response::Response {
    (status, Json(json!({"error": message.into()}))).into_response()
}

fn connection_data(raw: &str) -> Map<String, Value> {
    serde_json::from_str(raw).unwrap_or_default()
}

pub(crate) fn masked(name: &str) -> String {
    let token = name
        .split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_' || ch == '-'))
        .any(|part| part.len() >= 32);
    if name.chars().count() > 16 && token {
        format!("{}***", name.chars().take(8).collect::<String>())
    } else {
        name.to_owned()
    }
}

pub(super) fn mask_secret(secret: &str) -> String {
    let count = secret.chars().count();
    if count <= 12 {
        return "***".to_owned();
    }
    format!(
        "{}{}{}",
        secret.chars().take(6).collect::<String>(),
        "•".repeat(count - 10),
        secret
            .chars()
            .rev()
            .take(4)
            .collect::<String>()
            .chars()
            .rev()
            .collect::<String>()
    )
}

fn sanitize(c: &ProviderConnection) -> Value {
    let mut safe = Map::from_iter([
        ("id".into(), json!(c.id)),
        ("provider".into(), json!(c.provider)),
        ("authType".into(), json!(c.auth_type)),
        ("isActive".into(), json!(c.is_active)),
        ("createdAt".into(), json!(c.created_at)),
        ("updatedAt".into(), json!(c.updated_at)),
    ]);
    if let Some(name) = &c.name {
        safe.insert("name".into(), json!(masked(name)));
    }
    if let Some(email) = &c.email {
        safe.insert("email".into(), json!(email));
    }
    if let Some(priority) = c.priority {
        safe.insert("priority".into(), json!(priority));
    }
    let Ok(data) = serde_json::from_str::<Map<String, Value>>(&c.data) else {
        return Value::Object(safe);
    };
    let secret = ["accessToken", "apiKey"].into_iter().find_map(|key| {
        data.get(key)
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
    });
    if let Some(secret) = secret {
        safe.insert("apiKeyMasked".into(), json!(mask_secret(secret)));
    }
    for key in [
        "displayName",
        "defaultModel",
        "testStatus",
        "lastError",
        "lastErrorAt",
        "errorCode",
        "expiresAt",
        "lastUsedAt",
        "consecutiveUseCount",
        "globalPriority",
        "plan",
        "message",
        "backoffLevel",
        "rateLimitedUntil",
        "rateLimit",
        "rateLimitsByModel",
        "ignoreRateLimit",
        "freebuffModel",
        "assignedModel",
        "freebucks",
        "allowPrivateNetworking",
    ] {
        if let Some(value) = data.get(key).filter(|value| !value.is_null()) {
            if key == "lastError" {
                if let Some(object) = value.as_object() {
                    let text = ["message", "error"]
                        .into_iter()
                        .filter_map(|field| object.get(field).and_then(Value::as_str))
                        .find(|text| !text.is_empty())
                        .map_or_else(|| value.to_string(), str::to_owned);
                    safe.insert(key.into(), json!(text));
                    for (field, output) in
                        [("model", "lastErrorModel"), ("source", "lastErrorSource")]
                    {
                        if let Some(value) = object
                            .get(field)
                            .and_then(Value::as_str)
                            .filter(|value| !value.is_empty())
                        {
                            safe.insert(output.into(), json!(value));
                        }
                    }
                } else if value.is_string() {
                    safe.insert(key.into(), value.clone());
                } else {
                    safe.insert(key.into(), json!(value.to_string()));
                }
            } else {
                safe.insert(key.into(), value.clone());
            }
        }
    }
    for (key, value) in &data {
        if key.starts_with("modelLock_") && !value.is_null() {
            safe.insert(key.clone(), value.clone());
        }
    }
    if let Some(value) = c.expires_at.as_ref().filter(|value| !value.is_empty()) {
        safe.insert("expiresAt".into(), json!(value));
    }
    if let Some(value) = c.expiry_type.as_ref().filter(|value| !value.is_empty()) {
        safe.insert("expiryType".into(), json!(value));
    }
    if let Some(value) = c.alert_days {
        safe.insert("alertDays".into(), json!(value));
    }
    if let Some(value) = c.last_checked.as_ref().filter(|value| !value.is_empty()) {
        safe.insert("lastChecked".into(), json!(value));
    }
    if let Some(value) = c.note.as_ref().filter(|value| !value.is_empty()) {
        safe.insert("note".into(), json!(value));
    }
    let expiry =
        nr_db::repo::connection_expiry_status(c.expires_at.as_deref(), c.alert_days, Utc::now());
    safe.insert("expiryStatus".into(), json!(expiry));
    if let Some(psd) = data.get("providerSpecificData").and_then(Value::as_object) {
        let mut out = Map::new();
        for key in [
            "baseUrl",
            "azureEndpoint",
            "deployment",
            "apiVersion",
            "accountId",
            "vertexApiVersion",
            "region",
            "projectId",
            "resourceUrl",
            "proxyPoolId",
            "connectionProxyEnabled",
            "connectionProxyUrl",
            "connectionNoProxy",
            "githubLogin",
            "githubName",
            "githubEmail",
            "githubUserId",
            "username",
            "firstName",
            "lastName",
            "authMethod",
            "authKind",
            "profileArn",
            "accessKeyId",
            "profile",
            "disabledKinds",
            "mediaEnabled",
            "isMediaActive",
            "enabledModels",
            "chatgptPlanType",
            "blockExtraUsage",
        ] {
            if let Some(value) = psd.get(key).filter(|value| !value.is_null()) {
                out.insert(key.into(), value.clone());
            }
        }
        if !out.is_empty() {
            safe.insert("providerSpecificData".into(), Value::Object(out));
        }
    }
    let media_enabled = data.get("mediaEnabled").and_then(Value::as_bool) != Some(false)
        && data.get("isMediaActive").and_then(Value::as_bool) != Some(false);
    safe.insert("mediaEnabled".into(), json!(media_enabled));
    safe.insert("isMediaActive".into(), json!(media_enabled));
    let (effective, active) = nr_providers::connection_status::connection_status(c.is_active, &c.data);
    let variant = nr_providers::connection_status::status_variant(c.is_active, &effective);
    safe.insert("effectiveStatus".into(), json!(effective));
    safe.insert("isEffectivelyActive".into(), json!(active));
    safe.insert("statusVariant".into(), json!(variant));
    Value::Object(safe)
}

async fn list_connections(State(state): State<ApiState>) -> impl IntoResponse {
    match state.repo.get_provider_connections("", false) {
        Ok(rows) => Json(Value::Array(rows.iter().map(sanitize).collect())).into_response(),
        Err(err) => error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProviderQuery {
    provider: Option<String>,
    #[serde(rename = "accountStatus")]
    account_status: Option<String>,
    page: Option<usize>,
    #[serde(rename = "pageSize")]
    page_size: Option<usize>,
}

async fn list_providers(
    State(state): State<ApiState>,
    Query(query): Query<ProviderQuery>,
) -> impl IntoResponse {
    let rows = match state.repo.get_provider_connections("", false) {
        Ok(rows) => rows,
        Err(err) => return error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    };
    let provider = query.provider.as_deref().unwrap_or("all");
    let status = query.account_status.as_deref().unwrap_or("all");
    let page_size = query.page_size.filter(|n| *n > 0).unwrap_or(20).min(500);
    let page = query.page.filter(|n| *n > 0).unwrap_or(1);
    let eligible = rows
        .into_iter()
        .filter(is_usage_eligible_connection)
        .collect::<Vec<_>>();
    let provider_options = eligible
        .iter()
        .map(|row| row.provider.clone())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let provider_filtered = eligible
        .iter()
        .filter(|row| provider == "all" || row.provider == provider)
        .cloned()
        .collect::<Vec<_>>();
    let now = Utc::now();
    let mut filtered = provider_filtered
        .iter()
        .filter(|row| {
            let (effective, active) = nr_providers::connection_status::connection_status(row.is_active, &row.data);
            match status {
                "active" => active,
                "inactive" => !active,
                "error" => nr_providers::connection_status::status_variant(row.is_active, &effective) == "error",
                "cooldown" => nr_db::repo::connection_blocked_until(&row.data)
                    .is_some_and(|until| now < until),
                _ => true,
            }
        })
        .cloned()
        .collect::<Vec<_>>();
    filtered.sort_by(|a, b| {
        usage_provider_rank(&a.provider)
            .cmp(&usage_provider_rank(&b.provider))
            .then_with(|| a.provider.cmp(&b.provider))
            .then_with(|| a.priority.unwrap_or(0).cmp(&b.priority.unwrap_or(0)))
            .then_with(|| {
                a.name
                    .as_deref()
                    .unwrap_or("")
                    .cmp(b.name.as_deref().unwrap_or(""))
            })
    });
    let total = filtered.len();
    let total_pages = total.div_ceil(page_size).max(1);
    let current_page = page.min(total_pages);
    let start = (current_page - 1).saturating_mul(page_size).min(total);
    let end = start.saturating_add(page_size).min(total);
    Json(json!({"connections": filtered[start..end].iter().map(sanitize).collect::<Vec<_>>(), "providerOptions": provider_options, "pagination": {"page": current_page, "pageSize": page_size, "total": total, "totalPages": total_pages}, "totals": {"eligibleConnections": eligible.len(), "providerFilteredConnections": provider_filtered.len()}})).into_response()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateConnection {
    id: Option<String>,
    provider: Option<String>,
    auth_type: Option<String>,
    name: Option<String>,
    display_name: Option<String>,
    api_key: Option<String>,
    priority: Option<i64>,
    data: Option<Value>,
    provider_specific_data: Option<Value>,
    test_status: Option<String>,
    proxy_pool_id: Option<String>,
    default_model: Option<String>,
    ignore_rate_limit: Option<bool>,
    allow_private_networking: Option<bool>,
    allow_overwrite: Option<bool>,
    overwrite: Option<bool>,
    replace: Option<bool>,
}

async fn create_connection(
    State(state): State<ApiState>,
    body: axum::body::Bytes,
) -> impl IntoResponse {
    let request = match serde_json::from_slice::<CreateConnection>(&body) {
        Ok(request) => request,
        Err(_) => return error(StatusCode::BAD_REQUEST, "invalid JSON"),
    };
    let Some(provider) = request.provider.filter(|provider| !provider.is_empty()) else {
        return (
            StatusCode::BAD_REQUEST,
            axum::Json(json!({
                "error": {
                    "message": "missing provider",
                    "type": "invalid_request_error",
                    "code": "400"
                }
            })),
        )
            .into_response();
    };
    let explicit_id = request.id.as_deref().is_some_and(|id| !id.is_empty());
    let id = request
        .id
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let auth_type = request
        .auth_type
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "apikey".to_owned());
    let name = request
        .name
        .filter(|value| !value.is_empty())
        .or(request.display_name)
        .unwrap_or_default();
    let mut data = match request.data {
        Some(Value::String(raw)) => {
            serde_json::from_str::<Map<String, Value>>(&raw).unwrap_or_default()
        }
        Some(Value::Object(data)) => data,
        _ => Map::new(),
    };
    if let Some(api_key) = request.api_key.filter(|value| !value.is_empty()) {
        let api_key = if provider == "gemini-web" {
            match super::vendor_validate::normalize_cookie_header_input(&api_key) {
                Ok(normalized) => normalized,
                Err(message) => return error(StatusCode::BAD_REQUEST, message),
            }
        } else {
            api_key
        };
        data.insert("apiKey".into(), json!(api_key));
    }
    for (field, value) in [
        ("providerSpecificData", request.provider_specific_data),
        ("testStatus", request.test_status.map(Value::String)),
        ("proxyPoolId", request.proxy_pool_id.map(Value::String)),
        ("defaultModel", request.default_model.map(Value::String)),
    ] {
        if let Some(value) = value {
            data.insert(field.into(), value);
        }
    }
    if request.ignore_rate_limit == Some(true) {
        data.insert("ignoreRateLimit".into(), json!(true));
    }
    if request.allow_private_networking == Some(true) {
        data.insert("allowPrivateNetworking".into(), json!(true));
    }
    if provider.starts_with("openai-compatible-")
        || provider.starts_with("anthropic-compatible-")
        || provider.starts_with("custom-embedding-")
    {
        let Some(node) = (match state.repo.get_provider_node_by_id(&provider) {
            Ok(value) => value,
            Err(err) => return error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
        }) else {
            return error(StatusCode::NOT_FOUND, "Provider node not found");
        };
        let Some(node_data) = node.data.as_object() else {
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Provider node data is invalid",
            );
        };
        let mut psd = data
            .get("providerSpecificData")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        psd.insert(
            "prefix".into(),
            node_data
                .get("prefix")
                .cloned()
                .unwrap_or(Value::String(String::new())),
        );
        if node.r#type.as_deref() == Some("openai-compatible") {
            psd.insert(
                "apiType".into(),
                node_data.get("apiType").cloned().unwrap_or(json!("chat")),
            );
        } else {
            psd.remove("apiType");
        }
        psd.insert(
            "baseUrl".into(),
            node_data
                .get("baseUrl")
                .cloned()
                .unwrap_or(Value::String(String::new())),
        );
        if let Some(name) = node.name {
            psd.insert("nodeName".into(), json!(name));
        }
        if let Some(custom_json) = node_data.get("customJson") {
            psd.insert("customJson".into(), custom_json.clone());
        } else {
            psd.remove("customJson");
        }
        data.insert("providerSpecificData".into(), Value::Object(psd));
    }
    if auth_type == "apikey" && !name.is_empty() && !explicit_id {
        match state.repo.get_provider_connection_by_name(&provider, &auth_type, &name) {
            Ok(Some(existing)) if request.allow_overwrite == Some(true) || request.overwrite == Some(true) => {
                let existing_id = existing.id;
                let active = existing.is_active == 1;
                return match state.repo.update_provider_connection(&existing_id, &name, existing.priority, active, &data) {
                    Ok(()) => (StatusCode::OK, Json(json!({"status":"ok","id":existing_id,"replaced":existing_id}))).into_response(),
                    Err(err) => error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
                };
            }
            Ok(Some(existing)) => return (StatusCode::CONFLICT, Json(json!({"error": format!("A connection named \"{name}\" already exists for provider \"{}\". Pass allowOverwrite: true to replace it.", provider), "code":"PROVIDER_NAME_CONFLICT","existingId":existing.id,"existingName":existing.name}))).into_response(),
            Err(err) => return error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
            _ => (),
        }
    }
    if !explicit_id
        && let Some((existing, identity_kind)) =
            super::duplicate::find_duplicate_connection(&state, &provider, &data)
    {
        if request.replace != Some(true) {
            let display_name = existing
                .name
                .clone()
                .filter(|name| !name.trim().is_empty())
                .or_else(|| existing.email.clone())
                .unwrap_or_else(|| existing.provider.clone());
            return (StatusCode::CONFLICT, Json(json!({"error":"This account is already connected.","code":"duplicate","duplicate":{"existingId":existing.id,"existingName":display_name,"identityKind":identity_kind}}))).into_response();
        }
        if let Err(err) = state.repo.reset_connection_health_state(&existing.id) {
            return error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string());
        }
        return match state.repo.replace_provider_connection_payload(
            &existing.id,
            &name,
            &Value::Object(data).to_string(),
        ) {
            Ok(()) => (
                StatusCode::OK,
                Json(json!({"status":"ok","id":existing.id,"replaced":true})),
            )
                .into_response(),
            Err(err) => error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
        };
    }

    if let Err(err) = state.repo.create_provider_connection(
        &id,
        &provider,
        &auth_type,
        &name,
        request.priority,
        &data,
    ) {
        return error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string());
    }
    (StatusCode::OK, Json(json!({"status":"ok", "id":id}))).into_response()
}

fn merge_provider_specific(data: &mut Map<String, Value>, incoming: Map<String, Value>) {
    if let Some(Value::Object(stored)) = data.get_mut("providerSpecificData") {
        stored.extend(incoming);
    } else {
        data.insert("providerSpecificData".into(), Value::Object(incoming));
    }
}

async fn update_connection(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    body: axum::body::Bytes,
) -> impl IntoResponse {
    let changes = match serde_json::from_slice::<Map<String, Value>>(&body) {
        Ok(changes) => changes,
        Err(_) => return error(StatusCode::BAD_REQUEST, "invalid JSON"),
    };
    // A token refresh in flight writes this row too; without the lock the edit could put the spent
    // refresh token back.
    let _lock = nr_chat::service::lock_oauth_connection(&id).await;
    let Some(existing) = (match state.repo.get_provider_connection_by_id(&id) {
        Ok(value) => value,
        Err(err) => return error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    }) else {
        return error(StatusCode::NOT_FOUND, "connection not found");
    };
    let mut data = connection_data(&existing.data);
    let mut changed_data = false;
    let patch = match changes.get("data") {
        // An unreadable patch changes nothing; the stored credentials stay.
        Some(Value::String(raw)) => serde_json::from_str::<Map<String, Value>>(raw).ok(),
        Some(Value::Object(patch)) => Some(patch.clone()),
        _ => None,
    };
    if let Some(patch) = patch {
        for (key, value) in patch {
            match value {
                Value::Object(incoming) if key == "providerSpecificData" => {
                    merge_provider_specific(&mut data, incoming);
                }
                value => {
                    data.insert(key, value);
                }
            }
        }
        changed_data = true;
    }
    if let Some(key) = changes
        .get("apiKey")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|key| !key.is_empty())
    {
        data.insert("apiKey".into(), json!(key));
        changed_data = true;
    }
    match changes.get("assignedModel") {
        Some(Value::String(model)) => {
            data.insert("assignedModel".into(), json!(model));
            changed_data = true;
        }
        Some(Value::Null) => {
            data.remove("assignedModel");
            changed_data = true;
        }
        _ => (),
    }
    if let Some(allow) = changes.get("allowPrivateNetworking") {
        if allow == &Value::Bool(true) {
            data.insert("allowPrivateNetworking".into(), json!(true));
        } else {
            data.remove("allowPrivateNetworking");
        }
        changed_data = true;
    }
    for key in ["mediaEnabled", "isMediaActive", "disabledKinds"] {
        let value = match changes.get(key) {
            Some(value @ Value::Bool(_)) if key != "disabledKinds" => value.clone(),
            Some(Value::Array(kinds)) if key == "disabledKinds" => {
                kinds.iter().filter(|kind| kind.is_string()).cloned().collect()
            }
            _ => continue,
        };
        // Both locations are read, so a copy in providerSpecificData has to follow.
        if let Some(Value::Object(specific)) = data.get_mut("providerSpecificData") {
            specific.insert(key.into(), value.clone());
        }
        data.insert(key.into(), value);
        changed_data = true;
    }
    // On is stored; off removes the field, so an untouched row and a switched-off one look alike.
    if let Some(ignore) = changes.get("ignoreRateLimit").and_then(Value::as_bool) {
        if ignore {
            data.insert("ignoreRateLimit".into(), json!(true));
        } else {
            data.remove("ignoreRateLimit");
        }
        changed_data = true;
    }
    if let Some(pool) = changes.get("proxyPoolId") {
        let pool_id = pool
            .as_str()
            .map(str::trim)
            .filter(|value| !value.is_empty() && *value != "__none__");
        if let Some(pool_id) = pool_id {
            if state.repo.get_proxy_pool(pool_id).ok().flatten().is_none() {
                return error(StatusCode::BAD_REQUEST, "Proxy pool not found");
            }
            data.insert("proxyPoolId".into(), json!(pool_id));
            merge_provider_specific(
                &mut data,
                Map::from_iter([("proxyPoolId".to_owned(), json!(pool_id))]),
            );
        } else {
            data.remove("proxyPoolId");
            if let Some(psd) = data
                .get_mut("providerSpecificData")
                .and_then(Value::as_object_mut)
            {
                psd.remove("proxyPoolId");
            }
        }
        changed_data = true;
    }
    if let Some(Value::Object(patch)) = changes.get("providerSpecificData") {
        merge_provider_specific(&mut data, patch.clone());
        changed_data = true;
    }
    let name = changes
        .get("name")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
        .unwrap_or(existing.name.as_deref().unwrap_or_default());
    let priority = if changes.get("priority").is_some_and(Value::is_number) {
        changes.get("priority").and_then(Value::as_i64)
    } else {
        existing.priority
    };
    let active = changes
        .get("isActive")
        .and_then(Value::as_bool)
        .unwrap_or(existing.is_active == 1);
    let expiry_type = changes.get("expiryType").and_then(Value::as_str).map(str::trim);
    let expires_at = changes.get("expiresAt").and_then(Value::as_str).map(str::trim);
    let alert_days = changes.get("alertDays").and_then(Value::as_i64);
    let note = changes.get("note").and_then(Value::as_str).map(str::trim);
    if let Some(value) = expiry_type.filter(|value| !value.is_empty())
        && !nr_db::repo::is_valid_connection_expiry_type(value)
    {
        return error(
            StatusCode::BAD_REQUEST,
            format!(
                "invalid expiryType {value} (want oauth_token, subscription, api_credits or free_tier_reset)"
            ),
        );
    }
    if let Some(value) = expires_at.filter(|value| !value.is_empty())
        && chrono::DateTime::parse_from_rfc3339(value).is_err()
    {
        return error(
            StatusCode::BAD_REQUEST,
            format!("invalid expiresAt {value} (want an RFC3339 timestamp)"),
        );
    }
    if let Some(days) = alert_days
        && !(0..=365).contains(&days)
    {
        return error(StatusCode::BAD_REQUEST, "invalid alertDays (want 0..365)");
    }
    if note.is_some_and(|value| value.len() > 500) {
        return error(
            StatusCode::BAD_REQUEST,
            "note exceeds max maxConnectionNoteLen",
        );
    }
    let persisted_data = if changed_data {
        data.clone()
    } else {
        connection_data(&existing.data)
    };
    if let Err(err) =
        state
            .repo
            .update_provider_connection(&id, name, priority, active, &persisted_data)
            // Allowing extra usage takes effect at once, not at the next usage read.
            .and_then(|()| {
                let raw = serde_json::to_string(&persisted_data).unwrap_or_default();
                if nr_db::repo::claude_extra_usage_blocked(&raw) {
                    Ok(())
                } else {
                    state.repo.sync_claude_extra_usage(&id, None)
                }
            })
    {
        return error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string());
    }
    if changes.contains_key("expiryType")
        || changes.contains_key("expiresAt")
        || alert_days.is_some()
        || note.is_some()
    {
        let update = nr_db::repo::ConnectionExpiryUpdate {
            expiry_type: expiry_type.map(str::to_owned),
            expires_at: expires_at.map(str::to_owned),
            alert_days,
            note: note.map(str::to_owned),
            stamp_check: false,
        };
        if let Err(err) = state.repo.update_connection_expiry(&id, &update) {
            return error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string());
        }
    }
    if changes.get("isActive") == Some(&Value::Bool(true)) {
        nr_chat::codex_quota_block::clear_codex_quota_block(&id);
    }
    let media_active = nr_db::repo::is_connection_media_active(
        &serde_json::to_string(&persisted_data).unwrap_or_default(),
        None,
    );
    // A cached catalogue belongs to the configuration it was fetched with.
    super::models_catalog_cache::LIVE.invalidate(&id);
    (StatusCode::OK, Json(json!({"status":"ok", "id":id, "isActive":active, "mediaEnabled":media_active, "isMediaActive":media_active}))).into_response()
}

async fn delete_connection(
    State(state): State<ApiState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match state.repo.delete_provider_connection_with_count(&id) {
        Ok((provider, remaining)) => {
            super::models_catalog_cache::LIVE.invalidate(&id);
            // Release breaker/backoff state so nothing leaks (Go `connlimit.Close`).
            nr_chat::lanes::antigravity::limiter().close(&id);
            if remaining == 0 {
                crate::admin::combos_prune::prune_deleted_provider(&state, &provider);
            }
            (StatusCode::OK, Json(json!({"status":"ok", "id":id}))).into_response()
        }
        Err(err) => error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    }
}

#[derive(Deserialize)]
struct Reorder {
    direction: String,
}
async fn reorder_connection(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    body: axum::body::Bytes,
) -> impl IntoResponse {
    let request = match serde_json::from_slice::<Reorder>(&body) {
        Ok(value) => value,
        Err(_) => return error(StatusCode::BAD_REQUEST, "invalid JSON"),
    };
    let direction = match request.direction.trim().to_ascii_lowercase().as_str() {
        "up" => -1,
        "down" => 1,
        _ => {
            return error(
                StatusCode::BAD_REQUEST,
                "direction must be \"up\" or \"down\"",
            );
        }
    };
    let Some(connection) = (match state.repo.get_provider_connection_by_id(&id) {
        Ok(value) => value,
        Err(err) => return error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    }) else {
        return error(StatusCode::NOT_FOUND, "connection not found");
    };
    if let Err(err) = state
        .repo
        .reorder_provider_connections(&connection.provider, &id, direction)
    {
        return error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string());
    }
    match state
        .repo
        .get_provider_connections(&connection.provider, false)
    {
        Ok(rows) => Json(json!({"status":"ok", "id":id, "connections":rows})).into_response(),
        Err(err) => error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizer_drops_credentials_and_keeps_a_nonreversible_hint() {
        let connection = ProviderConnection {
            id: "id".into(), provider: "openai".into(), auth_type: "apikey".into(),
            name: Some("account".into()), email: None, priority: Some(1), is_active: 1,
            data: json!({"apiKey":"abcdef0123456789","providerSpecificData":{"region":"west","apiKey":"nested-secret"}}).to_string(),
            last_used_at: None, consecutive_use_count: None, expires_at: None, expiry_type: None,
            alert_days: None, last_checked: None, note: None, created_at: "now".into(), updated_at: "now".into(), extra: Map::new(),
        };
        let value = sanitize(&connection);
        assert_eq!(
            value.get("apiKeyMasked").and_then(Value::as_str),
            Some("abcdef••••••6789")
        );
        assert!(value.get("data").is_none());
        assert!(!value.to_string().contains("nested-secret"));
    }
}
