use crate::ApiState;
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, put},
};
use busbar_db::repo::GuardrailPolicy;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route(
            "/api/guardrails/policies",
            get(policies).post(create_policy),
        )
        .route(
            "/api/guardrails/policies/{id}",
            put(update_policy).delete(delete_policy),
        )
        .route("/api/guardrails/logs", get(logs))
        .route("/api/guardrails/stats", get(stats))
}
fn error(s: StatusCode, m: impl Into<String>) -> Response {
    crate::media::error_json::json_error(s, m)
}
async fn parse<T: for<'de> Deserialize<'de>>(b: Body) -> Result<T, Response> {
    let b = to_bytes(b, 1024 * 1024)
        .await
        .map_err(|_| error(StatusCode::BAD_REQUEST, "failed to read body"))?;
    serde_json::from_slice(&b).map_err(|_| error(StatusCode::BAD_REQUEST, "invalid JSON"))
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PolicyInput {
    id: Option<String>,
    #[serde(default = "default_scope")]
    scope: String,
    #[serde(default)]
    scope_id: String,
    name: String,
    enabled: Option<bool>,
    #[serde(default)]
    config: Value,
    tenant_id: Option<String>,
}
fn nonempty_name(name: &str) -> Option<&str> {
    let name = name.trim();
    (!name.is_empty()).then_some(name)
}

fn valid_scope(scope: &str) -> bool {
    matches!(scope, "global" | "provider" | "model" | "chain" | "apikey")
}

pub(super) fn validate_guardrail_config(config: &Value) -> Result<(), &'static str> {
    let Some(raw) = config.as_str() else {
        return Err("invalid guardrail config");
    };
    if raw.trim().is_empty() {
        return Err("guardrail config is empty");
    }
    let parsed: Value = serde_json::from_str(raw).map_err(|_| "invalid guardrail config JSON")?;
    let detectors = parsed.get("detectors").and_then(Value::as_array);
    let patterns = parsed.get("customPatterns").and_then(Value::as_array);
    if detectors.is_none_or(Vec::is_empty) && patterns.is_none_or(Vec::is_empty) {
        return Err("guardrail config has no detectors");
    }
    if detectors.is_some_and(|detectors| {
        detectors.iter().any(|detector| {
            !matches!(
                detector.as_str(),
                Some("pii" | "injection" | "secrets" | "custom")
            )
        })
    }) {
        return Err("guardrail config has unknown detector");
    }
    if !matches!(
        parsed.get("action").and_then(Value::as_str),
        Some("allow" | "log_only" | "warn" | "mask" | "block")
    ) {
        return Err("guardrail config has unknown action");
    }
    if patterns.is_some_and(|patterns| {
        patterns.iter().any(|pattern| {
            let regex = pattern
                .get("regex")
                .and_then(Value::as_str)
                .unwrap_or_default();
            regex.trim().is_empty() || regex::Regex::new(regex).is_err()
        })
    }) {
        return Err("invalid custom guardrail pattern");
    }
    Ok(())
}

fn default_scope() -> String {
    "global".into()
}
fn policy(id: String, r: PolicyInput) -> GuardrailPolicy {
    GuardrailPolicy {
        id,
        tenant_id: r.tenant_id.unwrap_or_else(|| "default".into()),
        scope: r.scope,
        scope_id: r.scope_id,
        name: r.name,
        enabled: r.enabled.unwrap_or(true) as i64,
        config: r.config,
        created_at: String::new(),
        updated_at: String::new(),
        extra: Default::default(),
    }
}
fn policy_json(policy: &GuardrailPolicy) -> Value {
    json!({
        "id": policy.id,
        "tenantId": policy.tenant_id,
        "scope": policy.scope,
        "scopeId": policy.scope_id,
        "name": policy.name,
        "enabled": policy.enabled != 0,
        "config": policy.config.as_str().and_then(|raw| serde_json::from_str::<Value>(raw).ok()).unwrap_or_else(|| policy.config.clone()),
        "createdAt": policy.created_at,
        "updatedAt": policy.updated_at,
    })
}

#[derive(Deserialize)]
struct PolicyListQuery {
    scope: Option<String>,
}

