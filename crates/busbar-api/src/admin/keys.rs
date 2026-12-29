use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
};
use busbar_db::repo::{
    ApiKey, CreateApiKeyParams, ImportApiKeyParams, KeyLimits, KeyRules, is_hashed_api_key,
};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::keys_support::{
    MAX_NAME_LEN, MAX_NOTE_LEN, merged_access, parse_model_allowlist, union_patterns,
    validate_allowed_endpoints, validate_expiry, validate_key_access, validate_metadata,
};
use crate::ApiState;

pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route("/api/keys", get(list).post(create))
        .route("/api/keys/import", post(import))
        .route("/api/keys/bulk", delete(bulk_delete))
        .route("/api/keys/{id}", get(get_one).put(update).delete(remove))
        .route("/api/keys/{id}/toggle", put(toggle))
        .route("/api/keys/{id}/rotate", post(rotate))
        .route("/api/keys/{id}/reset-quota", post(reset_quota))
        .route("/api/keys/{id}/models", get(get_models).put(set_models))
        .route("/api/keys/{id}/budget", get(get_budget))
}

fn error(status: StatusCode, message: impl Into<String>) -> Response {
    crate::media::error_json::json_error(status, message)
}

/// Decodes a JSON body; an empty body is the default value, as in the Go handlers.
async fn decode<T: for<'de> Deserialize<'de> + Default>(body: Body) -> Result<T, Response> {
    let bytes = to_bytes(body, 2 * 1024 * 1024)
        .await
        .map_err(|_| error(StatusCode::BAD_REQUEST, "failed to read body"))?;
    if bytes.is_empty() {
        return Ok(T::default());
    }
    serde_json::from_slice(&bytes).map_err(|_| error(StatusCode::BAD_REQUEST, "invalid JSON"))
}

fn int_field(key: &ApiKey, name: &str) -> i64 {
    key.extra
        .get(name)
        .and_then(Value::as_i64)
        .unwrap_or_default()
}

fn str_field(key: &ApiKey, name: &str) -> String {
    key.extra
        .get(name)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn bool_field(key: &ApiKey, name: &str) -> bool {
    key.extra.get(name).is_some_and(|v| {
        v.as_bool()
            .unwrap_or_else(|| v.as_i64().unwrap_or_default() != 0)
    })
}

/// Dashboard credentials (or a login-less install) may read secrets; an engine key may not.
async fn caller_is_privileged(state: &ApiState, headers: &HeaderMap) -> bool {
    let require_login = state
        .repo
        .get_settings_raw()
        .ok()
        .and_then(|s| s.get("requireLogin").and_then(Value::as_bool))
        .unwrap_or(true);
    if !require_login {
        return true;
    }
    let cli = headers
        .get(busbar_auth::CLI_TOKEN_HEADER)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| busbar_auth::valid_cli_token(v, &state.auth.cli_token));
    cli || busbar_auth::current_session(headers.clone(), &state.auth).await
}

/// The rows of the list and of one key.
async fn rows(state: &ApiState, headers: &HeaderMap, keys: &[ApiKey]) -> Vec<Value> {
    let privileged = caller_is_privileged(state, headers).await;
    let ids = keys.iter().map(|key| key.id.clone()).collect::<Vec<_>>();
    // A failed read must not read as "unrestricted": the gate fails closed on it.
    let allowlists = state.repo.get_allowed_models_for_keys(&ids);
    let plans = state.repo.get_plans_for_keys(&ids);
    let access_failed = allowlists.is_err() || plans.is_err();
    let allowlists = allowlists.unwrap_or_default();
    let plans = plans.unwrap_or_default();
    // Sums each key's whole ledger, so it runs off the async workers that also serve chat.
    let (repo, owned) = (state.repo.clone(), keys.to_vec());
    let usage = tokio::task::spawn_blocking(move || repo.get_api_key_token_usage_for_keys(&owned))
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default();
    keys.iter()
        .map(|key| {
            let access = if access_failed {
                json!({"restricted": true, "allow": []})
            } else {
                let own = allowlists.get(&key.id).map_or(&[][..], Vec::as_slice);
                let plan = plans
                    .get(&key.id)
                    .map_or(&[][..], |p| p.allowed_models.as_slice());
                merged_access(key.model_access(), &union_patterns(own, plan))
            };
            let secret = if privileged && !is_hashed_api_key(&key.key) {
                key.key.clone()
            } else {
                String::new()
            };
            let display = key
                .key_display
                .clone()
                .filter(|d| !d.is_empty())
                .unwrap_or_else(|| mask_client(&key.key));
            json!({
                "access": access,
                "allowedEndpoints": key.listed_endpoints(),
                "clientEmail": key.client_email(),
                "limits": key.busbar_limits(),
                "id": key.id,
                "key": secret,
                "keyDisplay": display,
                "name": key.name.clone().unwrap_or_default(),
                "machineId": key.machine_id.clone().unwrap_or_default(),
                "isActive": key.is_active,
                "createdAt": key.created_at,
                "rateLimitRpm": int_field(key, "rateLimitRPM"),
                "rateLimitTpm": int_field(key, "rateLimitTPM"),
                "rateLimitConcurrency": int_field(key, "rateLimitConcurrency"),
                "rateLimitRph": int_field(key, "rateLimitRPH"),
                "rateLimitRpd": int_field(key, "rateLimitRPD"),
                "tokenQuota": int_field(key, "tokenQuota"),
                "queueTimeoutMs": int_field(key, "queueTimeoutMs"),
                "limitMicros": int_field(key, "limitMicros"),
                "limitTokens": int_field(key, "limitTokens"),
                "budgetPeriod": str_field(key, "budgetPeriod"),
                "alertPct": int_field(key, "alertPct"),
                "hardCutoff": bool_field(key, "hardCutoff"),
                "planId": str_field(key, "planId"),
                "maxBudgetPerSession": int_field(key, "maxBudgetPerSession"),
                "maxIterations": int_field(key, "maxIterations"),
                "requireSessionID": bool_field(key, "requireSessionID"),
                "contextLimit": int_field(key, "contextLimit"),
                "expiresAt": str_field(key, "expiresAt"),
                "lastUsedAt": str_field(key, "lastUsedAt"),
                "usedCount": int_field(key, "usedCount"),
                "metadata": str_field(key, "metadata"),
                "note": str_field(key, "note"),
                "usedTokens": usage.get(&key.id).copied().unwrap_or_default(),
            })
        })
        .collect()
}

