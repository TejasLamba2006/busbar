//! Per-custom-provider capacity limits, request side (Go `provider_limits.go`,
//! `provider_limit_refusal.go`).
//!
//! A custom provider is one `providerNodes` row: an upstream endpoint every connection under it
//! shares. Its RPM, TPM, concurrency and queue timeout bound what that endpoint tolerates, a
//! different axis from the per-key limits (a caller's own allowance). A refusal is a failed
//! attempt: the caller tries the next candidate and only answers when none is left.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use axum::http::{HeaderMap, HeaderValue};
use chrono::Utc;
use busbar_auth::middleware::ratelimit::{
    Limits, ProviderSlot, RateLimiter, estimate_prompt_tokens, provider_scope_key,
};
use busbar_db::repo::{ProviderConnection, ProviderLimits, Repo, RequestMemo};
use busbar_policy::budget::{self, ProviderReader};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::json;

/// Labels the refusals these limits produce.
pub const PROVIDER_LIMIT_SCOPE: &str = "provider";
pub const AXIS_CONTRACT: &str = "contract";
pub const AXIS_TOKEN_QUOTA: &str = "token_quota";
pub const AXIS_BUDGET: &str = "budget";

fn is_zero(value: &i64) -> bool {
    *value == 0
}

/// One candidate the provider limits refused: the log line's payload and the body field a client
/// reads to see which providers were tried and why each was skipped.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProviderLimitAttempt {
    pub provider: String,
    /// The limit that refused: `rpm`, `tpm`, `concurrency`, `contract`, `token_quota` or `budget`.
    #[serde(rename = "reason")]
    pub axis: String,
    pub limit: i64,
    /// Seconds to wait before retrying that provider.
    #[serde(rename = "retryAfter")]
    pub retry_after: i64,
    #[serde(rename = "spentMicros", skip_serializing_if = "is_zero")]
    pub spent_micros: i64,
    #[serde(rename = "limitMicros", skip_serializing_if = "is_zero")]
    pub limit_micros: i64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub period: String,
}

#[derive(Default)]
struct Inner {
    limits: HashMap<String, ProviderLimits>,
    refused: HashMap<String, ProviderLimitAttempt>,
    attempts: Vec<ProviderLimitAttempt>,
    /// A node's state for the life of the request; `None` means usable.
    verdicts: HashMap<String, Option<ProviderLimitAttempt>>,
    /// Nodes past their budget's alert threshold but still serving.
    budget_alerts: HashSet<String>,
}

/// What one request learns about provider limits. Per request, not per process: a refusal is a
/// fact about this moment, so the next request is free to try the same provider.
#[derive(Default)]
pub struct ProviderLimitState {
    inner: Mutex<Inner>,
}

impl ProviderLimitState {
    /// The state this request already carries, installed on first use so a combo member or a
    /// retry remembers which providers were full.
    pub fn for_request(memo: &RequestMemo) -> Arc<Self> {
        memo.extension::<Self>()
    }

    pub fn cache_limits(&self, provider: &str, limits: ProviderLimits) {
        self.inner.lock().limits.insert(provider.to_owned(), limits);
    }

    fn cached_limits(&self, provider: &str) -> Option<ProviderLimits> {
        self.inner.lock().limits.get(provider).cloned()
    }

    pub fn refused_attempt(&self, provider: &str) -> Option<ProviderLimitAttempt> {
        self.inner.lock().refused.get(provider).cloned()
    }

    /// Remembers a refusal and returns every attempt this request has seen.
    pub fn record_refusal(&self, attempt: ProviderLimitAttempt) -> Vec<ProviderLimitAttempt> {
        let mut inner = self.inner.lock();
        if !inner.refused.contains_key(&attempt.provider) {
            inner.attempts.push(attempt.clone());
        }
        inner.refused.insert(attempt.provider.clone(), attempt);
        inner.attempts.clone()
    }

    /// Every refusal this request has recorded, in order.
    pub fn snapshot_attempts(&self) -> Vec<ProviderLimitAttempt> {
        self.inner.lock().attempts.clone()
    }

    pub fn budget_alerting(&self, provider: &str) -> bool {
        self.inner.lock().budget_alerts.contains(provider)
    }
}

/// Sets the warning header when the node serving the response is past its spend budget's alert
/// threshold (#2689). A soft ceiling never refuses, it only warns.
pub fn write_provider_budget_alert(
    headers: &mut HeaderMap,
    state: &ProviderLimitState,
    provider: &str,
) {
    if state.budget_alerting(provider) {
        headers.insert("x-budget-status", HeaderValue::from_static("approaching"));
    }
}

