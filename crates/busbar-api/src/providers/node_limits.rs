//! Provider-node capacity limits (Go `provider_node_limits.go`): the policy PUT merges partial
//! edits and the quota reset moves the measurement mark without touching history.

use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{post, put},
};
use chrono::{DateTime, NaiveDate, Utc};
use busbar_db::repo::ProviderLimits;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{ApiState, media::error_json::json_error};

pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route("/api/provider-nodes/{id}/limits", put(update_limits))
        .route("/api/provider-nodes/{id}/quota/reset", post(reset_quota))
}

static LIMITER: std::sync::OnceLock<std::sync::Arc<busbar_auth::middleware::ratelimit::RateLimiter>> =
    std::sync::OnceLock::new();

/// Registers the data plane's limiter so the node list reports its live window figures. First call wins.
pub fn set_provider_limiter(limiter: std::sync::Arc<busbar_auth::middleware::ratelimit::RateLimiter>) {
    let _ = LIMITER.set(limiter);
}

/// The registered limiter, if any.
pub fn provider_limiter()
-> Option<&'static std::sync::Arc<busbar_auth::middleware::ratelimit::RateLimiter>> {
    LIMITER.get()
}

/// A node's policy plus the usage it is measured against (Go `ProviderNodeLimitsResponse`).
pub(super) fn limits_json(
    state: &ApiState,
    node_id: &str,
    limits: &ProviderLimits,
    used: i64,
) -> Result<Value, String> {
    let mut out = json!({
        "rpm": limits.rpm,
        "tpm": limits.tpm,
        "concurrency": limits.concurrency,
        "tokenQuota": limits.token_quota,
        "queueTimeoutMs": limits.queue_timeout_ms,
        "upstreamTimeoutMs": limits.upstream_timeout_ms,
        "quotaResetId": limits.quota_reset_id,
        "usedTokens": used,
        "expired": limits.expired(Utc::now()),
        "rpmUsedWindow": 0,
        "activeConcurrency": 0,
        "costLimitMicros": limits.cost_limit_micros,
        "costAlertPct": limits.cost_alert_pct,
        "costHardCutoff": limits.cost_hard_cutoff,
        "budgetSpendMicros": 0,
    });
    let object = out.as_object_mut().ok_or("limits not an object")?;
    if let Some(limiter) = provider_limiter() {
        let (window, active) =
            limiter.snapshot(&busbar_auth::middleware::ratelimit::provider_scope_key(node_id));
        object.insert("rpmUsedWindow".into(), json!(window));
        object.insert("activeConcurrency".into(), json!(active));
    }
    if !limits.contract_expires_at.is_empty() {
        object.insert(
            "contractExpiresAt".into(),
            json!(limits.contract_expires_at),
        );
    }
    if !limits.cost_period.is_empty() {
        object.insert("costPeriod".into(), json!(limits.cost_period));
    }
    if limits.cost_limit_micros > 0 {
        let assessment = busbar_policy::budget::assess_provider(
            Some(&Reader(&state.repo)),
            node_id,
            busbar_policy::budget::Limits {
                limit_micros: limits.cost_limit_micros,
                limit_tokens: 0,
                period: limits.cost_period.clone(),
                alert_pct: i32::try_from(limits.cost_alert_pct).unwrap_or(0),
                hard_cutoff: limits.cost_hard_cutoff,
            },
            Utc::now(),
        )?;
        object.insert("budgetSpendMicros".into(), json!(assessment.spend.micros));
        let status = match assessment.status {
            busbar_policy::budget::Status::Ok => "ok",
            busbar_policy::budget::Status::Approaching => "approaching",
            busbar_policy::budget::Status::Exhausted => "exhausted",
        };
        object.insert("budgetStatus".into(), json!(status));
        if !assessment.reset_at.is_empty() {
            object.insert("budgetResetAt".into(), json!(assessment.reset_at));
        }
    }
    Ok(out)
}

struct Reader<'a>(&'a busbar_db::repo::Repo);

impl busbar_policy::budget::ProviderReader for Reader<'_> {
    fn spend_for_provider_since(
        &self,
        provider: &str,
        since: &str,
    ) -> Result<busbar_policy::budget::Spend, String> {
        self.0
            .spend_for_provider_since(provider, since)
            .map_err(|error| error.to_string())
    }
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Patch {
    rpm: Option<i64>,
    tpm: Option<i64>,
    concurrency: Option<i64>,
    token_quota: Option<i64>,
    queue_timeout_ms: Option<i64>,
    upstream_timeout_ms: Option<i64>,
    contract_expires_at: Option<String>,
    cost_limit_micros: Option<i64>,
    cost_period: Option<String>,
    cost_alert_pct: Option<i64>,
    cost_hard_cutoff: Option<bool>,
}

fn merge(field: &str, patch: Option<i64>, target: &mut i64) -> Result<(), String> {
    match patch {
        Some(value) if value < 0 => Err(format!(
            "{field}: must be zero (unlimited) or a positive count"
        )),
        Some(value) => {
            *target = value;
            Ok(())
        }
        None => Ok(()),
    }
}

