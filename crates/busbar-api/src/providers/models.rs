use chrono::NaiveDate;
use busbar_providers::registry::Tier;
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{delete, get, put},
};
use busbar_auth::client_routes::Principal;
use busbar_db::repo::KvEntry;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

use crate::ApiState;

pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route("/api/providers/catalog", get(provider_catalog))
        .route(
            "/api/models/custom",
            get(custom_models).post(save_custom_model),
        )
        .route("/api/models/custom/{*key}", delete(delete_custom_model))
        .route("/api/models/caps", get(model_caps))
        .route("/api/models/meta", get(model_meta))
        .route(
            "/api/models/disabled",
            get(disabled_models).post(disable_models).delete(enable_models),
        )
        .route("/api/models/disabled/{provider}", put(save_disabled_models))
        .route(
            "/api/models/health",
            get(crate::admin::model_health::get).put(crate::admin::model_health::save),
        )
        .route(
            "/api/models/alias",
            get(model_aliases)
                .put(set_model_alias)
                .delete(delete_model_alias),
        )
        .route("/api/connections/expiration", get(connection_expirations))
        .route("/api/models/inventory", get(model_inventory))
        .route(
            "/api/models/auto-disable",
            axum::routing::post(auto_disable_models),
        )
}

fn error(status: StatusCode, message: impl Into<String>) -> axum::response::Response {
    (status, Json(json!({"error": message.into()}))).into_response()
}

/// Go `providers.ProviderMeta` on the wire: `encoding/json/v2` `omitempty` drops only empty
/// strings/arrays/null, so the boolean and numeric flags are always present.
fn meta_json(provider: &busbar_providers::category::ResolvedProviderMeta, today: NaiveDate) -> Value {
    let meta = busbar_providers::registry::get_metadata(&provider.id);
    let tier = meta.map_or(Tier::Standard, |meta| meta.tier(today));
    let mut value = match meta {
        Some(meta) => serde_json::to_value(meta).unwrap_or(Value::Null),
        None => json!({"id":provider.id,"name":provider.name,"alias":provider.alias,"category":provider.category,"authType":provider.auth_type,"color":provider.color,"icon":provider.icon,"priority":provider.priority,"description":provider.description,"noAuth":provider.no_auth,"hidden":provider.hidden,"serviceKinds":provider.service_kinds}),
    };
    if let Value::Object(map) = &mut value {
        map.retain(|_, v| !v.is_null());
        for flag in ["noAuth", "hidden", "usage", "passthroughModels"] {
            map.entry(flag).or_insert(json!(false));
        }
        for number in ["priority", "mediaPriority"] {
            map.entry(number).or_insert(json!(0));
        }
        map.entry("authType").or_insert(json!(""));
        map.insert("modelPrefix".into(), json!(busbar_providers::registry::provider_alias(&provider.id)));
        map.insert("tier".into(), json!(tier));
        // Only a running promo is served.
        if tier != Tier::Promo {
            map.remove("promo");
        }
        if tier != Tier::Standard {
            map.insert("freeLimits".into(), json!(busbar_providers::registry::free_limits(&provider.id)));
        }
    }
    value
}

async fn provider_catalog() -> impl IntoResponse {
    Json(catalog(chrono::Utc::now().date_naive()))
}

fn catalog(today: NaiveDate) -> Value {
    let meta_json = |meta| meta_json(meta, today);
    let categories = busbar_providers::registry::CATEGORY_ORDER;
    let by_category = busbar_providers::category::get_catalog_by_category();
    let sections = categories.iter().map(|category| {
        let providers = by_category.get(category).into_iter().flatten().map(meta_json).collect::<Vec<_>>();        json!({"key": category, "label": busbar_providers::category::category_label(*category), "count": providers.len(), "providers": providers})
    }).collect::<Vec<_>>();
    let no_auth = busbar_providers::category::no_auth_providers().iter().map(meta_json).collect::<Vec<_>>();    let reserved = busbar_providers::aliases::reserved_provider_prefixes();
    json!({"sections":sections,"noAuth":no_auth,"kinds":busbar_providers::category::service_kind_labels(),"categories":categories,"reservedPrefixes":reserved})
}