/// Go `providerRefusalStatus`: congestion is a 429 (wait and retry), node state a 403 (waiting
/// cannot end a contract) and a spent budget a 402.
pub fn provider_refusal_status(axis: &str) -> u16 {
    match axis {
        AXIS_CONTRACT | AXIS_TOKEN_QUOTA => 403,
        AXIS_BUDGET => 402,
        _ => 429,
    }
}

fn provider_refusal_type(axis: &str) -> &'static str {
    match axis {
        AXIS_CONTRACT => "provider_contract_expired",
        AXIS_TOKEN_QUOTA => "provider_token_quota_exhausted",
        AXIS_BUDGET => "provider_budget_exhausted",
        _ => "rate_limit_exceeded",
    }
}

/// The refusal body for a request whose candidates were all refused. It carries every attempt, not
/// just the last: the client's choice between waiting and reconfiguring needs all of them.
pub fn provider_limited_body(attempts: &[ProviderLimitAttempt]) -> String {
    let Some(last) = attempts.last() else {
        return String::new();
    };
    json!({"error": {
        "message": format!("provider {} refused this request ({})", last.provider, last.axis),
        "type": provider_refusal_type(&last.axis),
        "scope": PROVIDER_LIMIT_SCOPE,
        "code": provider_refusal_status(&last.axis),
        "retryAfter": last.retry_after,
        "attempts": attempts,
    }})
    .to_string()
}

/// The one line the dashboard's node-health row shows; the remedies differ (a congestion refusal
/// clears itself, a node-state refusal waits for an operator).
pub fn provider_refusal_message(provider: &str, attempt: &ProviderLimitAttempt) -> String {
    match attempt.axis.as_str() {
        AXIS_CONTRACT => format!("provider {provider} contract has ended; an operator must renew it"),
        AXIS_TOKEN_QUOTA => format!(
            "provider {provider} lifetime token quota is spent ({})",
            attempt.limit
        ),
        AXIS_BUDGET => format!(
            "provider {provider} spend budget is spent (${} of ${} this {} period)",
            budget::format_micros(attempt.spent_micros),
            budget::format_micros(attempt.limit_micros),
            attempt.period
        ),
        axis => format!(
            "provider {provider} refused this request at its {axis} limit ({})",
            attempt.limit
        ),
    }
}

/// Records the refusal and builds the upstream error every writer already understands: the 429
/// (or 403/402) with a readable body naming every attempt.
fn provider_limit_error(
    state: &ProviderLimitState,
    attempt: ProviderLimitAttempt,
) -> busbar_core::Error {
    let status = provider_refusal_status(&attempt.axis);
    let attempts = state.record_refusal(attempt);
    busbar_core::Error::Upstream {
        status,
        body: provider_limited_body(&attempts),
    }
}

/// Reports whether `error` is a refusal produced by a provider's own limits, and which attempt it
/// names. A provider refusal is neither an account fault nor a bad model: it must not cost the
/// connection a cooldown, and it must not end the pass while another candidate is untried.
pub fn provider_limit_refusal(error: &busbar_core::Error) -> Option<ProviderLimitAttempt> {
    let busbar_core::Error::Upstream { body, .. } = error else {
        return None;
    };
    provider_limit_refusal_body(body.as_bytes())
}

/// [`provider_limit_refusal`] over the raw upstream body of a failed attempt.
pub fn provider_limit_refusal_body(body: &[u8]) -> Option<ProviderLimitAttempt> {
    let value: serde_json::Value = serde_json::from_slice(body).ok()?;
    let error = value.get("error")?;
    if error.get("scope")?.as_str()? != PROVIDER_LIMIT_SCOPE {
        return None;
    }
    serde_json::from_value(error.get("attempts")?.as_array()?.last()?.clone()).ok()
}

struct Reader<'a>(&'a Repo);

impl ProviderReader for Reader<'_> {
    fn spend_for_provider_since(
        &self,
        provider: &str,
        since: &str,
    ) -> std::result::Result<budget::Spend, String> {
        self.0
            .spend_for_provider_since(provider, since)
            .map_err(|error| error.to_string())
    }
}

/// Reads a provider's policy, memoised for the request. A failed read answers "unlimited" rather
/// than refusing: a storage blip must not take an endpoint offline.
pub fn provider_limits_for(repo: &Repo, state: &ProviderLimitState, provider: &str) -> ProviderLimits {
    if let Some(limits) = state.cached_limits(provider) {
        return limits;
    }
    match repo.get_provider_limits(provider) {
        Ok(limits) => {
            state.cache_limits(provider, limits.clone());
            limits
        }
        Err(error) => {
            tracing::warn!(provider, %error, "provider limits read failed, treating as unlimited");
            ProviderLimits::default()
        }
    }
}

