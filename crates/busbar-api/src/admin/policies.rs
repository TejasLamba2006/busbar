use crate::ApiState;
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
};
use busbar_db::repo::Plan;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::keys_support::{clean_patterns, validate_allowlist};

const MAX_NAME_LEN: usize = 200;
const MAX_DESCRIPTION_LEN: usize = 2000;
const MAX_PLAN_MODELS: usize = 200;

pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route("/api/plans", get(plans).post(create_plan))
        .route(
            "/api/plans/{id}",
            get(get_plan).put(update_plan).delete(delete_plan),
        )
        .route("/api/plans/{id}/keys", get(plan_keys))
}

fn error(status: StatusCode, message: impl Into<String>) -> Response {
    crate::media::error_json::json_error(status, message)
}

async fn parse<T: for<'de> Deserialize<'de>>(b: Body) -> Result<T, Response> {
    let b = to_bytes(b, 1024 * 1024)
        .await
        .map_err(|_| error(StatusCode::BAD_REQUEST, "failed to read request body"))?;
    serde_json::from_slice(&b).map_err(|_| error(StatusCode::BAD_REQUEST, "invalid JSON"))
}

/// Wire shape of a plan read; timestamps are RFC3339 UTC strings.
fn plan_json(p: &Plan) -> Value {
    json!({
        "id": p.id,
        "name": p.name,
        "description": p.description,
        "limitMicros": p.limit_micros,
        "limitTokens": p.limit_tokens,
        "rpmLimit": p.rpm_limit,
        "tpmLimit": p.tpm_limit,
        "rphLimit": p.rph_limit,
        "rpdLimit": p.rpd_limit,
        "concurrencyLimit": p.concurrency_limit,
        "period": p.period,
        "alertPct": p.alert_pct,
        "hardCutoff": p.hard_cutoff != 0,
        "allowedModels": p.allowed_models,
        "createdAt": p.created_at,
        "updatedAt": p.updated_at,
    })
}

async fn plans(State(s): State<ApiState>) -> Response {
    match s.repo.list_plans("default") {
        Ok(v) => {
            let plans: Vec<Value> = v.iter().map(plan_json).collect();
            (StatusCode::OK, Json(json!({"plans": plans}))).into_response()
        }
        Err(_) => error(StatusCode::INTERNAL_SERVER_ERROR, "failed to list plans"),
    }
}

/// Every field optional so PUT can tell "leave it" from "set it to zero".
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct PlanInput {
    name: Option<String>,
    description: Option<String>,
    limit_micros: Option<i64>,
    limit_tokens: Option<i64>,
    rpm_limit: Option<i64>,
    tpm_limit: Option<i64>,
    rph_limit: Option<i64>,
    rpd_limit: Option<i64>,
    concurrency_limit: Option<i64>,
    period: Option<String>,
    alert_pct: Option<i64>,
    hard_cutoff: Option<bool>,
    allowed_models: Option<Vec<String>>,
}

/// Merges a partial request onto `base`: what an omitted field keeps.
fn plan_from_request(req: PlanInput, mut plan: Plan) -> Result<Plan, String> {
    if let Some(name) = req.name {
        plan.name = name.trim().to_owned();
    }
    if plan.name.is_empty() {
        return Err("name is required".into());
    }
    if plan.name.len() > MAX_NAME_LEN {
        return Err("name is too long".into());
    }
    if let Some(description) = req.description {
        plan.description = description.trim().to_owned();
    }
    if plan.description.len() > MAX_DESCRIPTION_LEN {
        return Err("description is too long".into());
    }
    macro_rules! set {
        ($field:ident, $value:expr) => {
            if let Some(v) = $value {
                plan.$field = v;
            }
        };
    }
    set!(limit_micros, req.limit_micros);
    set!(limit_tokens, req.limit_tokens);
    set!(rpm_limit, req.rpm_limit);
    set!(tpm_limit, req.tpm_limit);
    set!(rph_limit, req.rph_limit);
    set!(rpd_limit, req.rpd_limit);
    set!(concurrency_limit, req.concurrency_limit);
    set!(alert_pct, req.alert_pct);
    if let Some(cutoff) = req.hard_cutoff {
        plan.hard_cutoff = i64::from(cutoff);
    }
    if let Some(period) = req.period {
        plan.period = period.trim().to_owned();
    }
    if let Some(models) = req.allowed_models {
        let models = validate_allowlist(clean_patterns(&models))?;
        if models.len() > MAX_PLAN_MODELS {
            return Err(format!("too many allowed models (limit {MAX_PLAN_MODELS})"));
        }
        plan.allowed_models = models;
    }
    if plan.limit_micros < 0 || plan.limit_tokens < 0 {
        return Err("budget limits must be zero (unlimited) or positive".into());
    }
    if [
        plan.rpm_limit,
        plan.tpm_limit,
        plan.rph_limit,
        plan.rpd_limit,
        plan.concurrency_limit,
    ]
    .iter()
    .any(|v| *v < 0)
    {
        return Err("rate limits must be zero (unlimited) or positive".into());
    }
    if !busbar_db::repo::is_valid_plan_period(&plan.period) {
        return Err("period must be one of daily, weekly, monthly, total".into());
    }
    if !(0..=100).contains(&plan.alert_pct) {
        return Err("alertPct must be between 0 and 100".into());
    }
    Ok(plan)
}