/// RFC3339 UTC, or `""` for no expiry; a bare date is what a date input sends.
fn normalize_contract_expiry(raw: &str) -> Result<String, String> {
    let value = raw.trim();
    if value.is_empty() {
        return Ok(String::new());
    }
    if let Ok(parsed) = DateTime::parse_from_rfc3339(value) {
        return Ok(parsed
            .with_timezone(&Utc)
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
    }
    NaiveDate::parse_from_str(value, "%Y-%m-%d")
        .ok()
        .and_then(|date| date.and_hms_opt(0, 0, 0))
        .map(|time| {
            time.and_utc()
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
        })
        .ok_or_else(|| "must be RFC3339 (2026-01-31T00:00:00Z) or a date (2026-01-31)".to_owned())
}

fn internal(message: impl ToString) -> Response {
    json_error(StatusCode::INTERNAL_SERVER_ERROR, message.to_string())
}

fn not_found_node() -> Response {
    json_error(StatusCode::NOT_FOUND, "provider node not found")
}

async fn update_limits(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    body: axum::body::Bytes,
) -> Response {
    let patch: Patch = if body.is_empty() {
        Patch::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(patch) => patch,
            Err(_) => return json_error(StatusCode::BAD_REQUEST, "invalid JSON"),
        }
    };
    match state.repo.get_provider_node_by_id(&id) {
        Ok(Some(_)) => {}
        Ok(None) => return not_found_node(),
        Err(error) => return internal(error),
    }
    let mut merged = match state.repo.get_provider_limits(&id) {
        Ok(limits) => limits,
        Err(error) => return internal(error),
    };
    for (field, value, target) in [
        ("rpm", patch.rpm, &mut merged.rpm),
        ("tpm", patch.tpm, &mut merged.tpm),
        ("concurrency", patch.concurrency, &mut merged.concurrency),
        ("tokenQuota", patch.token_quota, &mut merged.token_quota),
        (
            "queueTimeoutMs",
            patch.queue_timeout_ms,
            &mut merged.queue_timeout_ms,
        ),
        (
            "upstreamTimeoutMs",
            patch.upstream_timeout_ms,
            &mut merged.upstream_timeout_ms,
        ),
    ] {
        if let Err(message) = merge(field, value, target) {
            return json_error(StatusCode::BAD_REQUEST, message);
        }
    }
    if let Some(raw) = &patch.contract_expires_at {
        match normalize_contract_expiry(raw) {
            Ok(expires) => merged.contract_expires_at = expires,
            Err(message) => {
                return json_error(
                    StatusCode::BAD_REQUEST,
                    format!("contractExpiresAt: {message}"),
                );
            }
        }
    }
    if let Some(micros) = patch.cost_limit_micros {
        if micros < 0 {
            return json_error(
                StatusCode::BAD_REQUEST,
                "costLimitMicros: cannot be negative",
            );
        }
        merged.cost_limit_micros = micros;
    }
    if let Some(period) = &patch.cost_period {
        let period = period.trim();
        if !period.is_empty() && !matches!(period, "daily" | "weekly" | "monthly" | "total") {
            return json_error(
                StatusCode::BAD_REQUEST,
                "costPeriod: must be daily, weekly, monthly or total",
            );
        }
        merged.cost_period = period.to_owned();
    }
    if let Some(pct) = patch.cost_alert_pct {
        if !(0..=100).contains(&pct) {
            return json_error(
                StatusCode::BAD_REQUEST,
                "costAlertPct: is a percentage (0-100)",
            );
        }
        merged.cost_alert_pct = pct;
    }
    if let Some(cutoff) = patch.cost_hard_cutoff {
        merged.cost_hard_cutoff = cutoff;
    }
    if let Err(error) = state.repo.set_provider_limits(&id, &merged) {
        return match error {
            busbar_db::Error::NotFound(_) => not_found_node(),
            other => internal(other),
        };
    }
    let used = match state.repo.provider_token_usage(&id) {
        Ok(used) => used,
        Err(error) => return internal(error),
    };
    match limits_json(&state, &id, &merged, used) {
        Ok(limits) => Json(json!({"status":"ok","id":id,"limits":limits})).into_response(),
        Err(error) => internal(error),
    }
}

async fn reset_quota(State(state): State<ApiState>, Path(id): Path<String>) -> Response {
    let mark = match state.repo.reset_provider_quota(&id) {
        Ok(mark) => mark,
        Err(busbar_db::Error::NotFound(_)) => return not_found_node(),
        Err(error) => return internal(error),
    };
    let limits = match state.repo.get_provider_limits(&id) {
        Ok(limits) => limits,
        Err(error) => return internal(error),
    };
    // The mark moved to the end of history, so the node reports zero spend against its quota.
    match limits_json(&state, &id, &limits, 0) {
        Ok(limits) => {
            Json(json!({"status":"ok","id":id,"quotaResetId":mark,"limits":limits})).into_response()
        }
        Err(error) => internal(error),
    }
}