fn invalid_model_id_reason(id: &str) -> Option<&'static str> {
    if id.is_empty() {
        return Some("empty id");
    }
    if id.contains([' ', '\t', '\r', '\n', ',', ';']) {
        return Some("whitespace, comma and semicolon separate ids; this id was never split");
    }
    if id.contains(['|', '"', '\'', '`', '\\', '<', '>']) {
        return Some("an id cannot contain | \" ' \\ < > or a backtick");
    }
    if id.starts_with('/') || id.ends_with('/') {
        return Some("an id cannot start or end with a slash");
    }
    if id.contains("//") {
        return Some("an id cannot contain consecutive slashes");
    }
    if id.len() > 200 {
        return Some("an id cannot be longer than 200 characters");
    }
    None
}

async fn custom_models(State(state): State<ApiState>) -> impl IntoResponse {
    match state.repo.get_kv_scope("customModels") {
        Ok(rows) => {
            let models = rows
                .values()
                .map(|value| serde_json::from_str(value).unwrap_or_else(|_| json!(value)))
                .collect::<Vec<_>>();
            Json(json!({"models":models})).into_response()
        }
        Err(err) => error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    }
}

async fn save_custom_model(
    State(state): State<ApiState>,
    body: axum::body::Bytes,
) -> impl IntoResponse {
    let mut data = match serde_json::from_slice::<Value>(&body) {
        Ok(Value::Object(data)) => data,
        _ => return error(StatusCode::BAD_REQUEST, "invalid JSON"),
    };
    let Some(models) = data.remove("models") else {
        let key = data
            .get("key")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                let provider = data.get("providerAlias")?.as_str()?;
                let id = data.get("id").and_then(Value::as_str).unwrap_or_default();
                let kind = data.get("type").and_then(Value::as_str).unwrap_or("llm");
                Some(format!("{provider}|{id}|{kind}"))
            })
            .or_else(|| data.get("id").and_then(Value::as_str).map(str::to_owned));
        let Some(key) = key else {
            return error(StatusCode::BAD_REQUEST, "missing custom model key or id");
        };
        let Some(model_id) = data
            .get("id")
            .and_then(Value::as_str)
            .or_else(|| key.split('|').nth(1))
            .or(Some(key.as_str()))
        else {
            return error(StatusCode::BAD_REQUEST, "missing custom model key or id");
        };
        if let Some(reason) = invalid_model_id_reason(model_id) {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error":reason,"code":"INVALID_ID","id":model_id})),
            )
                .into_response();
        }
        let model_id = model_id.to_owned();
        if let Some(Value::String(raw)) = data.get("upstreamModelId") {
            let trimmed = raw.trim();
            let clean = if trimmed.is_empty()
                || trimmed.len() > 256
                || trimmed.contains(['\r', '\n', '\0'])
            {
                String::new()
            } else {
                trimmed.to_owned()
            };
            data.insert("upstreamModelId".into(), Value::String(clean));
        }
        if let Err(message) = super::custom_model_extra_body::validate(&body, &mut data, &key) {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error":message,"code":"INVALID_EXTRA_BODY","id":model_id})),
            )
                .into_response();
        }
        let value = match data.get("value") {
            Some(Value::String(text)) => text.clone(),
            Some(other) => other.to_string(),
            None => Value::Object(data).to_string(),
        };
        return match state.repo.set_kv("customModels", &key, &value) {
            Ok(()) => {
                crate::admin::combos_extra::reconcile_best_effort(&state, "model saved");
                (StatusCode::OK, Json(json!({"status":"ok","key":key}))).into_response()
            }
            Err(err) => error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
        };
    };
    save_custom_models_batch(&state, &data, models).await
}

/// One line of a bulk save: a pasted id, or an object carrying per-entry values.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct BatchEntry {
    id: String,
    name: String,
    r#type: String,
    vision: bool,
    reasoning: bool,
    context_window: i64,
    max_output: i64,
}