async fn list(State(state): State<ApiState>, headers: HeaderMap) -> Response {
    match state.repo.get_api_keys() {
        Ok(keys) => (StatusCode::OK, Json(rows(&state, &headers, &keys).await)).into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn get_one(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    match state.repo.get_api_key_by_id(&id) {
        Ok(Some(key)) => {
            let row = rows(&state, &headers, std::slice::from_ref(&key)).await.pop();
            (StatusCode::OK, Json(json!({"key": row}))).into_response()
        }
        Ok(None) => error(StatusCode::NOT_FOUND, "Key not found"),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

/// Busbar's rule fields of a create or update body, each written only when sent.
fn key_rules(body: &Value) -> Result<KeyRules, String> {
    let access = body.get("access").map(validate_key_access).transpose()?;
    let allowed_endpoints = body
        .get("allowedEndpoints")
        .map(validate_allowed_endpoints)
        .transpose()?;
    // Busbar clears the account on any non-string; only an explicit clear does here.
    let client_email = match body.get("clientEmail") {
        None => None,
        Some(Value::Null) => Some(None),
        Some(Value::String(email)) => Some(Some(email.clone())),
        Some(_) => return Err("clientEmail must be a string".into()),
    };
    let limits = match body.get("limits") {
        None => None,
        Some(value @ (Value::Null | Value::Object(_))) => Some(KeyLimits::normalize(value)),
        Some(_) => return Err("limits must be an object".into()),
    };
    Ok(KeyRules {
        access,
        allowed_endpoints,
        client_email,
        limits,
    })
}

/// Mask used when a row never recorded one: 6 + dots + 4, same width as the secret.
pub(super) fn mask_client(key: &str) -> String {
    mask_with(key, 6)
}

/// Display mask stored at create/rotate time (keikey.Mask): 4 + dots + 4.
pub(super) fn mask(key: &str) -> String {
    mask_with(key, 4)
}

fn mask_with(key: &str, prefix: usize) -> String {
    use crate::handlerutil::{rune_prefix, rune_suffix};
    let count = key.chars().count();
    if count <= 12 {
        return "***".into();
    }
    format!(
        "{}{}{}",
        rune_prefix(key, prefix),
        "•".repeat(count - prefix - 4),
        rune_suffix(key, 4)
    )
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct CreateKey {
    id: String,
    key: String,
    name: String,
    machine_id: String,
    token_quota: Option<i64>,
    context_limit: Option<i64>,
}

/// `access` here is the Busbar columns alone; the list and models routes merge the patterns in.
fn add_rule_fields(body: &mut Value, key: &ApiKey) {
    body["access"] = merged_access(key.model_access(), &[]);
    body["allowedEndpoints"] = json!(key.listed_endpoints());
    body["clientEmail"] = json!(key.client_email());
}

/// A new key with a fresh id and secret, no ceilings.
pub fn new_key_params(name: Option<String>) -> CreateApiKeyParams {
    let secret = format!("sk-{}", Uuid::new_v4().simple());
    CreateApiKeyParams {
        id: Uuid::new_v4().to_string(),
        key_display: Some(mask(&secret)),
        key: secret,
        name,
        machine_id: None,
        token_quota: 0,
        context_limit: 0,
    }
}

const NEGATIVE_LIMIT: &str = "must be zero (unlimited) or a positive count";

async fn create(State(state): State<ApiState>, request: axum::extract::Request) -> Response {
    let context = super::audit_record::context(&request);
    let (request, fields) = match super::audit_record::decode_json_with_fields(request.into_body()).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let rules = match key_rules(&request) {
        Ok(rules) => rules,
        Err(message) => return error(StatusCode::BAD_REQUEST, message),
    };
    let Ok(request) = serde_json::from_value::<CreateKey>(request) else {
        return error(StatusCode::BAD_REQUEST, "invalid JSON");
    };
    let name = request.name.trim();
    if name.len() > MAX_NAME_LEN {
        return error(StatusCode::BAD_REQUEST, "name is too long");
    }
    let quota = request.token_quota.unwrap_or(0);
    if quota < 0 {
        return error(
            StatusCode::BAD_REQUEST,
            format!("tokenQuota: {NEGATIVE_LIMIT}"),
        );
    }
    let context_limit = request.context_limit.unwrap_or(0);
    if context_limit < 0 {
        return error(
            StatusCode::BAD_REQUEST,
            format!("contextLimit: {NEGATIVE_LIMIT}"),
        );
    }
    let mut params = new_key_params((!name.is_empty()).then(|| name.to_owned()));
    if !request.id.is_empty() {
        params.id = request.id;
    }
    if !request.key.is_empty() {
        params.key_display = Some(mask(&request.key));
        params.key = request.key;
    }
    params.machine_id = (!request.machine_id.is_empty()).then_some(request.machine_id);
    params.token_quota = quota;
    params.context_limit = context_limit;
    let (id, secret) = (params.id.clone(), params.key.clone());
    if let Err(e) = state.repo.create_api_key_with_rules(params, &rules) {
        return error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    super::audit_record::record(&state, context, "/api/keys", &id, 200, &fields);
    let mut body = json!({"status":"ok","id":id,"key":secret});
    if let Ok(Some(key)) = state.repo.get_api_key_by_id(&id) {
        add_rule_fields(&mut body, &key);
    }
    (StatusCode::OK, Json(body)).into_response()
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ImportKey {
    id: String,
    key: String,
    name: String,
    #[serde(rename = "machineId")]
    machine_id: String,
    note: String,
    #[serde(rename = "allowedModels")]
    allowed_models: Vec<String>,
}

async fn import(State(state): State<ApiState>, request: axum::extract::Request) -> Response {
    let req = match decode::<ImportKey>(request.into_body()).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let name = req.name.trim().to_owned();
    if name.len() > MAX_NAME_LEN {
        return error(StatusCode::BAD_REQUEST, "name is too long");
    }
    let note = req.note.trim().to_owned();
    if note.len() > MAX_NOTE_LEN {
        return error(StatusCode::BAD_REQUEST, "note is too long");
    }
    if req.key.is_empty() {
        return error(StatusCode::BAD_REQUEST, "key is required");
    }
    let result = state.repo.import_api_key(ImportApiKeyParams {
        id: req.id,
        key: req.key,
        name,
        machine_id: req.machine_id,
        note,
        allowed_models: req.allowed_models,
    });
    let result = match result {
        Ok(result) => result,
        Err(busbar_db::Error::BadRequest(message)) => return error(StatusCode::BAD_REQUEST, message),
        Err(busbar_db::Error::Conflict(message)) => return error(StatusCode::CONFLICT, message),
        Err(_) => {
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "failed to import api key",
            );
        }
    };
    let status = if result.created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    let key = &result.key;
    let allowed = state.repo.get_allowed_models(&key.id).unwrap_or_default();
    let display = key
        .key_display
        .clone()
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| mask_client(&key.key));
    (
        status,
        Json(json!({
            "status": "ok",
            "created": result.created,
            "id": key.id,
            "key": display,
            "name": key.name.clone().unwrap_or_default(),
            "note": str_field(key, "note"),
            "machineId": key.machine_id.clone().unwrap_or_default(),
            "allowedModels": allowed,
            "isActive": key.is_active,
            "createdAt": key.created_at,
        })),
    )
        .into_response()
}

#[derive(Deserialize)]
struct BulkIds {
    ids: Vec<String>,
}

async fn bulk_delete(State(state): State<ApiState>, request: axum::extract::Request) -> Response {
    let bytes = match to_bytes(request.into_body(), 2 * 1024 * 1024).await {
        Ok(v) => v,
        Err(_) => return error(StatusCode::BAD_REQUEST, "failed to read body"),
    };
    let ids = serde_json::from_slice::<BulkIds>(&bytes)
        .map(|b| b.ids)
        .or_else(|_| serde_json::from_slice::<Map<String, Value>>(&bytes).map(|_| Vec::new()));
    let ids = match ids {
        Ok(ids) => ids,
        Err(_) => return error(StatusCode::BAD_REQUEST, "invalid JSON"),
    };
    if ids.is_empty() {
        return error(StatusCode::BAD_REQUEST, "ids is required");
    }
    if ids.len() > 50 {
        return error(StatusCode::BAD_REQUEST, "maximum 50 IDs per request");
    }
    let mut deleted = Vec::new();
    let mut failed = Vec::new();
    for id in ids {
        match state.repo.get_api_key_by_id(&id) {
            Ok(Some(_)) => match state.repo.delete_api_key(&id) {
                Ok(()) => {
                    busbar_auth::invalidate_api_key(&id);
                    deleted.push(id);
                }
                Err(e) => failed.push(json!({"id":id,"error":e.to_string()})),
            },
            Ok(None) => failed.push(json!({"id":id,"error":"Key not found"})),
            Err(e) => failed.push(json!({"id":id,"error":e.to_string()})),
        }
    }
    (
        StatusCode::OK,
        Json(json!({"deleted":deleted,"failed":failed})),
    )
        .into_response()
}

async fn remove(State(state): State<ApiState>, Path(id): Path<String>, request: axum::extract::Request) -> Response {
    let context = super::audit_record::context(&request);
    if id.is_empty() {
        return error(StatusCode::BAD_REQUEST, "missing apiKey id");
    }
    match state.repo.delete_api_key(&id) {
        Ok(()) => {
            super::audit_record::record(&state, context, "/api/keys/{id}", &id, 200, "");
            busbar_auth::invalidate_api_key(&id);
            (StatusCode::OK, Json(json!({"status":"ok","id":id}))).into_response()
        }
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct UpdateKey {
    rate_limit_rpm: Option<i64>,
    rate_limit_tpm: Option<i64>,
    rate_limit_rph: Option<i64>,
    rate_limit_rpd: Option<i64>,
    rate_limit_concurrency: Option<i64>,
    token_quota: Option<i64>,
    queue_timeout_ms: Option<i64>,
    limit_micros: Option<i64>,
    limit_tokens: Option<i64>,
    budget_period: Option<String>,
    alert_pct: Option<i64>,
    hard_cutoff: Option<bool>,
    context_limit: Option<i64>,
    max_budget_per_session: Option<i64>,
    max_iterations: Option<i64>,
    #[serde(rename = "requireSessionID")]
    require_session_id: Option<bool>,
    expires_at: Option<String>,
    metadata: Option<String>,
    name: Option<String>,
    note: Option<String>,
    plan_id: Option<String>,
    is_active: Option<bool>,
}

/// An omitted field keeps the stored value; a negative one is refused.
fn merge_limit(field: &str, patch: Option<i64>, existing: i64) -> Result<i64, Response> {
    match patch {
        None => Ok(existing),
        Some(v) if v < 0 => Err(error(
            StatusCode::BAD_REQUEST,
            format!("{field}: {NEGATIVE_LIMIT}"),
        )),
        Some(v) => Ok(v),
    }
}

async fn update(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    request: axum::extract::Request,
) -> Response {
    if id.is_empty() {
        return error(StatusCode::BAD_REQUEST, "missing apiKey id");
    }
    let body = match decode::<Value>(request.into_body()).await {
        Ok(Value::Null) => json!({}),
        Ok(v) => v,
        Err(r) => return r,
    };
    let rules = match key_rules(&body) {
        Ok(rules) => rules,
        Err(message) => return error(StatusCode::BAD_REQUEST, message),
    };
    let Ok(req) = serde_json::from_value::<UpdateKey>(body) else {
        return error(StatusCode::BAD_REQUEST, "invalid JSON");
    };
    let key = match state.repo.get_api_key_by_id(&id) {
        Ok(Some(v)) => v,
        Ok(None) => return error(StatusCode::NOT_FOUND, "api key not found"),
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    // Busbar's limits fill the native columns of a read key; an edit must start from the stored
    // ones, or saving would copy Busbar's values over and they would outlive a later clear.
    let native = match state.repo.get_api_key_native_limits(&id) {
        Ok(v) => v,
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    // A value sent back unchanged, that only Busbar's limit supplies, stays Busbar's.
    let rpm_patch = req
        .rate_limit_rpm
        .filter(|v| native.rate_limit_rpm > 0 || *v != int_field(&key, "rateLimitRPM"));
    let budget_changed = req
        .limit_micros
        .is_some_and(|v| v != int_field(&key, "limitMicros"))
        || req
            .budget_period
            .as_deref()
            .is_some_and(|v| v.trim() != str_field(&key, "budgetPeriod"))
        || req
            .hard_cutoff
            .is_some_and(|v| v != bool_field(&key, "hardCutoff"));
    let busbar_budget_only = !budget_changed && native.limit_micros == 0;
    macro_rules! limit {
        ($field:literal, $patch:expr, $column:literal) => {
            match merge_limit($field, $patch, int_field(&key, $column)) {
                Ok(v) => v,
                Err(response) => return response,
            }
        };
    }
    let rpm = match merge_limit("rateLimitRpm", rpm_patch, native.rate_limit_rpm) {
        Ok(v) => v,
        Err(response) => return response,
    };
    let tpm = limit!("rateLimitTpm", req.rate_limit_tpm, "rateLimitTPM");
    let rph = limit!("rateLimitRph", req.rate_limit_rph, "rateLimitRPH");
    let rpd = limit!("rateLimitRpd", req.rate_limit_rpd, "rateLimitRPD");
    let concurrency = limit!(
        "rateLimitConcurrency",
        req.rate_limit_concurrency,
        "rateLimitConcurrency"
    );
    let quota = limit!("tokenQuota", req.token_quota, "tokenQuota");
    let queue = limit!("queueTimeoutMs", req.queue_timeout_ms, "queueTimeoutMs");
    let mut micros = if busbar_budget_only {
        0
    } else {
        int_field(&key, "limitMicros")
    };
    if let Some(v) = req.limit_micros.filter(|_| !busbar_budget_only) {
        if v < 0 {
            return error(
                StatusCode::BAD_REQUEST,
                "limitMicros: must be zero or a positive amount",
            );
        }
        micros = v;
    }
    let mut tokens = int_field(&key, "limitTokens");
    if let Some(v) = req.limit_tokens {
        if v < 0 {
            return error(
                StatusCode::BAD_REQUEST,
                "limitTokens: must be zero or a positive count",
            );
        }
        tokens = v;
    }
    let mut period = if busbar_budget_only {
        native.budget_period.clone()
    } else {
        str_field(&key, "budgetPeriod")
    };
    if let Some(v) = req.budget_period.as_ref().filter(|_| !busbar_budget_only) {
        period = v.trim().to_owned();
        if !period.is_empty() && !["daily", "weekly", "monthly", "total"].contains(&period.as_str())
        {
            return error(
                StatusCode::BAD_REQUEST,
                "budgetPeriod: must be daily, weekly, monthly or total",
            );
        }
    }
    let mut alert = int_field(&key, "alertPct");
    if let Some(v) = req.alert_pct {
        if !(0..=100).contains(&v) {
            return error(
                StatusCode::BAD_REQUEST,
                "alertPct: must be between 0 and 100",
            );
        }
        alert = v;
    }
    let cutoff = if busbar_budget_only {
        native.hard_cutoff
    } else {
        req.hard_cutoff
            .unwrap_or_else(|| bool_field(&key, "hardCutoff"))
    };
    let context_limit = limit!("contextLimit", req.context_limit, "contextLimit");
    let mut session_budget = int_field(&key, "maxBudgetPerSession");
    if let Some(v) = req.max_budget_per_session {
        if v < 0 {
            return error(
                StatusCode::BAD_REQUEST,
                "maxBudgetPerSession: must be zero or a positive amount",
            );
        }
        session_budget = v;
    }
    let mut session_iterations = int_field(&key, "maxIterations");
    if let Some(v) = req.max_iterations {
        if v < 0 {
            return error(
                StatusCode::BAD_REQUEST,
                "maxIterations: must be zero or a positive count",
            );
        }
        session_iterations = v;
    }
    let session_required = req
        .require_session_id
        .unwrap_or_else(|| bool_field(&key, "requireSessionID"));
    // Everything is validated before the first write, so a refusal never half-applies.
    let expires_at = req.expires_at.as_deref().map(str::trim);
    if let Some(expiry) = expires_at
        && let Err(message) = validate_expiry(expiry)
    {
        return error(StatusCode::BAD_REQUEST, message);
    }
    let metadata = req.metadata.as_deref().map(str::trim);
    if let Some(meta) = metadata
        && let Err(message) = validate_metadata(meta)
    {
        return error(StatusCode::BAD_REQUEST, message);
    }
    let name = req.name.as_deref().map(str::trim);
    if name.is_some_and(|v| v.len() > MAX_NAME_LEN) {
        return error(StatusCode::BAD_REQUEST, "name is too long");
    }
    let note = req.note.as_deref().map(str::trim);
    if note.is_some_and(|v| v.len() > MAX_NOTE_LEN) {
        return error(StatusCode::BAD_REQUEST, "note is too long");
    }
    let plan_id = req.plan_id.as_deref().map(str::trim);
    if let Some(plan) = plan_id.filter(|p| !p.is_empty())
        && !matches!(state.repo.get_plan(plan), Ok(Some(_)))
    {
        return error(StatusCode::BAD_REQUEST, format!("unknown plan: {plan}"));
    }
    // Busbar's copy follows a native edit of an axis it already has, so both agree.
    let before = key.busbar_limits();
    let mut mirrored = before;
    if before.max_requests_per_minute.is_some() && rpm_patch.is_some() {
        mirrored.max_requests_per_minute = (rpm > 0).then_some(rpm);
    }
    if before.max_budget_usd.is_some() && budget_changed {
        if req
            .limit_micros
            .is_some_and(|v| v != int_field(&key, "limitMicros"))
        {
            mirrored.max_budget_usd = (micros > 0).then_some(micros as f64 / 1e6);
        }
        mirrored.budget_reset_period = match period.as_str() {
            "daily" => "daily",
            "total" => "total",
            // Busbar has no week; a month with the same amount is stricter.
            _ => "monthly",
        };
    }
    let result = (|| -> busbar_db::Result<()> {
        state
            .repo
            .set_api_key_rate_windows(&id, rpm, tpm, rph, rpd, concurrency)?;
        state.repo.set_api_key_budget(&id, quota, queue)?;
        state
            .repo
            .set_api_key_period_budget(&id, micros, tokens, &period, alert, cutoff)?;
        state.repo.set_api_key_context_limit(&id, context_limit)?;
        state.repo.set_api_key_session_caps(
            &id,
            session_budget,
            session_iterations,
            session_required,
        )?;
        if let Some(v) = expires_at {
            state.repo.set_api_key_expiry(&id, v)?;
        }
        if let Some(v) = metadata {
            state.repo.set_api_key_metadata(&id, v)?;
        }
        if let Some(v) = name {
            state.repo.set_api_key_name(&id, v)?;
        }
        if let Some(v) = note {
            state.repo.set_api_key_note(&id, v)?;
        }
        if let Some(v) = plan_id {
            state.repo.set_api_key_plan(&id, v)?;
        }
        if mirrored != before {
            state.repo.set_api_key_busbar_limits(&id, &mirrored)?;
        }
        state.repo.set_api_key_rules(&id, &rules)?;
        if let Some(active) = req.is_active {
            state.repo.set_api_key_status(&id, active)?;
        }
        Ok(())
    })();
    if let Err(e) = result {
        return error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    busbar_auth::invalidate_api_key(&id);
    let mut body = json!({
        "status": "ok",
        "id": id,
        "planId": plan_id.unwrap_or_default(),
    });
    let mut limits = json!({
        "rpm": rpm, "tpm": tpm, "concurrency": concurrency,
        "rph": rph, "rpd": rpd,
        "tokenQuota": quota, "queueTimeoutMs": queue, "contextLimit": context_limit,
    });
    if let Ok(Some(key)) = state.repo.get_api_key_by_id(&id) {
        add_rule_fields(&mut body, &key);
        let busbar = key.busbar_limits();
        limits["maxBudgetUsd"] = json!(busbar.max_budget_usd);
        limits["budgetResetPeriod"] = json!(busbar.budget_reset_period);
        limits["maxRequestsPerMinute"] = json!(busbar.max_requests_per_minute);
    }
    body["limits"] = limits;
    (StatusCode::OK, Json(body)).into_response()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Toggle {
    is_active: Option<bool>,
}

async fn toggle(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    request: axum::extract::Request,
) -> Response {
    let bytes = match to_bytes(request.into_body(), 64 * 1024).await {
        Ok(v) => v,
        Err(_) => return error(StatusCode::BAD_REQUEST, "failed to read body"),
    };
    let is_active = if bytes.is_empty() {
        None
    } else {
        serde_json::from_slice::<Toggle>(&bytes)
            .ok()
            .and_then(|value| value.is_active)
    };
    let active = match is_active {
        Some(active) => active,
        None => match state.repo.get_api_key_by_id(&id) {
            Ok(Some(key)) => key.is_active != 1,
            Ok(None) => return error(StatusCode::NOT_FOUND, "api key not found"),
            Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        },
    };
    match state.repo.set_api_key_status(&id, active) {
        Ok(()) => {
            busbar_auth::invalidate_api_key(&id);
            (
                StatusCode::OK,
                Json(json!({"status":"ok","id":id,"isActive":active})),
            )
                .into_response()
        }
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn rotate(State(state): State<ApiState>, Path(id): Path<String>) -> Response {
    if id.is_empty() {
        return error(StatusCode::BAD_REQUEST, "missing apiKey id");
    }
    if !matches!(state.repo.get_api_key_by_id(&id), Ok(Some(_))) {
        return error(StatusCode::NOT_FOUND, "api key not found");
    }
    let key = format!("sk-{}", Uuid::new_v4().simple());
    match state.repo.rotate_api_key_secret(&id, &key, &mask(&key)) {
        Ok(()) => {
            busbar_auth::invalidate_api_key(&id);
            (
                StatusCode::OK,
                Json(json!({"status":"ok","id":id,"key":key})),
            )
                .into_response()
        }
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn reset_quota(State(state): State<ApiState>, Path(id): Path<String>) -> Response {
    if id.is_empty() {
        return error(StatusCode::BAD_REQUEST, "missing apiKey id");
    }
    let key = match state.repo.get_api_key_by_id(&id) {
        Ok(Some(key)) => key,
        Ok(None) => return error(StatusCode::NOT_FOUND, "api key not found"),
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    match state.repo.reset_api_key_quota(&id) {
        Ok(mark) => {
            let used = state.repo.get_api_key_token_usage_by_id(&id).unwrap_or(0);
            (StatusCode::OK, Json(json!({"status":"ok","id":id,"usedTokens":used,"tokenQuota":int_field(&key,"tokenQuota"),"contextLimit":int_field(&key,"contextLimit"),"quotaResetId":mark}))).into_response()
        }
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn get_models(State(state): State<ApiState>, Path(id): Path<String>) -> Response {
    if id.is_empty() {
        return error(StatusCode::BAD_REQUEST, "missing apiKey id");
    }
    let allowed = match state.repo.get_allowed_models(&id) {
        Ok(models) => models,
        Err(_) => {
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "failed to read model allowlist",
            );
        }
    };
    let key = match state.repo.get_api_key_by_id(&id) {
        Ok(key) => key,
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let columns = key.as_ref().and_then(ApiKey::model_access);
    let access = match state.repo.get_plans_for_keys(std::slice::from_ref(&id)) {
        Ok(plans) => merged_access(
            columns.clone(),
            &union_patterns(
                &allowed,
                plans.get(&id).map_or(&[][..], |p| &p.allowed_models[..]),
            ),
        ),
        Err(_) => json!({"restricted": true, "allow": []}),
    };
    let mut body = json!({"id": id, "models": allowed});
    if let Some(key) = &key {
        add_rule_fields(&mut body, key);
        body["limits"] = json!(key.busbar_limits());
    }
    // `keyAccess` is the key's own Busbar list, the one an edit of `access` writes.
    body["keyAccess"] = merged_access(columns, &[]);
    body["access"] = access;
    (StatusCode::OK, Json(body)).into_response()
}

async fn set_models(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    request: axum::extract::Request,
) -> Response {
    if id.is_empty() {
        return error(StatusCode::BAD_REQUEST, "missing apiKey id");
    }
    match state.repo.get_api_key_by_id(&id) {
        Ok(Some(_)) => {}
        Ok(None) => return error(StatusCode::NOT_FOUND, "api key not found"),
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
    let bytes = match to_bytes(request.into_body(), 1024 * 1024).await {
        Ok(v) => v,
        Err(_) => return error(StatusCode::BAD_REQUEST, "failed to read request body"),
    };
    let models = match parse_model_allowlist(&bytes) {
        Ok(models) => models,
        Err(message) => return error(StatusCode::BAD_REQUEST, message),
    };
    match state.repo.set_allowed_models(&id, &models) {
        Ok(()) => (
            StatusCode::OK,
            Json(json!({"status":"ok","id":id,"models":models})),
        )
            .into_response(),
        Err(_) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "failed to save model allowlist",
        ),
    }
}

struct PlanLookup(std::sync::Arc<busbar_db::repo::Repo>);

impl busbar_policy::policy::PlanSource for PlanLookup {
    fn get_plan(&self, id: &str) -> Option<busbar_policy::policy::Plan> {
        let plan = self.0.get_plan(id).ok().flatten()?;
        Some(busbar_policy::policy::Plan {
            id: plan.id,
            rpm: plan.rpm_limit as i32,
            tpm: plan.tpm_limit as i32,
            rph: plan.rph_limit as i32,
            rpd: plan.rpd_limit as i32,
            concurrency: plan.concurrency_limit as i32,
            limit_micros: plan.limit_micros,
            limit_tokens: plan.limit_tokens,
            period: plan.period,
            alert_pct: plan.alert_pct as i32,
            hard_cutoff: plan.hard_cutoff != 0,
            allowed_models: plan.allowed_models,
        })
    }
}

struct Ledger<'a>(&'a busbar_db::repo::Repo);

impl busbar_policy::budget::Reader for Ledger<'_> {
    fn spend_for_key_since(
        &self,
        raw_key: &str,
        since: &str,
    ) -> Result<busbar_policy::budget::Spend, String> {
        self.0
            .spend_for_key_since(raw_key, since)
            .map_err(|e| e.to_string())
    }
}

fn limit_field(key: &ApiKey, name: &str) -> Option<i32> {
    key.extra
        .get(name)
        .and_then(Value::as_i64)
        .map(|v| v as i32)
}

/// Plan first, then the key's own positive overrides: the request path's resolution.
fn resolved_limits(state: &ApiState, key: &ApiKey) -> busbar_policy::budget::Limits {
    let text = |name: &str| {
        key.extra
            .get(name)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    let overrides = busbar_policy::policy::KeyOverrides {
        plan_id: Some(text("planId")).filter(|id| !id.is_empty()),
        rpm: limit_field(key, "rateLimitRPM"),
        tpm: limit_field(key, "rateLimitTPM"),
        rph: limit_field(key, "rateLimitRPH"),
        rpd: limit_field(key, "rateLimitRPD"),
        concurrency: limit_field(key, "rateLimitConcurrency"),
        queue_timeout_ms: limit_field(key, "queueTimeoutMs"),
        token_quota: limit_field(key, "tokenQuota"),
        limit_micros: int_field(key, "limitMicros"),
        limit_tokens: int_field(key, "limitTokens"),
        period: text("budgetPeriod"),
        alert_pct: int_field(key, "alertPct") as i32,
        hard_cutoff: key.extra.get("hardCutoff").is_some_and(|v| {
            v.as_bool()
                .unwrap_or_else(|| v.as_i64().unwrap_or_default() != 0)
        }),
    };
    let plans = PlanLookup(state.repo.clone());
    let effective = busbar_policy::policy::resolve(Some(&plans), Some(&overrides));
    busbar_policy::budget::Limits {
        limit_micros: effective.limit_micros,
        limit_tokens: effective.limit_tokens,
        period: effective.period,
        alert_pct: effective.alert_pct,
        hard_cutoff: effective.hard_cutoff,
    }
}

fn budget_payload(
    id: &str,
    limits: &busbar_policy::budget::Limits,
    assessment: &busbar_policy::budget::Assessment,
    note: &str,
) -> Value {
    use busbar_policy::budget::Status;
    let status = match assessment.status {
        Status::Ok => "ok",
        Status::Approaching => "approaching",
        Status::Exhausted => "exhausted",
    };
    let mut body = json!({
        "id": id,
        "limitMicros": limits.limit_micros,
        "limitTokens": limits.limit_tokens,
        "period": if limits.period.is_empty() { "monthly" } else { limits.period.as_str() },
        "alertPct": limits.alert_pct,
        "hardCutoff": limits.hard_cutoff,
        "armed": limits.armed(),
        "spentMicros": assessment.spend.micros,
        "spentTokens": assessment.spend.tokens,
        "remainingMicros": assessment.remaining_micros,
        "remainingTokens": assessment.remaining_tokens,
        "resetAt": assessment.reset_at,
        "status": status,
    });
    if !note.is_empty() {
        body["note"] = json!(note);
    }
    body
}

async fn get_budget(State(state): State<ApiState>, Path(id): Path<String>) -> Response {
    if id.is_empty() {
        return error(StatusCode::BAD_REQUEST, "missing apiKey id");
    }
    let key = match state.repo.get_api_key_by_id(&id) {
        Ok(Some(key)) => key,
        Ok(None) => return error(StatusCode::NOT_FOUND, "api key not found"),
        Err(_) => return error(StatusCode::INTERNAL_SERVER_ERROR, "failed to read api key"),
    };
    let limits = resolved_limits(&state, &key);
    // A hashed row cannot be attributed in the ledger; say so instead of inventing zero.
    if is_hashed_api_key(&key.key) {
        let unmeasured = busbar_policy::budget::Assessment {
            limits: limits.clone(),
            ..Default::default()
        };
        let note = "the key's secret is hashed and cannot be attributed in the usage ledger; period spend is not measured for this key";
        return (
            StatusCode::OK,
            Json(budget_payload(&id, &limits, &unmeasured, note)),
        )
            .into_response();
    }
    let repo = state.repo.clone();
    let measured = tokio::task::spawn_blocking({
        let limits = limits.clone();
        move || {
            let now = chrono::Utc::now();
            let since = busbar_policy::budget::resolve_window(&limits.period, now).since;
            // A USD limit cannot see what has no price, so the answer names it.
            let unpriced = if limits.limit_micros > 0 {
                let rows = repo.free_usage_for_key_since(&key.key, &since).map_err(|e| e.to_string())?;
                rows.into_iter()
                    .filter(|(provider, model, _, tokens)| {
                        busbar_policy::pricing::is_unpriced(provider, model, 0.0, *tokens)
                    })
                    .map(|(provider, model, requests, tokens)| {
                        json!({"provider": provider, "model": model, "requests": requests, "tokens": tokens})
                    })
                    .collect()
            } else {
                Vec::new()
            };
            busbar_policy::budget::assess(Some(&Ledger(&repo)), &key.key, limits, now)
                .map(|assessment| (assessment, unpriced))
        }
    })
    .await;
    match measured {
        Ok(Ok((assessment, unpriced))) => {
            let mut body = budget_payload(&id, &limits, &assessment, "");
            if !unpriced.is_empty() {
                body["unpriced"] = Value::Array(unpriced);
            }
            (StatusCode::OK, Json(body)).into_response()
        }
        _ => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "failed to measure period spend",
        ),
    }
}
