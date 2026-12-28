use super::keys_support::validate_allowlist;
use crate::ApiState;
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use busbar_db::repo::KeyTemplate;
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route("/api/key-templates", get(list).post(create))
        .route("/api/key-templates/preview", post(preview))
}
fn error(s: StatusCode, code: &str, message: &str) -> Response {
    (s, Json(json!({"error":message,"code":code}))).into_response()
}
async fn parse<T: for<'de> Deserialize<'de>>(b: Body) -> Result<T, Response> {
    let b = to_bytes(b, 1024 * 1024).await.map_err(|_| {
        error(
            StatusCode::BAD_REQUEST,
            "VALIDATION_FAILED",
            "failed to read body",
        )
    })?;
    serde_json::from_slice(&b)
        .map_err(|_| error(StatusCode::BAD_REQUEST, "VALIDATION_FAILED", "invalid JSON"))
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct View {
    id: String,
    name: String,
    description: String,
    policy: Policy,
    source_key_id: String,
    created_at: String,
    updated_at: String,
}
fn view(t: KeyTemplate) -> Result<View, serde_json::Error> {
    let policy = serde_json::from_str::<Policy>(&t.policy)?;
    if policy.schema_version != 1 {
        return Err(serde::de::Error::custom(
            "unsupported stored template version",
        ));
    }
    Ok(View {
        id: t.id,
        name: t.name,
        description: t.description,
        policy,
        source_key_id: t.source_key_id,
        created_at: t.created_at,
        updated_at: t.updated_at,
    })
}
async fn list(State(s): State<ApiState>) -> Response {
    match s.repo.list_key_templates() {
        Ok(rows) => {
            let mut templates = Vec::new();
            let mut unreadable = Vec::new();
            for row in rows {
                match view(row.clone()) {
                    Ok(v) => templates.push(v),
                    Err(_) => unreadable
                        .push(json!({"id":row.id,"name":row.name,"code":"VALIDATION_FAILED"})),
                }
            }
            (
                StatusCode::OK,
                Json(json!({"templates":templates,"unreadable":unreadable})),
            )
                .into_response()
        }
        Err(_) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "STORAGE_FAILED",
            "failed to list key templates",
        ),
    }
}
#[derive(Deserialize, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct Policy {
    #[serde(default)]
    schema_version: i64,
    #[serde(default)]
    rate_limit: Rate,
    #[serde(default)]
    token_quota: i64,
    #[serde(default)]
    queue_timeout_ms: i64,
    #[serde(default)]
    budget: Budget,
    #[serde(default)]
    context_limit: i64,
    #[serde(default)]
    expiry: Expiry,
    #[serde(default)]
    plan_id: String,
    #[serde(default)]
    allowed_models: Vec<String>,
}