/// Go `saveCustomModelsBatch`: the array form of `POST /api/models/custom`. Answers the ids it
/// stored and one entry per line it left out; the stored rows land in a single transaction.
async fn save_custom_models_batch(
    state: &ApiState,
    data: &serde_json::Map<String, Value>,
    models: Value,
) -> axum::response::Response {
    let text = |key: &str| {
        data.get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_owned()
    };
    let alias = text("providerAlias");
    if alias.is_empty() {
        return error(StatusCode::BAD_REQUEST, "missing providerAlias for a bulk save");
    }
    let batch_type = Some(text("type")).filter(|kind| !kind.is_empty()).unwrap_or_else(|| "llm".into());
    let Value::Array(items) = models else {
        return error(StatusCode::BAD_REQUEST, "models must be a list of ids or model objects");
    };
    let mut parsed = Vec::with_capacity(items.len());
    for item in items {
        let entry = match item {
            Value::String(id) => Ok(BatchEntry { id, ..BatchEntry::default() }),
            Value::Object(_) => serde_json::from_value::<BatchEntry>(item),
            _ => Err(serde::de::Error::custom("entry")),
        };
        match entry {
            Ok(entry) => parsed.push(entry),
            Err(_) => {
                return error(
                    StatusCode::BAD_REQUEST,
                    "a model entry must be an id string or a model object",
                );
            }
        }
    }
    let existing = match state.repo.get_kv_scope("customModels") {
        Ok(rows) => rows,
        Err(err) => return error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    };
    let mut added = Vec::with_capacity(parsed.len());
    let mut skipped = Vec::new();
    let mut writes: Vec<KvEntry> = Vec::with_capacity(parsed.len());
    let mut seen = std::collections::HashSet::new();
    let skip = |id: &str, reason: &str, code: &str| json!({"id":id,"reason":reason,"code":code});
    for entry in parsed {
        let model_id = entry.id.trim().to_owned();
        if model_id.is_empty() {
            skipped.push(skip(&entry.id, "empty id", "EMPTY_ID"));
            continue;
        }
        if let Some(reason) = invalid_model_id_reason(&model_id) {
            skipped.push(skip(&model_id, reason, "INVALID_ID"));
            continue;
        }
        let kind = Some(entry.r#type.trim().to_owned())
            .filter(|kind| !kind.is_empty())
            .unwrap_or_else(|| batch_type.clone());
        let key = format!("{alias}|{model_id}|{kind}");
        if seen.contains(&key) {
            skipped.push(skip(&model_id, "repeated in this batch", "DUPLICATE_IN_BATCH"));
            continue;
        }
        if existing.contains_key(&key) {
            skipped.push(skip(&model_id, "already exists on this provider", "ALREADY_EXISTS"));
            continue;
        }
        let name = Some(entry.name.trim().to_owned())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| model_id.clone());
        let value = json!({
            "providerAlias": alias,
            "id": model_id,
            "type": kind,
            "name": name,
            "caps": {"vision": entry.vision, "reasoning": entry.reasoning},
            "contextWindow": entry.context_window,
            "maxOutput": entry.max_output,
        });
        seen.insert(key.clone());
        added.push(model_id);
        writes.push(KvEntry { key, value: value.to_string() });
    }
    match state.repo.set_kv_many("customModels", &writes) {
        Ok(()) => {
            crate::admin::combos_extra::reconcile_best_effort(state, "models imported");
            Json(json!({"status":"ok","added":added,"skipped":skipped})).into_response()
        }
        Err(err) => error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    }
}

async fn delete_custom_model(
    State(state): State<ApiState>,
    Path(key): Path<String>,
) -> impl IntoResponse {
    let value = state.repo.get_kv("customModels", &key).unwrap_or_default();
    let (provider, model) = crate::admin::combos_prune::custom_row_info(&key, &value);
    match state.repo.delete_kv("customModels", &key) {
        Ok(()) => {
            if !provider.is_empty() && !model.is_empty() {
                let ids = [model];
                crate::admin::combos_prune::append_disabled_models(&state, &provider, &ids);
                state.chat.live_catalog.invalidate(&provider);
                crate::admin::combos_prune::prune_deleted_models(&state, &provider, &ids);
            }
            crate::admin::combos_extra::reconcile_best_effort(&state, "model deleted");
            Json(json!({"status":"ok","key":key})).into_response()
        }
        Err(err) => error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    }
}

async fn model_aliases(State(state): State<ApiState>) -> impl IntoResponse {
    match state.repo.get_model_aliases() {
        Ok(aliases) => Json(json!({"aliases":aliases})).into_response(),
        Err(err) => error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    }
}

#[derive(Deserialize)]
struct AliasRequest {
    model: String,
    alias: String,
}

