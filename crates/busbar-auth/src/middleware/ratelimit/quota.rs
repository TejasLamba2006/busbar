//! Token quota, spend budget and remaining-allowance headers.

use super::{Limits, RateLimiter};
use crate::errors::{json_error, json_error_type};
use axum::{
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header},
    response::Response,
};
use chrono::{SecondsFormat, Utc};
use busbar_db::{
    Result as DbResult,
    repo::{ApiKey, Repo},
};
use busbar_policy::budget::{self, Decision};
use serde_json::{Map, Value, json};
use std::{
    sync::Arc,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

/// Lifetime token usage of a key, by its plaintext secret.
pub trait TokenUsageReader: Send + Sync {
    fn api_key_token_usage(&self, raw_key: &str) -> Result<i64, String>;
}

impl TokenUsageReader for Repo {
    fn api_key_token_usage(&self, raw_key: &str) -> Result<i64, String> {
        let used: DbResult<i64> = self.get_api_key_token_usage(raw_key);
        used.map_err(|error| error.to_string())
    }
}

/// Receives `quota` events (`budget_approaching`, `budget_exhausted`); delivery and de-duplication
/// belong to the implementor.
pub trait QuotaNotifier: Send + Sync {
    fn notify(&self, event: &str, payload: Map<String, Value>);
}

/// Callback a handler registers so the real token usage can settle the TPM reservation.
#[derive(Clone)]
pub struct TokenSettler(pub Arc<dyn Fn(i64) + Send + Sync>);

impl TokenSettler {
    pub fn settle(&self, actual: i64) {
        (self.0)(actual);
    }
}

/// Prompt tokens reserved against TPM for the request in flight.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReservedTokens(pub i64);

fn set(headers: &mut HeaderMap, name: &str, value: &str) {
    if let (Ok(name), Ok(value)) = (HeaderName::try_from(name), HeaderValue::from_str(value)) {
        headers.insert(name, value);
    }
}

fn with_headers(mut response: Response, headers: &[(&str, String)]) -> Response {
    for (name, value) in headers {
        set(response.headers_mut(), name, value);
    }
    response
}

/// 429 when the key already spent its lifetime token quota; read failures fail open.
pub(super) async fn quota_check(
    key: &ApiKey,
    limits: &Limits,
    usage: Option<&Arc<dyn TokenUsageReader>>,
) -> Option<Response> {
    let usage = usage?;
    if limits.token_quota <= 0 || key.key.is_empty() {
        return None;
    }
    let (reader, secret) = (Arc::clone(usage), key.key.clone());
    let used = tokio::task::spawn_blocking(move || reader.api_key_token_usage(&secret))
        .await
        .ok()?;
    let used = match used {
        Ok(used) => used,
        Err(error) => {
            tracing::warn!(key = %key.id, %error, "token quota read failed, allowing");
            return None;
        }
    };
    if used < limits.token_quota {
        return None;
    }
    tracing::warn!(key = %key.id, used, quota = limits.token_quota, "token quota exhausted");
    busbar_resilience::observ::default_metrics().inc_rate_limit_reject("token_quota", &key.id);
    Some(reject_quota_exhausted(used, limits.token_quota))
}

fn reject_quota_exhausted(used: i64, quota: i64) -> Response {
    with_headers(
        json_error_type(
            StatusCode::TOO_MANY_REQUESTS,
            "insufficient_quota",
            "insufficient_quota",
            &format!("Token quota exhausted for this API key ({used}/{quota})."),
        ),
        &[
            ("x-token-quota-limit", quota.to_string()),
            ("x-token-quota-used", used.to_string()),
        ],
    )
}

pub(super) enum BudgetOutcome {
    Refused(Response),
    Approaching,
    Clear,
}

/// Evaluates the key's spend budget. A hard-cutoff overrun is a 402; a soft one or an alert
/// threshold only marks the response `X-Budget-Status: approaching`.
pub(super) async fn budget_check(
    limiter: &Arc<RateLimiter>,
    key: &ApiKey,
    limits: &Limits,
) -> BudgetOutcome {
    if !limits.budget.armed() || key.key.is_empty() {
        return BudgetOutcome::Clear;
    }
    let reader = limiter.budget_reader();
    let (secret, armed) = (key.key.clone(), limits.budget.clone());
    let Ok(decision) = tokio::task::spawn_blocking(move || {
        budget::check(reader.as_deref(), &secret, armed, Utc::now())
    })
    .await
    else {
        return BudgetOutcome::Clear;
    };
    let notify = |name: &str| {
        if let Some(notifier) = limiter.notifier() {
            notifier.notify("quota", budget_payload(key, limits, name, &decision));
        }
    };
    if decision.alerting && !decision.refuse {
        notify("budget_approaching");
    }
    if !decision.refuse {
        return if decision.alerting {
            BudgetOutcome::Approaching
        } else {
            BudgetOutcome::Clear
        };
    }
    tracing::warn!(
        key = %key.id, axis = %decision.axis, spend_micros = decision.spend.micros,
        spend_tokens = decision.spend.tokens, "budget exhausted"
    );
    busbar_resilience::observ::default_metrics().inc_rate_limit_reject(
        &format!("budget_{}", decision.axis),
        &key.id,
    );
    notify("budget_exhausted");
    BudgetOutcome::Refused(reject_budget_exhausted(&decision))
}

fn budget_payload(
    key: &ApiKey,
    limits: &Limits,
    name: &str,
    decision: &Decision,
) -> Map<String, Value> {
    let mut payload = json!({
        "event": "quota",
        "name": name,
        "apiKeyId": key.id,
        "axis": decision.axis,
        "period": limits.budget.period,
        "spendMicros": decision.spend.micros,
        "spendTokens": decision.spend.tokens,
        "limitMicros": limits.budget.limit_micros,
        "limitTokens": limits.budget.limit_tokens,
        "alertPct": limits.budget.alert_pct,
    })
    .as_object()
    .cloned()
    .unwrap_or_default();
    if let Some(reset) = decision.reset_at {
        payload.insert(
            "resetAt".into(),
            Value::String(reset.to_rfc3339_opts(SecondsFormat::Secs, true)),
        );
    }
    payload
}

fn retry_after_header(decision: &Decision) -> Vec<(&'static str, String)> {
    decision
        .reset_at
        .map(|reset| {
            (
                "retry-after",
                (reset - Utc::now()).num_seconds().max(1).to_string(),
            )
        })
        .into_iter()
        .collect()
}

/// 402 for a key whose spend reached its ceiling, on the cost or the token axis.
pub fn reject_budget_exhausted(decision: &Decision) -> Response {
    let mut headers = retry_after_header(decision);
    let limits = &decision.limits;
    if decision.axis == "cost" {
        headers.push(("x-budget-limit", budget::format_micros(limits.limit_micros)));
        headers.push((
            "x-budget-spent",
            budget::format_micros(decision.spend.micros),
        ));
        return with_headers(
            json_error(
                StatusCode::PAYMENT_REQUIRED,
                &format!(
                    "Budget exhausted for this API key (${} of ${} this {} period).",
                    budget::format_micros(decision.spend.micros),
                    budget::format_micros(limits.limit_micros),
                    limits.period
                ),
            ),
            &headers,
        );
    }
    headers.push(("x-budget-limit", limits.limit_tokens.to_string()));
    headers.push(("x-budget-spent", decision.spend.tokens.to_string()));
    with_headers(
        json_error(
            StatusCode::PAYMENT_REQUIRED,
            &format!(
                "Token budget exhausted for this API key ({} of {} this {} period).",
                decision.spend.tokens, limits.limit_tokens, limits.period
            ),
        ),
        &headers,
    )
}

fn dimension_rejection(decision: &Decision, what: &str, name: &str) -> Response {
    let mut headers = retry_after_header(decision);
    let limits = &decision.limits;
    headers.push(("x-budget-limit", budget::format_micros(limits.limit_micros)));
    headers.push((
        "x-budget-spent",
        budget::format_micros(decision.spend.micros),
    ));
    with_headers(
        json_error(
            StatusCode::PAYMENT_REQUIRED,
            &format!(
                "Budget exhausted for {what} \"{name}\" (${} of ${} this {} period).",
                budget::format_micros(decision.spend.micros),
                budget::format_micros(limits.limit_micros),
                limits.period
            ),
        ),
        &headers,
    )
}

pub fn reject_tag_budget_exhausted(decision: &Decision, tag: &str) -> Response {
    dimension_rejection(decision, "tag", tag)
}

pub fn reject_model_budget_exhausted(decision: &Decision, model: &str) -> Response {
    dimension_rejection(decision, "model", model)
}

pub fn reject_session_budget_exhausted(
    session_id: &str,
    spent_micros: i64,
    limit_micros: i64,
) -> Response {
    with_headers(
        json_error(
            StatusCode::PAYMENT_REQUIRED,
            &format!(
                "Budget exhausted for session \"{session_id}\" (${} of ${}).",
                budget::format_micros(spent_micros),
                budget::format_micros(limit_micros)
            ),
        ),
        &[
            ("x-budget-limit", budget::format_micros(limit_micros)),
            ("x-budget-spent", budget::format_micros(spent_micros)),
        ],
    )
}

pub fn reject_session_iterations_exhausted(session_id: &str, used: i64, limit: i64) -> Response {
    with_headers(
        json_error_type(
            StatusCode::TOO_MANY_REQUESTS,
            "insufficient_quota",
            "insufficient_quota",
            &format!(
                "Iteration budget exhausted for session \"{session_id}\" ({used}/{limit} calls)."
            ),
        ),
        &[
            ("x-session-iteration-limit", limit.to_string()),
            ("x-session-iteration-used", used.to_string()),
        ],
    )
}

pub fn reject_session_id_required() -> Response {
    json_error(
        StatusCode::BAD_REQUEST,
        "session id required: send metadata.session_id in the body or a session header (x-session-id)",
    )
}

pub(crate) struct RemainingAxis {
    pub(crate) name: String,
    pub(crate) limit: i64,
    pub(crate) remaining: i64,
}

#[derive(Default)]
pub(crate) struct RemainingQuota {
    pub(crate) axes: Vec<RemainingAxis>,
    /// Epoch second the soonest-freeing window opens a slot; 0 when nothing is counted.
    pub(crate) reset: i64,
}

impl RateLimiter {
    /// What is left of each armed axis, counting the request just admitted.
    pub(crate) fn remaining_quota(&self, key: &str, limits: &Limits) -> RemainingQuota {
        let spans = super::spans_for(limits.rpm, limits.rph, limits.rpd, self.window);
        if spans.is_empty() && limits.tpm <= 0 && limits.concurrency <= 0 {
            return RemainingQuota::default();
        }
        let now = Instant::now();
        let epoch = SystemTime::now();
        let mut quota = RemainingQuota::default();
        let mut inner = self.lock();
        if let Some(list) = inner.windows.get(key) {
            for span in &spans {
                let cutoff = now.checked_sub(span.length);
                let live: Vec<Instant> = list
                    .stamps
                    .iter()
                    .copied()
                    .filter(|stamp| cutoff.is_none_or(|cutoff| *stamp > cutoff))
                    .collect();
                quota.axes.push(RemainingAxis {
                    name: span.axis.to_uppercase(),
                    limit: span.limit,
                    remaining: (span.limit - live.len() as i64).max(0),
                });
                if let Some(oldest) = live.iter().min() {
                    let frees = (epoch + (*oldest + span.length).saturating_duration_since(now))
                        .duration_since(UNIX_EPOCH)
                        .map_or(0, |since| since.as_secs() as i64);
                    if quota.reset == 0 || frees < quota.reset {
                        quota.reset = frees;
                    }
                }
            }
        }
        if limits.tpm > 0
            && let Some(bucket) = inner.tokens.get_mut(key)
        {
            let elapsed = now
                .saturating_duration_since(bucket.last_refill)
                .as_secs_f64();
            if elapsed > 0.0 {
                let limit = limits.tpm as f64;
                bucket.tokens =
                    (bucket.tokens + elapsed * limit / self.window.as_secs_f64()).min(limit);
                bucket.last_refill = now;
            }
            quota.axes.push(RemainingAxis {
                name: "TPM".into(),
                limit: limits.tpm,
                remaining: (bucket.tokens as i64).max(0),
            });
        }
        if limits.concurrency > 0 {
            let in_flight = inner.active.get(key).copied().unwrap_or(0);
            quota.axes.push(RemainingAxis {
                name: "Concurrency".into(),
                limit: limits.concurrency,
                remaining: (limits.concurrency - in_flight).max(0),
            });
        }
        quota
    }
}

pub(crate) fn write_remaining_headers(headers: &mut HeaderMap, quota: &RemainingQuota) {
    if quota.axes.is_empty() {
        return;
    }
    for axis in &quota.axes {
        set(
            headers,
            &format!("x-ratelimit-limit-{}", axis.name),
            &axis.limit.to_string(),
        );
        set(
            headers,
            &format!("x-ratelimit-remaining-{}", axis.name),
            &axis.remaining.to_string(),
        );
        if axis.name == "RPM" {
            set(headers, "x-ratelimit-limit", &axis.limit.to_string());
            set(
                headers,
                "x-ratelimit-remaining",
                &axis.remaining.to_string(),
            );
        }
    }
    if quota.reset > 0 {
        set(
            headers,
            header::HeaderName::from_static("x-ratelimit-reset").as_str(),
            &quota.reset.to_string(),
        );
    }
}