#[derive(Serialize, Clone)]
struct Issue {
    path: String,
    code: String,
    message: String,
    blocking: bool,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct Warning {
    code: String,
    message: String,
    requires_acknowledgement: bool,
}

#[derive(Deserialize, Serialize, Clone, Default)]
struct Rate {
    #[serde(default)]
    rpm: i64,
    #[serde(default)]
    tpm: i64,
    #[serde(default)]
    rph: i64,
    #[serde(default)]
    rpd: i64,
    #[serde(default)]
    concurrency: i64,
}
#[derive(Deserialize, Serialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
struct Budget {
    #[serde(default)]
    limit_micros: i64,
    #[serde(default)]
    limit_tokens: i64,
    #[serde(default)]
    period: String,
    #[serde(default)]
    alert_pct: i64,
    #[serde(default)]
    hard_cutoff: bool,
}
#[derive(Deserialize, Serialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
struct Expiry {
    #[serde(default = "none")]
    mode: String,
    #[serde(default)]
    ttl_seconds: i64,
}
fn none() -> String {
    "none".into()
}

fn normalize_policy(state: &ApiState, mut policy: Policy) -> (Policy, Vec<Issue>) {
    let mut issues = Vec::new();
    if policy.schema_version != 1 {
        issues.push(Issue {
            path: "policy.schemaVersion".into(),
            code: "INVALID_FIELD".into(),
            message: "schemaVersion must be 1".into(),
            blocking: true,
        });
    }
    for (field, value) in [
        ("rpm", policy.rate_limit.rpm),
        ("tpm", policy.rate_limit.tpm),
        ("rph", policy.rate_limit.rph),
        ("rpd", policy.rate_limit.rpd),
        ("concurrency", policy.rate_limit.concurrency),
    ] {
        if value < 0 {
            issues.push(Issue {
                path: format!("policy.rateLimit.{field}"),
                code: "INVALID_FIELD".into(),
                message: format!("{field} must be zero (unlimited) or a positive count"),
                blocking: true,
            });
        }
    }
    for (field, value) in [
        ("tokenQuota", policy.token_quota),
        ("queueTimeoutMs", policy.queue_timeout_ms),
        ("contextLimit", policy.context_limit),
    ] {
        if value < 0 {
            issues.push(Issue {
                path: format!("policy.{field}"),
                code: "INVALID_FIELD".into(),
                message: format!("{field} must be zero or a positive count"),
                blocking: true,
            });
        }
    }
    if policy.budget.limit_micros < 0 || policy.budget.limit_tokens < 0 {
        issues.push(Issue {
            path: "policy.budget.limitMicros".into(),
            code: "INVALID_FIELD".into(),
            message: "budget limits must be zero (unlimited) or positive".into(),
            blocking: true,
        });
    }
    if policy.budget.period.is_empty() {
        policy.budget.period = "monthly".into();
    } else if !["daily", "weekly", "monthly", "total"].contains(&policy.budget.period.as_str()) {
        issues.push(Issue {
            path: "policy.budget.period".into(),
            code: "INVALID_FIELD".into(),
            message: "budget period must be daily, weekly, monthly or total".into(),
            blocking: true,
        });
    }
    if !(0..=100).contains(&policy.budget.alert_pct) {
        issues.push(Issue {
            path: "policy.budget.alertPct".into(),
            code: "INVALID_FIELD".into(),
            message: "alertPct must be between 0 and 100".into(),
            blocking: true,
        });
    }
    match policy.expiry.mode.as_str() {
        "none" => {}
        "relative" if policy.expiry.ttl_seconds > 0 && policy.expiry.ttl_seconds <= 315_360_000 => {}
        "relative" => issues.push(Issue {
            path: "policy.expiry.ttlSeconds".into(),
            code: "INVALID_FIELD".into(),
            message: "ttlSeconds must be a positive lifetime of at most ten years".into(),
            blocking: true,
        }),
        _ => issues.push(Issue {
            path: "policy.expiry.mode".into(),
            code: "INVALID_FIELD".into(),
            message: "expiry mode must be none or relative".into(),
            blocking: true,
        }),
    }
    match validate_allowlist(policy.allowed_models.clone()) {
        Ok(models) if models.len() <= 200 => policy.allowed_models = models,
        Ok(_) => issues.push(Issue {
            path: "policy.allowedModels".into(),
            code: "INVALID_FIELD".into(),
            message: "too many allowed models (limit 200)".into(),
            blocking: true,
        }),
        Err(message) => issues.push(Issue {
            path: "policy.allowedModels".into(),
            code: "INVALID_FIELD".into(),
            message,
            blocking: true,
        }),
    }
    if !policy.plan_id.is_empty() && !matches!(state.repo.get_plan(&policy.plan_id), Ok(Some(_))) {
        issues.push(Issue {
            path: "policy.planId".into(), code: "UNKNOWN_PLAN".into(),
            message: "the referenced plan no longer exists; keys created from the template read as unplanned".into(), blocking: false,
        });
    }
    (policy, issues)
}

fn has_blocking(issues: &[Issue]) -> bool {
    issues.iter().any(|issue| issue.blocking)
}

fn snapshot_key(
    state: &ApiState,
    key: &busbar_db::repo::ApiKey,
) -> Result<(Policy, Vec<Warning>, Vec<Issue>), Response> {
    // A template copies native policy fields only; keys made from it would lose the model list,
    // client account and endpoint list the source key has, and so be wide open.
    if key.has_busbar_rule() {
        return Err(error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "SOURCE_KEY_HAS_BUSBAR_RULES",
            "the source key has a Busbar model list, client account, endpoint list or limits, which a template cannot carry",
        ));
    }
    let models = state.repo.get_allowed_models(&key.id).map_err(|_| {
        error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "STORAGE_FAILED",
            "failed to read the source key's model allowlist",
        )
    })?;
    let extra = &key.extra;
    let period = extra
        .get("budgetPeriod")
        .and_then(serde_json::Value::as_str)
        .filter(|v| !v.is_empty())
        .unwrap_or("monthly")
        .to_owned();
    let mut policy = Policy {
        schema_version: 1,
        rate_limit: Rate {
            rpm: field(key, "rateLimitRpm"),
            tpm: field(key, "rateLimitTpm"),
            rph: field(key, "rateLimitRph"),
            rpd: field(key, "rateLimitRpd"),
            concurrency: field(key, "rateLimitConcurrency"),
        },
        token_quota: field(key, "tokenQuota"),
        queue_timeout_ms: field(key, "queueTimeoutMs"),
        budget: Budget {
            limit_micros: field(key, "limitMicros"),
            limit_tokens: field(key, "limitTokens"),
            period,
            alert_pct: field(key, "alertPct"),
            hard_cutoff: extra.get("hardCutoff").is_some_and(|v| {
                v.as_bool()
                    .unwrap_or_else(|| v.as_i64().unwrap_or_default() != 0)
            }),
        },
        context_limit: field(key, "contextLimit"),
        expiry: Expiry {
            mode: "none".into(),
            ttl_seconds: 0,
        },
        plan_id: extra
            .get("planId")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .into(),
        allowed_models: models,
    };
    let mut warnings = Vec::new();
    if let Some(expiry) = extra
        .get("expiresAt")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
    {
        let parsed_expiry = chrono::DateTime::parse_from_rfc3339(expiry).ok();
        let created = chrono::DateTime::parse_from_rfc3339(&key.created_at).ok();
        let ttl = parsed_expiry
            .zip(created)
            .map(|(e, c)| (e - c).num_seconds());
        if let Some(expires) = parsed_expiry.filter(|e| *e <= chrono::Utc::now()) {
            let _ = expires;
            warnings.push(Warning { code: "KEY_EXPIRED".into(), message: "The source key has expired. Keys created from the template get a fresh lifetime.".into(), requires_acknowledgement: true });
        }
        if let Some(ttl) = ttl.filter(|ttl| *ttl > 0 && *ttl <= 315_360_000) {
            policy.expiry = Expiry {
                mode: "relative".into(),
                ttl_seconds: ttl,
            };
            warnings.push(Warning {
                code: "EXPIRY_CONVERTED_TO_RELATIVE".into(),
                message: format!(
                    "The fixed expiry date becomes a lifetime of {ttl} seconds from creation."
                ),
                requires_acknowledgement: false,
            });
        } else {
            warnings.push(Warning { code: "EXPIRY_NOT_DERIVABLE".into(), message: "The source expiry cannot be expressed as a lifetime. The template has no expiry; set one in the editor if needed.".into(), requires_acknowledgement: true });
        }
    }
    Ok((policy, warnings, Vec::new()))
}