async fn set_model_alias(
    State(state): State<ApiState>,
    body: axum::body::Bytes,
) -> impl IntoResponse {
    let request = match serde_json::from_slice::<AliasRequest>(&body) {
        Ok(request) => request,
        Err(_) => return error(StatusCode::BAD_REQUEST, "invalid JSON"),
    };
    if request.model.is_empty() || request.alias.is_empty() {
        return error(StatusCode::BAD_REQUEST, "model and alias required");
    }
    // Go `guardNameCollision(nsModelAlias)`: a combo is consulted before an alias, so the alias would shadow it.
    let name = request.alias.trim();
    if matches!(state.repo.get_combo_by_name(name), Ok(Some(_))) {
        let detail = format!(
            "a combo named \"{name}\" already answers to this name, and a bare request for \"{name}\" is the combo, so the model alias would never be reached; rename one of them"
        );
        return (
            StatusCode::CONFLICT,
            Json(json!({"error":detail,"code":"COMBO_NAME_CONFLICT","name":name,"details":detail})),
        )
            .into_response();
    }
    match state.repo.set_kv(
        "modelAliases",
        &request.alias,
        &json!(request.model).to_string(),
    ) {
        Ok(()) => Json(json!({"success":true,"model":request.model,"alias":request.alias}))
            .into_response(),
        Err(err) => error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    }
}

#[derive(Deserialize)]
struct AliasQuery {
    alias: Option<String>,
}
async fn delete_model_alias(
    State(state): State<ApiState>,
    axum::extract::Query(query): axum::extract::Query<AliasQuery>,
) -> impl IntoResponse {
    let Some(alias) = query.alias.filter(|alias| !alias.is_empty()) else {
        return error(StatusCode::BAD_REQUEST, "alias required");
    };
    match state.repo.delete_kv("modelAliases", &alias) {
        Ok(()) => Json(json!({"success":true})).into_response(),
        Err(err) => error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    }
}

pub(super) async fn connection_expirations(State(state): State<ApiState>) -> impl IntoResponse {
    let rows = match state.repo.list_connection_expirations() {
        Ok(rows) => rows,
        Err(err) => return error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    };
    let now = chrono::Utc::now();
    let mut counts = BTreeMap::from([
        ("active", 0usize),
        ("expiring_soon", 0),
        ("expired", 0),
        ("unknown", 0),
    ]);
    let mut output = Vec::with_capacity(rows.len());
    let mut next: Option<(chrono::DateTime<chrono::Utc>, Value)> = None;
    for row in rows {
        let status =
            busbar_db::repo::connection_expiry_status(row.expires_at.as_deref(), row.alert_days, now);
        if let Some(count) = counts.get_mut(status) {
            *count += 1;
        }
        let connection_name = row
            .name
            .as_deref()
            .map(crate::providers::connections::masked);
        let alert_days = row
            .alert_days
            .unwrap_or(busbar_db::repo::DEFAULT_CONNECTION_ALERT_DAYS);
        let entry = json!({"connectionId":row.id,"provider":row.provider,"connectionName":connection_name,"expiresAt":row.expires_at,"expiryType":row.expiry_type,"alertDays":alert_days,"lastChecked":row.last_checked,"status":status,"note":row.note});
        if let Some(expiry) = row
            .expires_at
            .as_deref()
            .and_then(|raw| chrono::DateTime::parse_from_rfc3339(raw).ok())
            .map(|time| time.with_timezone(&chrono::Utc))
            .filter(|expiry| *expiry > now)
            && next.as_ref().is_none_or(|(current, _)| expiry < *current)
        {
            next = Some((expiry, entry.clone()));
        }
        output.push(entry);
    }
    Json(json!({"rows":output,"summary":{"total":output.len(),"active":counts["active"],"expiringSoon":counts["expiring_soon"],"expired":counts["expired"],"unknown":counts["unknown"],"nextExpiration":next.map(|(_,entry)|entry)}})).into_response()
}