/// Go `providerNodeVerdict`: the contract expiry, the lifetime token quota and the per-period
/// spend budget, or `None` when the node is usable. The flag reports an alerting budget: the
/// request still goes through and its response carries the warning header.
fn provider_node_verdict(
    repo: &Repo,
    provider: &str,
    limits: &ProviderLimits,
) -> (Option<ProviderLimitAttempt>, bool) {
    let refusal = |axis: &str| ProviderLimitAttempt {
        provider: provider.to_owned(),
        axis: axis.to_owned(),
        ..Default::default()
    };
    if limits.expired(Utc::now()) {
        return (Some(refusal(AXIS_CONTRACT)), false);
    }
    if limits.token_quota > 0 {
        match repo.provider_token_usage(provider) {
            Err(error) => tracing::warn!(
                provider, %error,
                "provider usage read failed, treating the quota as unspent"
            ),
            Ok(used) if used >= limits.token_quota => {
                return (
                    Some(ProviderLimitAttempt {
                        limit: limits.token_quota,
                        ..refusal(AXIS_TOKEN_QUOTA)
                    }),
                    false,
                );
            }
            Ok(_) => {}
        }
    }
    if limits.cost_limit_micros > 0 {
        let now = Utc::now();
        let decision = budget::check_provider(
            Some(&Reader(repo)),
            provider,
            budget::Limits {
                limit_micros: limits.cost_limit_micros,
                limit_tokens: 0,
                period: limits.cost_period.clone(),
                alert_pct: i32::try_from(limits.cost_alert_pct).unwrap_or(0),
                hard_cutoff: limits.cost_hard_cutoff,
            },
            now,
        );
        if decision.refuse {
            let retry_after = decision
                .reset_at
                .map_or(0, |reset| (reset - now).num_seconds().max(1));
            return (
                Some(ProviderLimitAttempt {
                    limit_micros: limits.cost_limit_micros,
                    spent_micros: decision.spend.micros,
                    period: limits.cost_period.clone(),
                    retry_after,
                    ..refusal(AXIS_BUDGET)
                }),
                false,
            );
        }
        return (None, decision.alerting);
    }
    (None, false)
}

/// Decides whether a node is unusable for this whole request from its own state rather than its
/// congestion. It is the one place that decides this: candidate selection and the dispatch path
/// both ask it, so a node skipped while choosing a candidate cannot be admitted at dispatch, or
/// the other way round. A failed usage read answers "usable".
pub fn provider_node_blocked(
    repo: &Repo,
    state: &ProviderLimitState,
    provider: &str,
    limits: &ProviderLimits,
) -> Option<ProviderLimitAttempt> {
    if let Some(cached) = state.inner.lock().verdicts.get(provider) {
        return cached.clone();
    }
    let (verdict, alerting) = provider_node_verdict(repo, provider, limits);
    let mut inner = state.inner.lock();
    if verdict.is_none() && alerting {
        inner.budget_alerts.insert(provider.to_owned());
    }
    inner.verdicts.insert(provider.to_owned(), verdict.clone());
    verdict
}

/// The refusal that excludes a custom node from selection for this request, as the typed error the
/// walk reports instead of an anonymous "no active connections".
pub fn node_refusal(
    repo: &Repo,
    memo: &RequestMemo,
    provider: &str,
) -> Option<busbar_core::Error> {
    if provider.is_empty() || busbar_providers::registry::get(provider).is_some() {
        return None;
    }
    let state = ProviderLimitState::for_request(memo);
    let limits = provider_limits_for(repo, &state, provider);
    let attempt = provider_node_blocked(repo, &state, provider, &limits)?;
    Some(provider_limit_error(&state, attempt))
}

/// `node_refusal` for the candidate walk. Go reaches a refused node account by account, and every
/// attempt leaves the node-health `lastError` row on its connection (the status the client sees,
/// no cooldown); the walk refuses the node up front, so it writes those rows itself.
pub fn node_refusal_recorded(
    repo: &Repo,
    limiter: &RateLimiter,
    memo: &RequestMemo,
    provider: &str,
    model: &str,
) -> Option<busbar_core::Error> {
    if provider.is_empty() || busbar_providers::registry::get(provider).is_some() {
        return None;
    }
    let state = ProviderLimitState::for_request(memo);
    let limits = provider_limits_for(repo, &state, provider);
    let attempt = provider_node_blocked(repo, &state, provider, &limits)?;
    for connection in repo.provider_connections_for_request(memo, provider, true).unwrap_or_default() {
        record_provider_limit(repo, limiter, &state, provider, model, &connection.id, &attempt);
    }
    Some(provider_limit_error(&state, attempt))
}

