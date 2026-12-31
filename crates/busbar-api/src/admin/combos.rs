use crate::ApiState;
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post, put},
};
use busbar_chat::combo::smart;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route("/api/combos", get(list_combos).post(create_combo))
        .route("/api/combos/{id}", put(update_combo).delete(delete_combo))
        .route("/api/variants", post(create_variant))
        .route(
            "/api/variants/{name}",
            put(update_variant).delete(delete_variant),
        )
}
fn error(status: StatusCode, message: impl Into<String>) -> Response {
    crate::media::error_json::json_error(status, message)
}

fn alias_name_conflict(state: &ApiState, name: &str) -> Result<Option<Response>, busbar_db::Error> {
    let name = name.trim();
    if name.is_empty() {
        return Ok(None);
    }
    if !state.repo.get_model_alias(name)?.is_empty() {
        let detail = format!(
            "a model alias \"{name}\" already resolves this name, and a combo is consulted before an alias, so the alias would be unreachable; rename one of them"
        );
        return Ok(Some((StatusCode::CONFLICT, Json(json!({"error":detail,"code":"MODEL_ALIAS_CONFLICT","name":name,"details":detail}))).into_response()));
    }
    Ok(None)
}
async fn body<T: for<'de> Deserialize<'de>>(body: Body) -> Result<T, Response> {
    let b = to_bytes(body, 1024 * 1024)
        .await
        .map_err(|_| error(StatusCode::BAD_REQUEST, "failed to read body"))?;
    serde_json::from_slice(&b).map_err(|_| error(StatusCode::BAD_REQUEST, "invalid JSON"))
}
async fn list_combos(State(state): State<ApiState>) -> Response {
    super::default_combos::refresh_best_effort(&state);
    match state.repo.get_combos_for_dashboard() {
        Ok(mut combos) => {
            for combo in &mut combos {
                let origin = super::default_combos::origin(&state, combo);
                combo.extra.insert("origin".into(), json!(origin));
                // Go `ComboRulesByID`: a combo without rules carries no `matchRules` at all.
                if !busbar_db::repo::combo_rules_present(&combo.match_rules) {
                    combo.match_rules.clear();
                    continue;
                }
                // Unreadable stored rules leave the combo routing on its stored models.
                match smart::parse_rules(&combo.match_rules) {
                    Ok(rules) => combo.auto_members = smart::auto_members(&rules),
                    Err(error) => tracing::warn!(combo = %combo.name, %error, "stored rules unreadable"),
                }
            }
            (StatusCode::OK, Json(combos)).into_response()
        }
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ComboInput {
    id: Option<String>,
    #[serde(default)]
    name: String,
    kind: Option<String>,
    models: Option<Value>,
    strategy: Option<String>,
    custom_prompt: Option<String>,
    match_rules: Option<Value>,
    fallback_status_codes: Option<Vec<i64>>,
}

fn parse_fallback_codes(codes: Option<Vec<i64>>) -> Result<Option<String>, String> {
    let Some(codes) = codes else { return Ok(None) };
    if let Some(code) = codes.iter().find(|code| !(100..=599).contains(*code)) {
        return Err(format!(
            "fallbackStatusCodes must be HTTP status codes, got {code}"
        ));
    }
    if codes.is_empty() {
        return Ok(Some(String::new()));
    }
    serde_json::to_string(&codes)
        .map(Some)
        .map_err(|e| e.to_string())
}
fn models(raw: Value) -> Result<String, String> {
    let entries = if let Some(s) = raw.as_str() {
        serde_json::from_str::<Value>(s)
            .map_err(|_| "models must contain valid model IDs".to_owned())?
    } else {
        raw
    };
    let arr = entries
        .as_array()
        .ok_or_else(|| "models must contain valid model IDs".to_owned())?;
    let mut ids = Vec::with_capacity(arr.len());
    for item in arr {
        let id = if let Some(s) = item.as_str() {
            Some(s.to_owned())
        } else {
            item.get("fullModel")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or_else(|| {
                    item.get("provider")
                        .and_then(Value::as_str)
                        .zip(item.get("model").and_then(Value::as_str))
                        .map(|(p, m)| format!("{p}/{m}"))
                })
        };
        let Some(id) = id.filter(|s| !s.trim().is_empty()) else {
            return Err("models must contain valid model IDs".into());
        };
        ids.push(id)
    }
    serde_json::to_string(&ids).map_err(|_| "invalid models".into())
}
/// The strategies the dashboard offers; `inherit` follows the global setting.
const STRATEGIES: [&str; 15] = [
    "inherit",
    "fallback",
    "round-robin",
    "sticky",
    "capacity",
    "smart",
    "fusion",
    "tokenmaxxing",
    "expiry-first",
    "cascade",
    "lkgp",
    "least-used",
    "usage-based",
    "random",
    "strict-random",
];

/// The `strategy` a request sent, `None` when it sent none.
fn sent_strategy(strategy: Option<&str>) -> Result<Option<&str>, Response> {
    let Some(strategy) = strategy.map(str::trim).filter(|strategy| !strategy.is_empty()) else {
        return Ok(None);
    };
    if !STRATEGIES.contains(&strategy) {
        return Err(error(
            StatusCode::BAD_REQUEST,
            format!("unknown combo strategy {strategy:?}; use one of: {}", STRATEGIES.join(", ")),
        ));
    }
    Ok(Some(strategy))
}

fn save_strategy(state: &ApiState, combo: &str, strategy: Option<&str>) -> busbar_db::Result<()> {
    let Some(strategy) = strategy else {
        return Ok(());
    };
    let chosen = (strategy != "inherit").then_some(strategy);
    busbar_db::settings::choose_combo_strategy(&state.db, combo, chosen)
}

async fn create_combo(State(state): State<ApiState>, request: axum::extract::Request) -> Response {
    let req = match body::<ComboInput>(request.into_body()).await {
        Ok(v) => v,
        Err(e) => return e,
    };
    if req.name.is_empty() {
        return error(StatusCode::BAD_REQUEST, "missing combo name");
    }
    if req.kind.as_deref() == Some("variant") {
        return error(
            StatusCode::BAD_REQUEST,
            "variant combos are generated by POST /api/variants; use that endpoint",
        );
    }
    let rules = match super::combos_extra::decode_combo_rules(req.match_rules.as_ref()) {
        Ok(v) => v,
        Err(response) => return response,
    };
    let codes = match parse_fallback_codes(req.fallback_status_codes) {
        Ok(v) => v,
        Err(e) => return error(StatusCode::BAD_REQUEST, e),
    };
    match alias_name_conflict(&state, req.name.trim()) {
        Ok(Some(response)) => return response,
        Ok(None) => (),
        Err(error_) => return error(StatusCode::INTERNAL_SERVER_ERROR, error_.to_string()),
    }
    let models = match req.models.map(models).transpose() {
        Ok(Some(value)) => value,
        Ok(None) => "[]".into(),
        Err(message) => return error(StatusCode::BAD_REQUEST, message),
    };
    let id = req
        .id
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    let strategy = match sent_strategy(req.strategy.as_deref()) {
        Ok(v) => v,
        Err(response) => return response,
    };
    match state.repo.create_combo(
        &id,
        &req.name,
        req.kind.as_deref(),
        &models,
        req.custom_prompt.as_deref().unwrap_or_default(),
        strategy.unwrap_or("fallback"),
    ) {
        Ok(()) => {
            if let Err(error_) = save_strategy(&state, &req.name, strategy) {
                return error(StatusCode::INTERNAL_SERVER_ERROR, error_.to_string());
            }
            if let Some(raw) = codes.as_deref()
                && let Err(error_) = state.repo.set_combo_fallback_codes(&id, raw)
            {
                return error(StatusCode::INTERNAL_SERVER_ERROR, error_.to_string());
            }
            if let Some(raw) = rules.as_deref()
                && let Err(error_) = state.repo.set_combo_rules(&id, raw)
            {
                return error(StatusCode::INTERNAL_SERVER_ERROR, error_.to_string());
            }
            // A combo created with rules is populated immediately.
            super::combos_extra::reconcile_best_effort(&state, "combo created");
            (StatusCode::OK, Json(json!({"status":"ok","id":id}))).into_response()
        }
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}
async fn update_combo(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    request: axum::extract::Request,
) -> Response {
    let req = match body::<ComboInput>(request.into_body()).await {
        Ok(v) => v,
        Err(e) => return e,
    };
    let existing = match state.repo.get_combo_by_id(&id) {
        Ok(Some(combo)) => combo,
        Ok(None) => return error(StatusCode::NOT_FOUND, "combo not found"),
        Err(error_) => return error(StatusCode::INTERNAL_SERVER_ERROR, error_.to_string()),
    };
    let name = if req.name.is_empty() {
        existing.name.clone()
    } else {
        req.name
    };
    let kind = req.kind.filter(|kind| !kind.is_empty()).or(existing.kind);
    let sent_models = req.models.is_some();
    let mut models = match req.models.map(models).transpose() {
        Ok(Some(value)) => value,
        Ok(None) => existing.models.clone(),
        Err(message) => return error(StatusCode::BAD_REQUEST, message),
    };
    let prompt = req.custom_prompt.unwrap_or(existing.custom_prompt);
    let rules = match super::combos_extra::decode_combo_rules(req.match_rules.as_ref()) {
        Ok(v) => v,
        Err(response) => return response,
    };
    let codes = match parse_fallback_codes(req.fallback_status_codes) {
        Ok(v) => v,
        Err(e) => return error(StatusCode::BAD_REQUEST, e),
    };
    if let (Some(new_raw), false) = (rules.as_deref(), sent_models) {
        // Replacing the rule list without a model list: normalize the stored
        // members and drop the ones the removed rules owned, or a model the
        // operator just un-matched would sit in the combo as a pin forever.
        let mut members = models_from_stored(&existing.models);
        let old = smart::parse_rules(&existing.match_rules);
        let new = smart::parse_rules(new_raw);
        if let (Ok(old), Ok(new)) = (old, new) {
            let kept = smart::auto_members(&new);
            let orphans = smart::auto_members(&old)
                .into_iter()
                .filter(|member| !kept.contains(member))
                .collect::<Vec<_>>();
            members.retain(|member| !orphans.contains(member));
        }
        if let Ok(encoded) = serde_json::to_string(&members) {
            models = encoded;
        }
    }
    if name != existing.name {
        match alias_name_conflict(&state, &name) {
            Ok(Some(response)) => return response,
            Ok(None) => (),
            Err(error_) => return error(StatusCode::INTERNAL_SERVER_ERROR, error_.to_string()),
        }
    }
    let strategy = match sent_strategy(req.strategy.as_deref()) {
        Ok(v) => v,
        Err(response) => return response,
    };
    match state.repo.update_dashboard_combo(
        &id,
        &name,
        kind.as_deref().unwrap_or(""),
        &models,
        strategy.unwrap_or(""),
        &prompt,
    ) {
        Ok(()) => {
            if let Err(error_) = save_strategy(&state, &name, strategy) {
                return error(StatusCode::INTERNAL_SERVER_ERROR, error_.to_string());
            }
            if let Some(raw) = codes.as_deref()
                && let Err(error_) = state.repo.set_combo_fallback_codes(&id, raw)
            {
                return error(StatusCode::INTERNAL_SERVER_ERROR, error_.to_string());
            }
            if let Some(raw) = rules.as_deref()
                && let Err(error_) = state.repo.set_combo_rules(&id, raw)
            {
                return error(StatusCode::INTERNAL_SERVER_ERROR, error_.to_string());
            }
            // An edited rule list is applied immediately.
            super::combos_extra::reconcile_best_effort(&state, "combo updated");
            (StatusCode::OK, Json(json!({"status":"ok","id":id}))).into_response()
        }
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}
/// Go `normalizeComboModelIDs`, falling back to a plain id list.
fn models_from_stored(raw: &str) -> Vec<String> {
    models(Value::String(raw.to_owned()))
        .ok()
        .and_then(|normalized| serde_json::from_str(&normalized).ok())
        .or_else(|| serde_json::from_str(raw).ok())
        .unwrap_or_default()
}
async fn delete_combo(State(state): State<ApiState>, Path(id): Path<String>) -> Response {
    match state.repo.delete_combo(&id) {
        Ok(()) => (StatusCode::OK, Json(json!({"status":"ok","id":id}))).into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}
/// Go's variant body: every field optional, `model` names the backing model.
#[derive(Deserialize, Default)]
#[serde(default)]
struct VariantInput {
    name: String,
    model: String,
    prompt: String,
}
fn variant_conflict(name: &str, detail: String) -> Response {
    (
        StatusCode::CONFLICT,
        Json(json!({"error":detail,"code":"VARIANT_NAME_CONFLICT","name":name,"details":detail})),
    )
        .into_response()
}
async fn create_variant(
    State(state): State<ApiState>,
    request: axum::extract::Request,
) -> Response {
    let req = match body::<VariantInput>(request.into_body()).await {
        Ok(v) => v,
        Err(e) => return e,
    };
    let name = req.name.trim();
    if name.is_empty() {
        return error(StatusCode::BAD_REQUEST, "missing variant name");
    }
    if req.prompt.trim().is_empty() {
        return error(StatusCode::BAD_REQUEST, "missing variant prompt");
    }
    match alias_name_conflict(&state, name) {
        Ok(Some(conflict)) => return conflict,
        Ok(None) => {}
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
    let taken = format!("a variant named \"{name}\" already exists; rename it or delete it first");
    match state.repo.get_variant(name) {
        Ok(Some(_)) => return variant_conflict(name, taken),
        Ok(None) => {}
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
    match state.repo.create_variant(name, req.model.trim(), &req.prompt) {
        Ok(()) => (StatusCode::OK, Json(json!({"status":"ok","name":name}))).into_response(),
        Err(busbar_db::Error::Conflict(_)) => variant_conflict(name, taken),
        Err(e) => error(StatusCode::BAD_REQUEST, e.to_string()),
    }
}
async fn update_variant(
    State(state): State<ApiState>,
    Path(name): Path<String>,
    request: axum::extract::Request,
) -> Response {
    let current = name.trim();
    if current.is_empty() {
        return error(StatusCode::BAD_REQUEST, "missing variant name");
    }
    let req = match body::<VariantInput>(request.into_body()).await {
        Ok(v) => v,
        Err(e) => return e,
    };
    let new_name = req.name.trim();
    let taken = format!("a variant named \"{new_name}\" already exists; rename that one first");
    if !new_name.is_empty() && new_name != current {
        match alias_name_conflict(&state, new_name) {
            Ok(Some(conflict)) => return conflict,
            Ok(None) => {}
            Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        }
        match state.repo.get_variant(new_name) {
            Ok(Some(_)) => return variant_conflict(new_name, taken),
            Ok(None) => {}
            Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        }
    }
    match state
        .repo
        .update_variant(current, new_name, req.model.trim(), &req.prompt)
    {
        Ok(()) => {
            let shown = if new_name.is_empty() { current } else { new_name };
            (StatusCode::OK, Json(json!({"status":"ok","name":shown}))).into_response()
        }
        Err(busbar_db::Error::Conflict(_)) => variant_conflict(new_name, taken),
        Err(busbar_db::Error::NotFound(_)) => error(
            StatusCode::NOT_FOUND,
            format!("variant {current}: variant not found"),
        ),
        Err(e) => error(StatusCode::BAD_REQUEST, e.to_string()),
    }
}
async fn delete_variant(State(state): State<ApiState>, Path(name): Path<String>) -> Response {
    let name = name.trim().to_owned();
    if name.is_empty() {
        return error(StatusCode::BAD_REQUEST, "missing variant name");
    }
    match state.repo.get_variant(&name) {
        Ok(Some(_)) => {}
        Ok(None) => return error(StatusCode::NOT_FOUND, "variant not found"),
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
    match state.repo.delete_variant(&name) {
        Ok(()) => (StatusCode::OK, Json(json!({"status":"ok","name":name}))).into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}