async fn model_meta(State(state): State<ApiState>) -> impl IntoResponse {
    let mut meta = serde_json::Map::<String, Value>::new();
    let connections = match state.repo.get_provider_connections("", false) {
        Ok(rows) => rows,
        Err(err) => return error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    };
    let nodes = match state.repo.get_provider_node_prefix_map() {
        Ok(nodes) => nodes,
        Err(err) => return error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    };
    let custom_models = match state.repo.get_custom_models() {
        Ok(rows) => rows,
        Err(err) => return error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    };
    let latency = match state.repo.get_model_latency() {
        Ok(rows) => rows,
        Err(err) => return error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    };
    for row in latency {
        let key = format!("{}|{}", row.provider, row.model);
        let capabilities =
            busbar_providers::caps::get_capabilities_for_model(&row.provider, &row.model);
        let kind =
            busbar_providers::models::provider_model_kind(&row.provider, &row.model).unwrap_or("");
        meta.insert(key, json!({"provider":row.provider,"model":row.model,"ttftMs":row.ttft_ms,"totalMs":row.total_ms,"samples":row.samples,"contextWindow":capabilities.context_window,"kind":kind,"vision":capabilities.vision,"reasoning":capabilities.reasoning,"audioInput":capabilities.audio_input}));
    }
    for custom in custom_models {
        if custom.id.is_empty() || custom.provider_alias.is_empty() {
            continue;
        }
        let kind = custom.model_type.to_ascii_lowercase();
        let declared = custom.caps.unwrap_or_default();
        let detail =
            busbar_providers::caps::get_capabilities_for_model(&custom.provider_alias, &custom.id);
        let entry = json!({"provider":custom.provider_alias,"model":custom.id,"ttftMs":0,"totalMs":0,"samples":0,"contextWindow":custom.context_window,"kind":kind,"vision":declared.get("vision").copied().unwrap_or(detail.vision),"reasoning":declared.get("reasoning").copied().unwrap_or(detail.reasoning),"audioInput":declared.get("audioInput").copied().unwrap_or(declared.get("audio").copied().unwrap_or(detail.audio_input))});
        let key = format!("{}|{}", custom.provider_alias, custom.id);
        if let Some(current) = meta.get(&key).and_then(Value::as_object) {
            let mut merged = current.clone();
            merged.insert("contextWindow".into(), json!(custom.context_window));
            merged.insert("kind".into(), json!(kind));
            merged.insert("maxOutput".into(), json!(custom.max_output));
            for field in ["vision", "reasoning", "audioInput"] {
                if entry.get(field).and_then(Value::as_bool) == Some(true) {
                    merged.insert(field.into(), json!(true));
                }
            }
            meta.insert(key.clone(), Value::Object(merged.clone()));
            if let Some(prefix) = nodes
                .get(&custom.provider_alias)
                .filter(|prefix| !prefix.is_empty())
            {
                meta.entry(format!("{prefix}|{}", custom.id))
                    .or_insert(Value::Object(merged));
            }
        } else {
            meta.insert(key.clone(), entry.clone());
        }
    }
    for connection in connections {
        let provider = connection.provider;
        if let Some(models) = busbar_providers::models::provider_models_for(&provider) {
            for model in models {
                let key = format!("{provider}|{model}");
                if meta.contains_key(&key) {
                    continue;
                }
                let detail = busbar_providers::caps::get_capabilities_for_model(&provider, model);
                let kind =
                    busbar_providers::models::provider_model_kind(&provider, model).unwrap_or("llm");
                let entry = json!({"provider":provider,"model":model,"ttftMs":0,"totalMs":0,"samples":0,"contextWindow":detail.context_window,"kind":kind,"vision":detail.vision,"reasoning":detail.reasoning,"audioInput":detail.audio_input});
                meta.insert(key.clone(), entry.clone());
                if let Some(prefix) = nodes.get(&provider).filter(|prefix| !prefix.is_empty()) {
                    meta.entry(format!("{prefix}|{model}")).or_insert(entry);
                }
            }
        }
    }
    let mut enriched = meta.clone();
    for (key, entry) in &meta {
        let (Some(provider), Some(model)) = (
            entry.get("provider").and_then(Value::as_str),
            entry.get("model").and_then(Value::as_str),
        ) else {
            continue;
        };
        let detail = busbar_providers::caps::get_capabilities_for_model(provider, model);
        if let Some(object) = enriched.get_mut(key).and_then(Value::as_object_mut) {
            if object
                .get("contextWindow")
                .and_then(Value::as_u64)
                .unwrap_or_default()
                == 0
            {
                object.insert("contextWindow".into(), json!(detail.context_window));
            }
            if object
                .get("kind")
                .and_then(Value::as_str)
                .is_none_or(str::is_empty)
                && let Some(kind) = busbar_providers::models::provider_model_kind(provider, model)
            {
                object.insert("kind".into(), json!(kind));
            }
            for (key, flag) in [
                ("vision", detail.vision),
                ("reasoning", detail.reasoning),
                ("audioInput", detail.audio_input),
            ] {
                if object.get(key).and_then(Value::as_bool) != Some(true) && flag {
                    object.insert(key.into(), json!(true));
                }
            }
        }
    }
    for (_key, entry) in enriched.clone() {
        let provider = entry
            .get("provider")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let model = entry
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if let Some(prefix) = nodes
            .get(provider)
            .filter(|prefix| !prefix.is_empty() && *prefix != provider)
        {
            enriched.entry(format!("{prefix}|{model}")).or_insert(entry);
        }
    }
    Json(json!({"meta":enriched})).into_response()
}