/// Writes the debug trail a refusal owes an operator: a log line naming the provider, the axis and
/// the numbers; a connection `lastError` row the node-health table shows; and, through the error
/// body, the same facts for a client. Deliberately NOT a cooldown: parking a healthy account
/// because the endpoint behind it was busy for a second is the opposite of what a capacity limit
/// is for.
pub fn record_provider_limit(
    repo: &Repo,
    limiter: &RateLimiter,
    state: &ProviderLimitState,
    provider: &str,
    model: &str,
    connection_id: &str,
    attempt: &ProviderLimitAttempt,
) {
    let (window_count, active) = limiter.snapshot(&provider_scope_key(provider));
    tracing::warn!(
        provider, model, axis = %attempt.axis, limit = attempt.limit, window_count, active,
        retry_after_s = attempt.retry_after, conn = %connection_id,
        "provider limit breached"
    );
    state.record_refusal(attempt.clone());
    if connection_id.is_empty() {
        return;
    }
    // The row carries the status the client received, not a fixed one.
    let status = i64::from(provider_refusal_status(&attempt.axis));
    let message = provider_refusal_message(provider, attempt);
    if let Err(error) = repo.record_connection_scoped_error(
        connection_id,
        model,
        PROVIDER_LIMIT_SCOPE,
        status,
        &message,
        0,
    ) {
        tracing::debug!(conn = connection_id, %error, "record refusal on connection failed");
    }
}

/// Enforces one provider's limits for one upstream attempt. `Ok(None)` means the provider is
/// usable and declares no congestion limits.
pub async fn acquire_provider_attempt(
    repo: &Repo,
    limiter: &Arc<RateLimiter>,
    state: &ProviderLimitState,
    provider: &str,
    model: &str,
    connection_id: &str,
    body: &[u8],
) -> busbar_core::Result<Option<ProviderSlot>> {
    // A registry provider has no node row and so no policy.
    if provider.is_empty() || busbar_providers::registry::get(provider).is_some() {
        return Ok(None);
    }
    // Refused once in this request: waiting again would spend the whole queue timeout to be told
    // the same thing, and the pass still has other candidates.
    if let Some(attempt) = state.refused_attempt(provider) {
        tracing::debug!(provider, axis = %attempt.axis, "provider already refused this request, skipping");
        return Err(provider_limit_error(state, attempt));
    }
    let limits = provider_limits_for(repo, state, provider);
    // Node state before congestion, and before the limiter is consulted at all.
    if let Some(attempt) = provider_node_blocked(repo, state, provider, &limits) {
        record_provider_limit(repo, limiter, state, provider, model, connection_id, &attempt);
        return Err(provider_limit_error(state, attempt));
    }
    if limits.rpm <= 0 && limits.tpm <= 0 && limits.concurrency <= 0 {
        return Ok(None);
    }
    let effective = Limits {
        rpm: limits.rpm,
        tpm: limits.tpm,
        concurrency: limits.concurrency,
        queue_timeout: Duration::from_millis(limits.queue_timeout_ms.max(0) as u64),
        ..Limits::default()
    };
    // TPM is charged from the payload about to be sent, so this runs after translation and
    // trimming.
    let prompt_tokens = if effective.tpm > 0 {
        estimate_prompt_tokens(body)
    } else {
        0
    };
    match limiter
        .acquire_provider(provider, &effective, prompt_tokens)
        .await
    {
        Ok(slot) => Ok(slot),
        Err(refusal) => {
            let attempt = ProviderLimitAttempt {
                provider: provider.to_owned(),
                axis: refusal.axis.to_owned(),
                limit: refusal.limit,
                retry_after: refusal.retry_after.as_secs() as i64,
                ..Default::default()
            };
            record_provider_limit(repo, limiter, state, provider, model, connection_id, &attempt);
            Err(provider_limit_error(state, attempt))
        }
    }
}

pub struct Admission {
    pub _slot: Option<ProviderSlot>,
}

impl Admission {
    pub fn settle(&mut self, actual: i64) {
        if let Some(slot) = &mut self._slot {
            slot.settle(actual);
        }
    }
}

/// Admits a request under a custom node's own limits. A refusal never cools the account down,
/// because the account did nothing wrong.
pub async fn admit(
    repo: &Arc<Repo>,
    limiter: &Arc<RateLimiter>,
    memo: &RequestMemo,
    provider: &str,
    model: &str,
    connection: &ProviderConnection,
    body: &serde_json::Value,
) -> busbar_core::Result<Admission> {
    let state = ProviderLimitState::for_request(memo);
    let body = serde_json::to_vec(body).unwrap_or_default();
    let slot =
        acquire_provider_attempt(repo, limiter, &state, provider, model, &connection.id, &body)
            .await?;
    Ok(Admission { _slot: slot })
}