fn blank_plan() -> Plan {
    serde_json::from_value(
        json!({"id": "", "name": "", "period": "monthly", "alertPct": 0, "hardCutoff": 0}),
    )
    .expect("static plan shape")
}

async fn create_plan(State(s): State<ApiState>, req: axum::extract::Request) -> Response {
    let r = match parse::<PlanInput>(req.into_body()).await {
        Ok(v) => v,
        Err(e) => return e,
    };
    let mut plan = match plan_from_request(r, blank_plan()) {
        Ok(plan) => plan,
        Err(message) => return error(StatusCode::BAD_REQUEST, message),
    };
    plan.id = Uuid::new_v4().to_string();
    plan.tenant_id = "default".into();
    if s.repo.create_plan(&plan).is_err() {
        return error(StatusCode::INTERNAL_SERVER_ERROR, "failed to create plan");
    }
    match s.repo.get_plan(&plan.id) {
        Ok(Some(stored)) => (StatusCode::OK, Json(plan_json(&stored))).into_response(),
        _ => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "failed to read the new plan",
        ),
    }
}

async fn get_plan(State(s): State<ApiState>, Path(id): Path<String>) -> Response {
    match s.repo.get_plan(&id) {
        Ok(Some(p)) => (StatusCode::OK, Json(plan_json(&p))).into_response(),
        _ => error(StatusCode::NOT_FOUND, "plan not found"),
    }
}

async fn update_plan(
    State(s): State<ApiState>,
    Path(id): Path<String>,
    req: axum::extract::Request,
) -> Response {
    let body = match to_bytes(req.into_body(), 1024 * 1024).await {
        Ok(b) => b,
        Err(_) => return error(StatusCode::BAD_REQUEST, "failed to read request body"),
    };
    let existing = match s.repo.get_plan(&id) {
        Ok(Some(p)) => p,
        _ => return error(StatusCode::NOT_FOUND, "plan not found"),
    };
    let Ok(input) = serde_json::from_slice::<PlanInput>(&body) else {
        return error(StatusCode::BAD_REQUEST, "invalid JSON");
    };
    let tenant = existing.tenant_id.clone();
    let mut plan = match plan_from_request(input, existing) {
        Ok(plan) => plan,
        Err(message) => return error(StatusCode::BAD_REQUEST, message),
    };
    plan.id = id.clone();
    plan.tenant_id = tenant;
    if s.repo.update_plan(&plan).is_err() {
        return error(StatusCode::INTERNAL_SERVER_ERROR, "failed to update plan");
    }
    match s.repo.get_plan(&id) {
        Ok(Some(stored)) => (StatusCode::OK, Json(plan_json(&stored))).into_response(),
        _ => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "failed to read the updated plan",
        ),
    }
}

async fn delete_plan(State(s): State<ApiState>, Path(id): Path<String>) -> Response {
    match s.repo.count_plan_keys(&id) {
        Ok(n) if n > 0 => {
            return (
                StatusCode::CONFLICT,
                Json(json!({"error": format!("{n} api key(s) still use this plan"), "keys": n})),
            )
                .into_response();
        }
        Err(_) => {
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "failed to count the plan's keys",
            );
        }
        _ => (),
    }
    match s.repo.delete_plan(&id) {
        Ok(()) => (StatusCode::OK, Json(json!({"status":"ok","id":id}))).into_response(),
        Err(_) => error(StatusCode::INTERNAL_SERVER_ERROR, "failed to delete plan"),
    }
}

async fn plan_keys(State(s): State<ApiState>, Path(id): Path<String>) -> Response {
    match s.repo.count_plan_keys(&id) {
        Ok(n) => (StatusCode::OK, Json(json!({"id":id,"keys":n}))).into_response(),
        Err(_) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "failed to count the plan's keys",
        ),
    }
}