#[derive(Deserialize)]
struct ProviderQuery {
    provider: Option<String>,
}

async fn model_caps(
    State(state): State<ApiState>,
    axum::extract::Query(query): axum::extract::Query<ProviderQuery>,
) -> impl IntoResponse {
    let Some(provider) = query.provider.filter(|provider| !provider.is_empty()) else {
        return error(StatusCode::BAD_REQUEST, "provider is required");
    };
    let resolved = busbar_providers::registry::resolve_alias(&provider);
    let models = busbar_providers::models::provider_models_for(resolved).unwrap_or_default();
    let mut caps = serde_json::Map::new();
    for model in models {
        let detail = busbar_providers::caps::get_capabilities_detail_for_model(resolved, model);
        let free = is_model_free(resolved, model);
        caps.insert(model.clone(), json!({"vision":detail.vision,"search":detail.search,"reasoning":detail.reasoning,"jailbreak":detail.jailbreak,"contextWindow":detail.context_window,"maxOutput":detail.max_output,"thinkingLevels":busbar_providers::caps::get_thinking_levels(resolved, model),"free":free}));
    }
    if let Ok(customs) = state.repo.get_custom_models() {
        let mut aliases = vec![provider.clone(), resolved.to_owned()];
        if let Ok(Some((node, _))) = state.repo.get_provider_node_by_prefix(&provider) {
            aliases.push(node.id);
        }
        for custom in customs.into_iter().filter(|model| {
            aliases.contains(&model.provider_alias)
                && matches!(
                    model.model_type.as_str(),
                    "" | "llm" | "chat" | "completion"
                )
        }) {
            busbar_providers::custom_caps::publish_custom_model_caps(
                &custom.provider_alias,
                &custom.id,
                custom.caps.as_ref(),
                custom.context_window,
                custom.max_output,
            );
            let detail = busbar_providers::caps::get_capabilities_detail_for_model(
                &custom.provider_alias,
                &custom.id,
            );
            let declared = custom.caps.unwrap_or_default();
            let flag = |name: &str| declared.get(name).copied().unwrap_or(false);
            let entry = json!({
                "vision": detail.vision || flag("vision"),
                "search": detail.search || flag("search"),
                "reasoning": detail.reasoning || flag("reasoning"),
                "jailbreak": detail.jailbreak || flag("jailbreak") || flag("uncensored") || flag("unrestricted"),
                "contextWindow": detail.context_window,
                "maxOutput": detail.max_output,
                "thinkingLevels": busbar_providers::caps::get_thinking_levels(&custom.provider_alias, &custom.id),
                // A provider-owned free flag is the only way a free Qoder model earns a badge.
                "free": is_model_free(&custom.provider_alias, &custom.id) || flag("free"),
            });
            let merged = match caps.get(&custom.id) {
                Some(catalog) => merge_declared_caps(catalog, &entry),
                None => entry,
            };
            caps.insert(custom.id, merged);
        }
    }
    if caps.is_empty() {
        let compatible = provider.starts_with("openai-compatible")
            || provider.starts_with("anthropic-compatible");
        let known_node = !compatible
            && match state.repo.get_provider_node_by_id(&provider) {
                Ok(node) => node.is_some(),
                Err(err) => return error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
            };
        if !compatible && !known_node {
            return error(StatusCode::NOT_FOUND, "unknown provider or no static models");
        }
        return Json(json!({"provider":provider,"caps":{}})).into_response();
    }
    Json(json!({"provider":resolved,"caps":caps})).into_response()
}

/// Go `isModelFree`: the registry's free suffixes or a zero price, after a trailing thinking
/// suffix such as `(high)` is stripped.
fn is_model_free(provider: &str, model_id: &str) -> bool {
    let clean = match model_id.find('(') {
        Some(index) => model_id[..index].trim(),
        None => model_id,
    };
    if busbar_providers::models::is_free_tier_model(clean) {
        return true;
    }
    busbar_policy::pricing::get_pricing_for_model(provider, clean)
        .is_some_and(|price| price.input_per_1m == 0.0 && price.output_per_1m == 0.0)
}