fn warning_codes(warnings: &[Warning], acknowledged: &[String]) -> Vec<String> {
    warnings
        .iter()
        .filter(|warning| warning.requires_acknowledgement && !acknowledged.contains(&warning.code))
        .map(|warning| warning.code.clone())
        .collect()
}

fn error_with(
    status: StatusCode,
    code: &str,
    message: &str,
    warnings: Option<&[Warning]>,
    issues: Option<&[Issue]>,
) -> Response {
    let mut body = json!({"error":message,"code":code});
    if let Some(warnings) = warnings {
        body["warnings"] = json!(warnings);
    }
    if let Some(issues) = issues {
        body["issues"] = json!(issues);
    }
    (status, Json(body)).into_response()
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Request {
    #[serde(default)]
    name: String,
    #[serde(default)]
    description: String,
    from_key_id: Option<String>,
    policy: Option<Policy>,
    #[serde(default)]
    acknowledge: Vec<String>,
}
async fn create(State(state): State<ApiState>, request: axum::extract::Request) -> Response {
    let input = match parse::<Request>(request.into_body()).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let name = input.name.trim();
    let description = input.description.trim();
    if name.is_empty() {
        return error(
            StatusCode::BAD_REQUEST,
            "VALIDATION_FAILED",
            "Name is required",
        );
    }
    if name.chars().count() > 200 {
        return error(
            StatusCode::BAD_REQUEST,
            "VALIDATION_FAILED",
            "name is too long",
        );
    }
    if description.chars().count() > 2000 {
        return error(
            StatusCode::BAD_REQUEST,
            "VALIDATION_FAILED",
            "description is too long",
        );
    }
    if input.policy.is_some() == input.from_key_id.is_some() {
        return error(
            StatusCode::BAD_REQUEST,
            "VALIDATION_FAILED",
            "Provide exactly one of policy or fromKeyId",
        );
    }
    if input.policy.is_some() && !input.acknowledge.is_empty() {
        return error(
            StatusCode::BAD_REQUEST,
            "VALIDATION_FAILED",
            "acknowledge is only accepted with fromKeyId",
        );
    }
    let (policy, source, warnings, issues) = if let Some(policy) = input.policy {
        let (policy, issues) = normalize_policy(&state, policy);
        if has_blocking(&issues) {
            return error_with(
                StatusCode::BAD_REQUEST,
                "VALIDATION_FAILED",
                "The policy is invalid",
                None,
                Some(&issues),
            );
        }
        let raw = match serde_json::to_string(&policy) {
            Ok(value) => value,
            Err(_) => {
                return error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "STORAGE_FAILED",
                    "failed to encode the policy",
                );
            }
        };
        (raw, String::new(), Vec::new(), issues)
    } else {
        let source = input.from_key_id.clone().unwrap_or_default();
        let key = match state.repo.get_api_key_by_id(&source) {
            Ok(Some(key)) => key,
            Ok(None) => return error(StatusCode::NOT_FOUND, "KEY_NOT_FOUND", "key not found"),
            Err(_) => {
                return error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "STORAGE_FAILED",
                    "failed to read the source key",
                );
            }
        };
        let (policy, warnings, issues) = match snapshot_key(&state, &key) {
            Ok(snapshot) => snapshot,
            Err(response) => return response,
        };
        let (policy, normalized_issues) = normalize_policy(&state, policy);
        let issues = [issues, normalized_issues].concat();
        let policy_value = match serde_json::to_string(&policy) {
            Ok(raw) => raw,
            Err(_) => {
                return error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "STORAGE_FAILED",
                    "failed to encode the policy",
                );
            }
        };
        let pending = warning_codes(&warnings, &input.acknowledge);
        if !pending.is_empty() {
            let pending_warnings = warnings
                .iter()
                .filter(|warning| pending.contains(&warning.code))
                .cloned()
                .collect::<Vec<_>>();
            return error_with(
                StatusCode::CONFLICT,
                "ACKNOWLEDGEMENT_REQUIRED",
                &format!("Acknowledge before saving: {}", pending.join(", ")),
                Some(&pending_warnings),
                None,
            );
        }
        (policy_value, source, warnings, issues)
    };
    let template = KeyTemplate {
        id: Uuid::new_v4().to_string(),
        name: name.into(),
        description: description.into(),
        policy,
        source_key_id: source,
        created_at: String::new(),
        updated_at: String::new(),
    };
    if let Err(error_) = state.repo.create_key_template(&template) {
        if matches!(error_, busbar_db::Error::Conflict(_)) {
            return error_with(
                StatusCode::CONFLICT,
                "TEMPLATE_NAME_CONFLICT",
                &format!("A template named \"{name}\" already exists"),
                None,
                None,
            );
        }
        return error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "STORAGE_FAILED",
            "failed to create key template",
        );
    }
    match state
        .repo
        .get_key_template(&template.id)
        .ok()
        .flatten()
        .and_then(|stored| view(stored).ok())
    {
        Some(view) => (
            StatusCode::CREATED,
            Json(json!({"template":view,"warnings":warnings,"issues":issues})),
        )
            .into_response(),
        None => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "STORAGE_FAILED",
            "failed to read the new template",
        ),
    }
}
fn field(key: &busbar_db::repo::ApiKey, name: &str) -> i64 {
    let column = match name {
        "rateLimitRpm" => "rateLimitRPM",
        "rateLimitTpm" => "rateLimitTPM",
        "rateLimitRph" => "rateLimitRPH",
        "rateLimitRpd" => "rateLimitRPD",
        _ => name,
    };
    key.extra
        .get(column)
        .and_then(serde_json::Value::as_i64)
        .unwrap_or(0)
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Preview {
    from_key_id: Option<String>,
    policy: Option<Policy>,
}
async fn preview(State(s): State<ApiState>, request: axum::extract::Request) -> Response {
    let r = match parse::<Preview>(request.into_body()).await {
        Ok(v) => v,
        Err(e) => return e,
    };
    if r.policy.is_some() == r.from_key_id.is_some() {
        return error(
            StatusCode::BAD_REQUEST,
            "VALIDATION_FAILED",
            "Provide exactly one of policy or fromKeyId",
        );
    }
    if let Some(policy) = r.policy {
        let (policy, issues) = normalize_policy(&s, policy);
        if has_blocking(&issues) {
            return error_with(
                StatusCode::BAD_REQUEST,
                "VALIDATION_FAILED",
                "The policy is invalid",
                None,
                Some(&issues),
            );
        }
        let mut issues = issues;
        let referenced_plan = policy.plan_id.clone();
        if !referenced_plan.is_empty()
            && matches!(s.repo.get_plan(&referenced_plan), Ok(None) | Err(_))
            && !issues.iter().any(|issue| issue.path == "policy.planId")
        {
            issues.push(Issue { path: "policy.planId".into(), code: "UNKNOWN_PLAN".into(), message: "the referenced plan no longer exists; keys created from the template read as unplanned".into(), blocking: false });
        }
        return (
            StatusCode::OK,
            Json(json!({"policy":policy,"warnings":[],"issues":issues})),
        )
            .into_response();
    }
    let Some(id) = r.from_key_id else {
        return error(
            StatusCode::BAD_REQUEST,
            "VALIDATION_FAILED",
            "fromKeyId is required",
        );
    };
    let key = match s.repo.get_api_key_by_id(&id) {
        Ok(Some(key)) => key,
        Ok(None) => return error(StatusCode::NOT_FOUND, "KEY_NOT_FOUND", "key not found"),
        Err(_) => {
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "STORAGE_FAILED",
                "failed to read the source key",
            );
        }
    };
    match snapshot_key(&s, &key) {
        Ok((policy, warnings, issues)) => {
            let (policy, normalized_issues) = normalize_policy(&s, policy);
            let issues = [issues, normalized_issues].concat();
            (
                StatusCode::OK,
                Json(json!({"policy":policy,"warnings":warnings,"issues":issues})),
            )
                .into_response()
        }
        Err(response) => response,
    }
}