async fn policies(State(s): State<ApiState>, Query(query): Query<PolicyListQuery>) -> Response {
    let Some(scope) = query.scope.filter(|scope| valid_scope(scope)) else {
        return error(StatusCode::BAD_REQUEST, "scope is required");
    };
    match s.repo.list_guardrail_policies_for_scope(&scope) {
        Ok(v) => (
            StatusCode::OK,
            Json(v.iter().map(policy_json).collect::<Vec<_>>()),
        )
            .into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}
async fn create_policy(State(s): State<ApiState>, req: axum::extract::Request) -> Response {
    let r = match parse::<PolicyInput>(req.into_body()).await {
        Ok(v) => v,
        Err(e) => return e,
    };
    let Some(name) = nonempty_name(&r.name).map(str::to_owned) else {
        return error(StatusCode::BAD_REQUEST, "name is required");
    };
    if !valid_scope(&r.scope) {
        return error(
            StatusCode::BAD_REQUEST,
            "scope must be one of global, provider, model, chain, apikey",
        );
    }
    if let Err(message) = validate_guardrail_config(&r.config) {
        return error(StatusCode::BAD_REQUEST, message);
    }
    let mut r = r;
    r.name = name;
    let id = r.id.clone().unwrap_or_else(|| Uuid::new_v4().to_string());
    let p = policy(id, r);
    match s.repo.create_guardrail_policy(&p) {
        Ok(()) => {
            // Go fills `CreatedAt`/`UpdatedAt` on the struct it answers with; here the store stamps them.
            let stored = s.repo.get_guardrail_policy(&p.id).ok().flatten().unwrap_or(p);
            (StatusCode::OK, Json(policy_json(&stored))).into_response()
        }
        Err(e) if e.to_string().contains("UNIQUE constraint failed") => error(
            StatusCode::CONFLICT,
            "a policy already exists for this scope; edit or delete it first",
        ),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}
async fn update_policy(
    State(s): State<ApiState>,
    Path(id): Path<String>,
    req: axum::extract::Request,
) -> Response {
    let Some(existing) = (match s.repo.get_guardrail_policy(&id) {
        Ok(policy) => policy,
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }) else {
        return error(StatusCode::NOT_FOUND, "guardrail policy not found");
    };
    let r = match parse::<PolicyInput>(req.into_body()).await {
        Ok(v) => v,
        Err(e) => return e,
    };
    let Some(name) = nonempty_name(&r.name).map(str::to_owned) else {
        return error(StatusCode::BAD_REQUEST, "name is required");
    };
    if !valid_scope(&r.scope) {
        return error(
            StatusCode::BAD_REQUEST,
            "scope must be one of global, provider, model, chain, apikey",
        );
    }
    if let Err(message) = validate_guardrail_config(&r.config) {
        return error(StatusCode::BAD_REQUEST, message);
    }
    let mut r = r;
    r.name = name;
    let mut p = policy(id, r);
    p.tenant_id = existing.tenant_id;
    match s.repo.update_guardrail_policy(&p) {
        Ok(()) => match s.repo.get_guardrail_policy(&p.id) {
            Ok(Some(updated)) => (StatusCode::OK, Json(policy_json(&updated))).into_response(),
            Ok(None) => error(StatusCode::NOT_FOUND, "guardrail policy not found"),
            Err(database_error) => error(StatusCode::INTERNAL_SERVER_ERROR, database_error.to_string()),
        },
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}
async fn delete_policy(State(s): State<ApiState>, Path(id): Path<String>) -> Response {
    match s.repo.delete_guardrail_policy(&id) {
        Ok(()) => (StatusCode::OK, Json(json!({"status":"ok","id":id}))).into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}
#[derive(Deserialize)]
struct LogQuery {
    limit: Option<i64>,
}
async fn logs(State(s): State<ApiState>, Query(q): Query<LogQuery>) -> Response {
    match s.repo.list_guardrail_logs(q.limit.unwrap_or(100)) {
        Ok(v) => (StatusCode::OK, Json(v)).into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}
#[derive(Deserialize)]
struct StatsQuery {
    days: Option<String>,
}
async fn stats(State(s): State<ApiState>, Query(q): Query<StatsQuery>) -> Response {
    let days = q
        .days
        .and_then(|raw| raw.parse::<i64>().ok())
        .unwrap_or(14)
        .clamp(1, 90);
    match s.repo.get_guardrail_stats(days) {
        Ok(v) => (StatusCode::OK, Json(v)).into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}