/// Go `mergeDeclaredCaps`: additive per capability; the declared thinking levels win when set and
/// the limits stay the catalog's.
fn merge_declared_caps(catalog: &Value, declared: &Value) -> Value {
    let mut out = catalog.clone();
    let either = |key: &str| {
        catalog.get(key).and_then(Value::as_bool).unwrap_or(false)
            || declared.get(key).and_then(Value::as_bool).unwrap_or(false)
    };
    for key in ["vision", "search", "reasoning", "jailbreak", "free"] {
        out[key] = Value::Bool(either(key));
    }
    if declared
        .get("thinkingLevels")
        .and_then(Value::as_array)
        .is_some_and(|levels| !levels.is_empty())
    {
        out["thinkingLevels"] = declared["thinkingLevels"].clone();
    }
    out
}

/// The kv scope this principal's switches live in: the operator's, or a client's own.
fn disabled_scope(principal: &Principal) -> String {
    match principal {
        Principal::Master => "disabledModels".to_owned(),
        Principal::Client(session) => format!("disabledModels:{}", session.key_id),
    }
}

fn disabled_of(state: &ApiState, principal: &Principal, provider: &str) -> Vec<String> {
    state
        .repo
        .get_kv(&disabled_scope(principal), provider)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct DisabledSelection {
    provider_alias: String,
    ids: Vec<String>,
    id: String,
}

/// Busbar `POST /api/models/disabled`: adds `ids` to the provider's list.
async fn disable_models(
    State(state): State<ApiState>,
    principal: Principal,
    body: axum::body::Bytes,
) -> Response {
    let Ok(request) = serde_json::from_slice::<DisabledSelection>(&body) else {
        return error(StatusCode::BAD_REQUEST, "invalid JSON").into_response();
    };
    if request.provider_alias.is_empty() || request.ids.is_empty() {
        return error(StatusCode::BAD_REQUEST, "providerAlias and ids[] required").into_response();
    }
    let mut models = disabled_of(&state, &principal, &request.provider_alias);
    for id in request.ids {
        if !models.contains(&id) {
            models.push(id);
        }
    }
    write_disabled(&state, &principal, &request.provider_alias, models)
}

/// Busbar `DELETE /api/models/disabled?providerAlias=[&id=]`: enables one model, or all.
async fn enable_models(
    State(state): State<ApiState>,
    principal: Principal,
    Query(request): Query<DisabledSelection>,
) -> Response {
    if request.provider_alias.is_empty() {
        return error(StatusCode::BAD_REQUEST, "providerAlias required").into_response();
    }
    let mut models = disabled_of(&state, &principal, &request.provider_alias);
    models.retain(|model| !request.id.is_empty() && *model != request.id);
    write_disabled(&state, &principal, &request.provider_alias, models)
}

fn write_disabled(
    state: &ApiState,
    principal: &Principal,
    provider: &str,
    models: Vec<String>,
) -> Response {
    let client = matches!(principal, Principal::Client(_));
    if client
        && (provider.len() > 128
            || models.len() > 1000
            || models.iter().any(|model| model.len() > 200))
    {
        return error(StatusCode::BAD_REQUEST, "Invalid disabled model input").into_response();
    }
    let previous = if client || provider == "combos" {
        Vec::new()
    } else {
        disabled_of(state, principal, provider)
    };
    if let Err(err) = state
        .repo
        .set_kv(&disabled_scope(principal), provider, &json!(models).to_string())
    {
        return error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()).into_response();
    }
    // The health record and combo reconcile describe the operator's catalogue only.
    if !client {
        let next = models.iter().filter(|model| !model.is_empty()).cloned().collect();
        crate::admin::model_health::record_disabled_models(&state.repo, provider, &previous, &next);
        if provider != "combos" {
            crate::admin::combos_extra::reconcile_best_effort(state, "models disabled");
        }
    }
    Json(json!({"status":"ok","success":true,"provider":provider,"disabledModels":models})).into_response()
}

async fn disabled_models(State(state): State<ApiState>, principal: Principal) -> impl IntoResponse {
    match state.repo.get_kv_scope(&disabled_scope(&principal)) {
        Ok(rows) => Json(
            rows.into_iter()
                .map(|(key, raw)| {
                    (
                        key,
                        serde_json::from_str(&raw).unwrap_or_else(|_| json!(raw)),
                    )
                })
                .collect::<serde_json::Map<String, Value>>(),
        )
        .into_response(),
        Err(err) => error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    }
}

async fn save_disabled_models(
    State(state): State<ApiState>,
    principal: Principal,
    Path(provider): Path<String>,
    body: axum::body::Bytes,
) -> Response {
    let models = match serde_json::from_slice::<Value>(&body) {
        Ok(Value::Array(values)) => values,
        Ok(Value::Object(mut value)) => value
            .remove("models")
            .or_else(|| value.remove("disabledModels"))
            .and_then(|models| models.as_array().cloned())
            .unwrap_or_default(),
        Ok(_) => Vec::new(),
        Err(_) => return error(StatusCode::BAD_REQUEST, "invalid JSON").into_response(),
    };
    let models = models
        .into_iter()
        .filter_map(|model| model.as_str().map(str::to_owned))
        .collect();
    write_disabled(&state, &principal, &provider, models)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AutoDisableRequest {
    #[serde(default)]
    provider: String,
    #[serde(default)]
    models: Vec<String>,
    #[serde(default)]
    dry_run: bool,
}

async fn auto_disable_models(
    State(state): State<ApiState>,
    body: axum::body::Bytes,
) -> impl IntoResponse {
    let request = match serde_json::from_slice::<AutoDisableRequest>(&body) {
        Ok(request) => request,
        Err(_) => return error(StatusCode::BAD_REQUEST, "invalid JSON"),
    };
    let provider = request.provider.trim();
    if provider.is_empty() {
        return error(StatusCode::BAD_REQUEST, "missing provider");
    }

    let mut wanted = request
        .models
        .into_iter()
        .map(|id| id.trim().to_owned())
        .filter(|id| !id.is_empty())
        .collect::<std::collections::BTreeSet<_>>();
    let current_raw = match state.repo.get_kv_scope("disabledModels") {
        Ok(rows) => rows.get(provider).cloned().unwrap_or_default(),
        Err(err) => return error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    };
    let mut current = serde_json::from_str::<Vec<String>>(&current_raw)
        .unwrap_or_default()
        .into_iter()
        .map(|id| id.trim().to_owned())
        .filter(|id| !id.is_empty())
        .collect::<Vec<_>>();
    let mut in_current = current
        .iter()
        .cloned()
        .collect::<std::collections::BTreeSet<_>>();
    let mut disabled = Vec::new();
    let mut already_disabled = Vec::new();
    for id in std::mem::take(&mut wanted) {
        if in_current.contains(&id) {
            already_disabled.push(id);
        } else {
            in_current.insert(id.clone());
            current.push(id.clone());
            disabled.push(id);
        }
    }
    current.sort();
    let result = json!({"provider":provider,"disabled":disabled,"alreadyDisabled":already_disabled,"total":disabled.len()+already_disabled.len(),"dryRun":request.dry_run});
    if !request.dry_run
        && !disabled.is_empty()
        && let Err(err) = state
            .repo
            .set_kv("disabledModels", provider, &json!(current).to_string())
    {
        return error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string());
    }
    if !request.dry_run && !disabled.is_empty() {
        crate::admin::combos_extra::reconcile_best_effort(&state, "models auto-disabled");
    }
    Json(result).into_response()
}

async fn model_inventory(State(state): State<ApiState>) -> impl IntoResponse {
    Json(json!({"providers": busbar_chat::model_list::model_inventory(&state.chat)}))
}

#[cfg(test)]
mod catalog_fixture {
    #[test]
    fn the_dashboard_tests_use_the_served_catalog() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../web/src/lib/provider-catalog.fixture.json");
        // A fixed day, so an ending promo cannot fail this test on its own.
        let served = super::catalog(chrono::NaiveDate::from_ymd_opt(2026, 12, 28).unwrap());
        if std::env::var_os("UPDATE_FIXTURES").is_some() {
            std::fs::write(path, serde_json::to_string_pretty(&served).unwrap() + "\n").unwrap();
        }
        let stored: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert!(
            stored == served,
            "the registry changed: run UPDATE_FIXTURES=1 cargo test -p busbar-api --lib catalog_fixture"
        );
    }
}
