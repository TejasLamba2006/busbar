//! Per-provider account fallback: walk the provider's connections, classify each failure, park
//! the account or model it implicates, and move to the next (Go `fallback.go`,
//! `fallback_protocol.go`, `proxy_cooldown.go`).

use std::time::{Duration, Instant};

use chrono::{DateTime, SecondsFormat, Utc};
use http::HeaderMap;
use busbar_core::{Error, Result};
use busbar_db::repo::ProviderConnection;
use busbar_executor::{ExecBody, ExecResponse};
use busbar_providers::errors::{classify_error_for_provider, is_retryable_status};
use busbar_providers::models;
use busbar_resilience::modelbreaker;
use serde_json::{Value, json};

use crate::connections::{
    SelectCtx, Selected, canonical_lock_model, codex_account_serves_model, conn_rotation_strategy,
    credential_fallback, filter_connections_for_model, filter_expired_qoder_connections,
    ignores_rate_limit,
};
use crate::retry::{UpstreamFailure, extract_error_text, format_retry_after, retryable_cooldown_sec};
use crate::{ChatRequest, ChatState, attempt_recorder, balancer};

/// Longest upstream message repeated back in a cooldown refusal.
const MAX_REASON_CHARS: usize = 300;

/// `[402]: message`, as the refusal repeats an upstream failure: one line, secrets masked
/// before the cut so a truncated secret cannot slip past the masks.
fn upstream_reason(status: Option<i64>, message: &str) -> String {
    let message = crate::lanes::guardrails::redact_secrets(message);
    let mut line = message.split_whitespace().collect::<Vec<_>>().join(" ");
    if let Some((end, _)) = line.char_indices().nth(MAX_REASON_CHARS) {
        line.truncate(end);
        line.push_str("...");
    }
    match status {
        Some(status) => format!("[{status}]: {line}"),
        None => line,
    }
}

/// `[402]: message (reset after 1m 58s)`
fn with_reset(reason: &str, until: DateTime<Utc>) -> String {
    let reset = format_retry_after(&until.to_rfc3339_opts(SecondsFormat::Millis, true));
    format!("{reason} ({reset})")
}

/// Go `modelBreakerUnavailable`: the refusal while a model sits out its cooldown.
fn model_cooling_down(retry_after: Duration, reason: Option<String>) -> UpstreamFailure {
    let mut message = "model is cooling down after repeated failures".to_owned();
    if let Some(reason) = reason {
        let reason = if retry_after.is_zero() {
            reason
        } else {
            with_reset(&reason, Utc::now() + retry_after)
        };
        message = format!("{message}: {reason}");
    }
    let mut failure = UpstreamFailure::new(
        503,
        json!({"error": {
            "message": message,
            "type": "server_error",
            "code": "model_cooling_down",
        }})
        .to_string(),
    );
    failure.local = true;
    if retry_after.as_secs() > 0 {
        failure.headers.insert(http::header::RETRY_AFTER, retry_after.as_secs().into());
    }
    failure
}

fn per_model_limited(provider: &str, model: &str, retry_after: Duration) -> UpstreamFailure {
    let message = format!("per-model rate limit reached for {provider}/{model}");
    let mut failure = UpstreamFailure::new(
        429,
        json!({"error": {"message": message, "type": "rate_limit_error", "code": 429}}).to_string(),
    );
    failure.local = true;
    let seconds = retry_after.as_millis().div_ceil(1000).max(1) as u64;
    failure.headers.insert(http::header::RETRY_AFTER, seconds.into());
    failure
}

/// Body of a gateway-produced failure, marshalled (never formatted: an error text carrying a
/// quote and a backslash must not close the JSON string early).
pub fn upstream_error_body(message: &str) -> String {
    json!({"error": {"message": message, "type": "upstream_error", "code": 502}}).to_string()
}

fn is_account_auth_failure(lower: &str) -> bool {
    [
        "no credentials",
        "invalid_grant",
        "invalid token",
        "token type is not supported",
        "authentication expired",
        "token expired",
        "account suspended",
        "account disabled",
        "incorrect api key",
        "invalid api key",
        "organization is not supported",
        "insufficient funds for organization",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
}

/// A refusal naming one model's quota rather than the account's standing.
pub fn is_model_quota_text(text: &str) -> bool {
    let upper = text.to_uppercase();
    upper.contains("QUOTA_EXHAUSTED")
        || text.contains("Individual quota reached")
        || upper.contains("MODEL_CAPACITY_EXHAUSTED")
        || upper.contains("PRICINGURL")
        || upper.contains("PRICING_URL")
        || upper.contains("STILL QUEUED")
}

fn mentions_gate(lower: &str) -> bool {
    [
        "is not supported",
        "not supported",
        "model access is disabled",
        "endpoint is unavailable",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
}

/// Whether a retryable upstream error is specific to the requested model rather than an
/// account-scoped credential failure.
pub fn is_model_scoped_error(status: u16, text: &str, model: &str, bodies: &[&[u8]]) -> bool {
    if model.is_empty() {
        return false;
    }
    let lower = text.to_lowercase();
    if is_account_auth_failure(&lower) {
        return false;
    }
    if status == 403
        && bodies
            .iter()
            .any(|body| String::from_utf8_lossy(body).contains("FreeTierError"))
    {
        return false;
    }
    if matches!(status, 429 | 403 | 503) && is_model_quota_text(text) {
        return true;
    }
    if status == 429 {
        // OpenRouter names the one model whose shared upstream is full, outside the error message.
        let upstream_full = format!("{} is temporarily rate-limited upstream", model.to_lowercase());
        if bodies
            .iter()
            .any(|body| String::from_utf8_lossy(body).to_lowercase().contains(&upstream_full))
        {
            return true;
        }
    }
    if !matches!(status, 400..=403) {
        return false;
    }
    if status == 402
        && (lower.contains("insufficient account funds") || lower.contains("insufficient funds"))
        && !lower.contains("credits are exhausted")
        && !lower.contains("spending limit")
    {
        return true;
    }
    let clean = model.to_lowercase();
    let clean = clean.rsplit('/').next().unwrap_or(&clean).to_owned();
    // Bedrock names the model without its region: `zai.glm-5.3` for `global.zai.glm-5.3`.
    if let Some((named, _)) = lower.split_once(" is not available for this account")
        && let Some(named) = named.rsplit([' ', '"', '\'', '`']).next()
        && !named.is_empty()
        && clean.ends_with(named)
    {
        return true;
    }
    (lower.contains(&clean) || lower.contains(&model.to_lowercase())) && mentions_gate(&lower)
}

/// A refusal of the credential itself — the only class a forced OAuth refresh can answer. A 403
/// counts only when its body names the token.
pub fn credential_rejected(status: u16, body: &[u8]) -> bool {
    match status {
        401 => true,
        403 => {
            let body = String::from_utf8_lossy(body).to_lowercase();
            [
                "bearer token",
                "access token",
                "token is invalid",
                "invalid token",
                "token has expired",
                "token expired",
                "expired token",
            ]
            .iter()
            .any(|marker| body.contains(marker))
        }
        _ => false,
    }
}

pub fn looks_like_account_deactivated(text: &str) -> bool {
    let lower = text.to_lowercase();
    [
        "account_deactivated",
        "account has been deactivated",
        "account has been disabled",
        "your account has been suspended",
        "this service has been disabled in this account",
    ]
    .iter()
    .any(|phrase| lower.contains(phrase))
}

/// How long an account stays off a Codex model its plan refused: the refusal costs no quota and a
/// plan can change.
const UNENTITLED_LOCK_SECONDS: i64 = 300;

/// A 400 saying this ChatGPT account's plan lacks the model; another account may have it. The whole
/// message must match: upstream errors can echo client input, and a substring would let one client
/// lock the model on accounts others share.
fn is_codex_entitlement_refusal(provider: &str, model: &str, failure: &UpstreamFailure) -> bool {
    if provider != "codex" || failure.local || failure.status != 400 {
        return false;
    }
    let base = busbar_translator::thinking::strip_suffix(model);
    serde_json::from_slice::<Value>(&failure.body).is_ok_and(|body| {
        body["error"]["code"] == "model_not_found"
            && body["error"]["message"]
                == format!("The '{base}' model is not supported when using Codex with a ChatGPT account.")
    })
}

/// One attempted request's failure, with the response parts a client or pass loop needs.
#[derive(Clone, Debug)]
pub struct AttemptError {
    pub failure: Option<UpstreamFailure>,
    pub error: Option<String>,
}

fn failure_of(response: ExecResponse, body: Vec<u8>) -> UpstreamFailure {
    UpstreamFailure {
        status: response.status,
        body,
        headers: response.headers,
        local: false,
    }
}

async fn drain(response: ExecResponse) -> (ExecResponse, Vec<u8>) {
    let ExecResponse {
        status,
        headers,
        body,
        metrics,
    } = response;
    let bytes: Vec<u8> = match body {
        ExecBody::Buffered(bytes) => bytes.to_vec(),
        ExecBody::Stream(mut stream) => {
            use futures::StreamExt;
            let mut collected = Vec::new();
            while let Some(Ok(chunk)) = stream.next().await {
                collected.extend_from_slice(&chunk);
            }
            collected
        }
    };
    let rebuilt = ExecResponse {
        status,
        headers,
        body: ExecBody::Buffered(bytes.clone().into()),
        metrics,
    };
    (rebuilt, bytes)
}

/// Rebuilds the failing response a loop ended on.
pub fn failure_response(failure: &UpstreamFailure) -> ExecResponse {
    ExecResponse {
        status: failure.status,
        headers: failure.headers.clone(),
        body: ExecBody::Buffered(failure.body.clone().into()),
        metrics: std::sync::Arc::new(busbar_executor::ExecMetrics::default()),
    }
}

/// How a provider-level walk ended without a served response.
pub enum WalkEnd {
    /// The last upstream HTTP failure (status, body, headers).
    Failure(UpstreamFailure),
    /// A transport-level or selection failure with no HTTP answer.
    Error(Error),
}

impl From<Error> for WalkEnd {
    fn from(error: Error) -> Self {
        Self::Error(error)
    }
}

/// Knobs one walk runs under.
#[derive(Clone, Debug, Default)]
pub struct WalkOptions {
    /// Connections already failed or locked earlier in this request (shared across combo
    /// members: the same account is the same quota).
    pub exclude: Vec<String>,
    /// Stop after this many failed accounts (0 = walk the whole pool).
    pub member_cap: usize,
    pub select: SelectCtx,
}

impl ChatState {
    /// Ordered candidate connections for a provider: strict assignment and model filters, then the
    /// account this conversation is bound to in front, or the rotation strategy applied once. A
    /// bound turn leaves the rotation alone, since the strategy stamps the row it picks.
    fn walk_candidates(
        &self,
        provider: &str,
        model: &str,
        session: &str,
        lease_owner: Option<&str>,
        memo: &busbar_db::repo::RequestMemo,
    ) -> std::result::Result<Vec<ProviderConnection>, WalkEnd> {
        // A custom node whose contract ended, lifetime quota is spent or budget is cut off is
        // excluded before any account is chosen, with the node's own reason (Go
        // `getBestConnection`).
        if let Some(busbar_core::Error::Upstream { status, body }) =
            crate::provider_limits::node_refusal_recorded(&self.repo, &self.provider_limiter, memo, provider, model)
        {
            return Err(WalkEnd::Failure(UpstreamFailure::new(status, body)));
        }
        let settings = self.repo.settings_for_request(memo);
        let mut connections = self.repo.provider_connections_for_request(memo, provider, true)?;
        if connections.is_empty()
            && let Some(fallback) = credential_fallback(provider)
        {
            connections = self.repo.provider_connections_for_request(memo, fallback, true)?;
        }
        connections = filter_connections_for_model(provider, connections, model, settings.as_deref());
        if provider == "codex" && !model.is_empty() {
            connections.retain(|conn| codex_account_serves_model(conn, model));
        }
        connections =
            crate::connections::filter_azure_deployment_pools(provider, connections, model);
        connections = filter_expired_qoder_connections(provider, connections);
        connections = crate::connections::filter_codex_quota_exhausted(provider, connections);
        // A leased connection is invisible to everyone but its owner, before any strategy or
        // session affinity can spend the lessee's account.
        if !connections.is_empty() {
            crate::lanes::lease::retain_visible(&mut connections, lease_owner, |conn| &conn.id);
            if connections.is_empty() {
                return Err(WalkEnd::Failure(crate::lanes::lease::capacity_failure()));
            }
        }
        let mut strategy = conn_rotation_strategy(settings.as_deref(), provider);
        let affinity = crate::connections::affinity_kind(&strategy, provider);
        let session = if affinity.is_some() { session } else { "" };
        if connections.len() > 1
            && let Some(bound) = self.session_affinity.get(provider, model, session)
        {
            if let Some(index) = connections.iter().position(|conn| conn.id == bound) {
                // A conversation that only prefers its account moves off a full one.
                if affinity == Some(true)
                    || !crate::connections::over_cap(&connections, |conn| {
                        !crate::connections::connection_model_blocked(conn, provider, model)
                    })
                    .contains(&bound)
                {
                    connections[..=index].rotate_right(1);
                    return Ok(connections);
                }
            } else {
                self.session_affinity.evict(provider, model, session);
            }
        }
        // Accounts at their `maxConcurrent` go behind the ones with room, out of the rotation.
        let full = crate::connections::split_full(&mut connections, |conn| {
            !crate::connections::connection_model_blocked(conn, provider, model)
                && !crate::connections::account_park_blocked(conn)
                    .is_some_and(|until| until > Utc::now())
        });
        let ranked =
            crate::lanes::codex::rank_by_plan(provider, &mut connections, settings.as_deref());
        if !ranked
            && connections.len() > 1
            && !strategy.rotate_strategy.is_empty()
            && strategy.rotate_strategy != "none"
        {
            if !session.is_empty() {
                strategy.sticky_limit = 1;
            }
            connections = self.apply_connection_strategy(&mut connections, &strategy);
        }
        connections.extend(full);
        Ok(connections)
    }

    /// How long the operator's per-model cap makes this caller wait (Go `admitPerModel`). It covers
    /// custom nodes only: a registry provider enforces its own quota.
    fn per_model_refusal(
        &self,
        request: &ChatRequest,
        provider: &str,
        model: &str,
    ) -> Option<Duration> {
        if !balancer::is_custom_compatible_provider(provider) {
            return None;
        }
        let settings = self.repo.settings_for_request(&request.request_memo)?;
        let limit = balancer::resolve_per_model_rate_limit(
            settings.per_model_rate_limit.as_ref(),
            provider,
            model,
        );
        let scope = balancer::per_model_scope(&request.session_id, &request.api_key_id);
        let (allowed, wait) = self.balancer.per_model.allow(provider, model, &scope, limit);
        (!allowed).then_some(wait)
    }

    /// Remembers which account served this conversation, when the provider keeps conversations.
    fn bind_session(&self, request: &ChatRequest, provider: &str, model: &str, session: &str, connection_id: &str) {
        if session.is_empty() {
            return;
        }
        let strategy = conn_rotation_strategy(self.repo.settings_for_request(&request.request_memo).as_deref(), provider);
        if let Some(owned) = crate::connections::affinity_kind(&strategy, provider) {
            self.session_affinity.bind(provider, model, session, connection_id, owned);
        }
    }

    /// Why the accounts this caller may use are cooling down: the last error of the one that
    /// frees up first (Go Busbar `credentials.lastError`). Only rows in the caller's scope are
    /// read, so a client key never sees another account's failure.
    fn cooldown_reason(
        &self,
        memo: &busbar_db::repo::RequestMemo,
        provider: &str,
        model: &str,
    ) -> Option<String> {
        let mut connections = self.repo.provider_connections_for_request(memo, provider, true).ok()?;
        if connections.is_empty()
            && let Some(fallback) = credential_fallback(provider)
        {
            connections = self.repo.provider_connections_for_request(memo, fallback, true).ok()?;
        }
        let now = Utc::now();
        let lock_key = canonical_lock_model(provider, model);
        let locks = [
            "rateLimitedUntil".to_owned(),
            "accountLockedUntil".to_owned(),
            "oauthLockedUntil".to_owned(),
            format!("modelLock_{lock_key}"),
            format!("modelLock_{model}"),
        ];
        let (until, reason) = connections
            .iter()
            .filter(|conn| !ignores_rate_limit(conn))
            .filter_map(|conn| {
                let data: Value = serde_json::from_str(&conn.data).ok()?;
                let until = locks
                    .iter()
                    .filter_map(|key| data.get(key)?.as_str())
                    .filter_map(|at| DateTime::parse_from_rfc3339(at).ok())
                    .map(|at| at.with_timezone(&Utc))
                    .filter(|at| *at > now)
                    .max()?;
                let error = data.get("lastError")?;
                let reason = match error.as_str() {
                    Some(message) => {
                        upstream_reason(data.get("errorCode").and_then(Value::as_i64), message)
                    }
                    None => {
                        // A later failure of another model says nothing about this one.
                        if error
                            .get("model")
                            .and_then(Value::as_str)
                            .is_some_and(|failed| failed != model && failed != lock_key)
                        {
                            return None;
                        }
                        upstream_reason(
                            error.get("status").and_then(Value::as_i64),
                            error.get("message")?.as_str()?,
                        )
                    }
                };
                Some((until, reason))
            })
            .min_by_key(|(until, _)| *until)?;
        Some(with_reset(&reason, until))
    }

    /// Writes the locks and cooldowns one retryable failure earns the connection it came from.
    pub(crate) fn park_after_failure(
        &self,
        selected: &Selected,
        provider: &str,
        model: &str,
        failure: &UpstreamFailure,
        combo_gateway_fault: bool,
    ) {
        if busbar_providers::errors::is_transient_drop(failure.status, &failure.body) {
            return;
        }
        let conn = &selected.conn;
        let text = extract_error_text(&failure.body);
        // Go `classifyClaudeError`: a request-scoped Claude failure parks nothing, and a unified
        // rate-limit rejection carries the exact reset the generic clamp would cut short.
        let claude_parking =
            crate::lanes::claude::parking_for(provider, failure.status, &text, &failure.headers);
        if claude_parking == crate::lanes::claude::ClaudeParking::Spare {
            return;
        }
        let backoff_level = serde_json::from_str::<Value>(&conn.data)
            .ok()
            .and_then(|data| data.get("backoffLevel").and_then(Value::as_i64))
            .unwrap_or(0)
            .clamp(0, 15) as u32;
        let classification = classify_error_for_provider(
            failure.status,
            &text,
            backoff_level,
            provider,
            Some(failure.body.as_slice()),
        );
        let mut cooldown_sec = retryable_cooldown_sec(
            failure.status,
            Duration::from_millis(classification.cooldown_ms),
            Some(failure),
            provider,
        );
        if let crate::lanes::claude::ClaudeParking::ParkSeconds(exact) = claude_parking {
            cooldown_sec = exact;
        }
        let message = if text.is_empty() {
            format!("{} upstream error", failure.status)
        } else {
            text.clone()
        };
        let lock_key = canonical_lock_model(provider, model);
        let new_backoff = i64::from(classification.new_backoff_level);
        let ignores = selected.data.ignore_rate_limit;
        if !ignores {
            let _ = self
                .repo
                .lock_connection_model(&conn.id, &lock_key, cooldown_sec, new_backoff);
            if lock_key != model {
                let _ = self
                    .repo
                    .lock_connection_model(&conn.id, model, cooldown_sec, new_backoff);
            }
            let name = conn.name.as_deref().or(conn.email.as_deref()).unwrap_or_default();
            self.record_cooldown(crate::usage_log::Cooldown {
                connection_id: &conn.id,
                connection_name: name,
                provider,
                model,
                seconds: cooldown_sec,
                status: failure.status,
                reason: &message,
            });
        }
        // A 404 is about the model on this account, never about the account.
        let scoped = classification.model_scoped
            || failure.status == 404
            || is_model_scoped_error(failure.status, &text, model, &[failure.body.as_slice()])
            || (combo_gateway_fault && is_combo_gateway_fault(failure));
        if scoped || ignores {
            let _ = self.repo.record_connection_scoped_error(
                &conn.id,
                model,
                "chat",
                i64::from(failure.status),
                &message,
                new_backoff,
            );
        } else {
            if looks_like_account_deactivated(&text)
                && let Ok((until, _)) = self.repo.record_connection_account_ban_failure(&conn.id)
            {
                cooldown_sec = (until - Utc::now()).num_seconds();
            }
            let until = (Utc::now() + chrono::Duration::seconds(cooldown_sec))
                .to_rfc3339_opts(SecondsFormat::Secs, true);
            let _ = self.repo.lock_connection_rate_limit(
                &conn.id,
                &until,
                i64::from(failure.status),
                &message,
                new_backoff,
            );
            self.session_affinity.evict_connection(&conn.id);
        }
    }

    /// Walks the provider's accounts until one serves the request. `Ok` carries the served
    /// response; `Err` the way the walk ended.
    pub(crate) async fn walk_accounts(
        &self,
        request: &ChatRequest,
        provider: &str,
        model: &str,
        options: &mut WalkOptions,
    ) -> std::result::Result<ExecResponse, WalkEnd> {
        let this = self.clone();
        let memo = request.request_memo.clone();
        let mut select = options.select.clone();
        select.client = memo.client();
        select.session_id = request.session_id.clone();
        select.routing_tags = crate::routing_tags::resolve_request_routing_tags(&request.body);
        select.is_probe |= crate::probe::is_probe();
        let (p, m) = (provider.to_owned(), model.to_owned());
        let mut pinned = request.target.connection_id.clone();
        let lease = request.lease.as_deref();
        if let Some(lease) = lease {
            pinned = crate::lanes::lease::apply_fence(lease, &pinned).map_err(WalkEnd::Failure)?;
        }
        // A lease on a connection outside the key's scope is not the key's to learn of.
        if !pinned.is_empty()
            && self.pinned_row(&pinned, provider, &select).ok().flatten().is_some()
            && let Some(refusal) = crate::lanes::lease::pin_refusal(&pinned, lease)
        {
            return Err(WalkEnd::Failure(refusal));
        }
        // Go `handleAccountFallback`: a provider/model whose every account is locked is refused
        // before any account is chosen (a pin or a probe reports its own state instead).
        if pinned.is_empty()
            && !select.is_probe
            && !self.repo.provider_available_for_request(&memo, provider, model)
        {
            let name = crate::resolution::public_provider_name(&self.repo, provider);
            let message = match self.cooldown_reason(&memo, provider, model) {
                Some(reason) => format!("[{name}/{model}] {reason}"),
                None => format!("provider {name}/{model} is unhealthy"),
            };
            return Err(WalkEnd::Failure(UpstreamFailure::new(
                503,
                json!({"error": {
                    "message": message,
                    "type": "server_error",
                }})
                .to_string(),
            )));
        }
        let lease_owner = lease.map(|lease| lease.owner.clone());
        let session = if select.is_probe { String::new() } else { select.session_id.clone() };
        let candidates_of = || {
            let (this, p, m, memo) = (this.clone(), p.clone(), m.clone(), memo.clone());
            let (session, owner) = (session.clone(), lease_owner.clone());
            async move {
                tokio::task::spawn_blocking(move || {
                    this.walk_candidates(&p, &m, &session, owner.as_deref(), &memo)
                })
                .await
                .map_err(|error| WalkEnd::Error(Error::internal(error.to_string())))?
            }
        };
        let mut candidates = candidates_of().await?;
        // Every Codex account parked: re-read live quota before refusing them one by one.
        if provider == "codex"
            && !candidates.is_empty()
            && candidates
                .iter()
                .all(|conn| crate::codex_quota_block::is_codex_connection_exhausted(&conn.id))
            && Box::pin(crate::connections::probe_codex_quota_unblocks(self, &candidates)).await
        {
            candidates = candidates_of().await?;
        }
        if pinned.is_empty() && !select.is_probe {
            busbar_resilience::observ::default_metrics().inc_fallback(
                provider,
                model,
                busbar_resilience::observ::FALLBACK_UNHEALTHY,
            );
        }
        let mut order = std::collections::VecDeque::new();
        if !pinned.is_empty() {
            order.push_back(pinned.clone());
        }
        order.extend(
            candidates
                .iter()
                .map(|conn| conn.id.clone())
                .filter(|id| *id != pinned),
        );
        if order.is_empty() {
            // Nothing in the pool: selection reports why (no-auth providers answer a virtual row).
            let has_virtual_connection = busbar_providers::registry::get(provider).is_some_and(|config| {
                config.no_auth || config.default_api_key.is_some_and(|key| !key.is_empty())
            });
            if !has_virtual_connection {
                busbar_resilience::observ::default_metrics().inc_fallback(
                    provider,
                    model,
                    busbar_resilience::observ::FALLBACK_NO_CONNECTION,
                );
            }
            order.push_back(String::new());
        }
        let mut last: Option<WalkEnd> = None;
        let mut not_the_account = Vec::new();
        let mut tried = 0usize;
        let proxy_walk = std::sync::Arc::new(crate::proxy_pool::ProxyWalk::default());
        // Accounts passed over because they are at their `maxConcurrent`.
        let mut full: Vec<crate::account_limit::FullAccount> = Vec::new();
        let mut deadline = None;
        loop {
            let mut place = None;
            let candidate = if let Some(next) = order.pop_front() {
                next
            } else if full.is_empty() {
                break;
            } else {
                // Nobody with room could serve: wait for a place, unless the combo can go on.
                let waited = if busbar_executor::zero_content_probe() == Some(true) {
                    Err(crate::account_limit::refusal("and the combo has another member"))
                } else {
                    let until = *deadline.get_or_insert_with(|| tokio::time::Instant::now() + crate::account_limit::MAX_WAIT);
                    crate::account_limit::wait_for_place(full.clone(), until).await
                };
                match waited {
                    Ok(got) => {
                        let id = got.account().to_owned();
                        full.retain(|(account, _)| *account != id);
                        place = Some(got);
                        id
                    }
                    Err(refusal) => {
                        last = Some(WalkEnd::Failure(refusal));
                        break;
                    }
                }
            };
            if options.exclude.contains(&candidate) && !candidate.is_empty() {
                continue;
            }
            if options.member_cap > 0 && tried >= options.member_cap {
                break;
            }
            // Go `modelBreakerAllowed`: the pair is out of rotation, so no account can serve it. A
            // probe exists to report what the model does right now.
            let breaker = modelbreaker::breaker_for(provider, model, Default::default());
            // The breaker is shared by every key and tracks the operator's accounts: a client's
            // own failing account must not cool a model down for anyone else.
            let shared_breaker = !select.is_probe
                && select.client.as_ref().is_none_or(|client| !client.owns(provider));
            if shared_breaker && !breaker.allow() {
                last = Some(WalkEnd::Failure(model_cooling_down(
                    breaker.retry_after(),
                    breaker.reason(),
                )));
                break;
            }
            if !select.is_probe
                && let Some(retry_after) = self.per_model_refusal(request, provider, model)
            {
                let name = crate::resolution::public_provider_name(&self.repo, provider);
                last = Some(WalkEnd::Failure(per_model_limited(&name, model, retry_after)));
                break;
            }
            let selected = {
                let this = self.clone();
                let select = crate::connections::SelectCtx {
                    excluded_pools: proxy_walk.excluded_pools(),
                    settings: self.repo.settings_for_request(&request.request_memo),
                    ..select.clone()
                };
                let (p, m, candidate) = (p.clone(), m.clone(), candidate.clone());
                tokio::task::spawn_blocking(move || {
                    this.get_best_connection(&p, &candidate, &[], &m, &select)
                })
                .await
                .map_err(|error| WalkEnd::Error(Error::internal(error.to_string())))?
            };
            let selected = match selected {
                Ok(selected) => selected,
                Err(mut error) => {
                    if error.0.starts_with("no available connections")
                        && let Some(reason) = self.cooldown_reason(&memo, provider, model)
                    {
                        error.0 = format!("{}: {reason}", error.0);
                    }
                    // Go `handleAccountFallback`: a pin that cannot be resolved ends the request;
                    // it never falls through to another account.
                    if !pinned.is_empty() && candidate == pinned {
                        return Err(WalkEnd::Error(Error::Transport(format!(
                            "pinned connection {pinned}: {error}"
                        ))));
                    }
                    if last.is_none() {
                        last = Some(WalkEnd::Error(error.into()));
                    }
                    continue;
                }
            };
            // Go `handleAccountFallback`: a connection with no credential and no provider default
            // is skipped before any dial, so nothing leaves the gateway unauthenticated.
            if !connection_can_authenticate(provider, &selected.data) {
                if last.is_none() {
                    last = Some(WalkEnd::Error(Error::Transport(format!(
                        "connection {} has no API key",
                        selected.conn.id
                    ))));
                }
                options.exclude.push(selected.conn.id.clone());
                not_the_account.push(selected.conn.id.clone());
                continue;
            }
            place = place.filter(|place| place.account() == selected.conn.id);
            if place.is_none() {
                match crate::account_limit::enter(&selected.conn) {
                    crate::account_limit::Entry::Unlimited => {}
                    crate::account_limit::Entry::Entered(got) => place = Some(got),
                    crate::account_limit::Entry::Full(account) => {
                        if !full.contains(&account) {
                            full.push(account);
                        }
                        // A pinned account is the one the caller wants, so the others wait too.
                        if !pinned.is_empty() && candidate == pinned {
                            order.clear();
                        }
                        continue;
                    }
                }
            }
            if let Some(lease) = lease {
                // The pinned account turned out ineligible and the pool answered instead: the
                // lease must not keep pointing at the abandoned account (Go
                // `invalidateLeaseForPinDrop`).
                if !pinned.is_empty() && candidate == pinned && selected.conn.id != pinned {
                    crate::lanes::lease::end(&lease.owner, lease.generation);
                }
                crate::lanes::lease::claim_for_request(lease, &selected.conn.id)
                    .map_err(WalkEnd::Failure)?;
            }
            let attempts = attempt_recorder::attempt_count(request.log.recorder.as_ref());
            // Boxed for the same reason as `dispatch_inner`: 55 KB of state otherwise sits in
            // this already large poll frame.
            let outcome = Box::pin(self.dial_walking_pools(request, provider, model, &selected, &proxy_walk)).await;
            match outcome {
                Ok(mut response) => {
                    self.bind_session(request, provider, model, &session, &selected.conn.id);
                    attempt_recorder::inject_route_headers(
                        &mut response.headers,
                        attempt_recorder::route_headers(),
                        &crate::resolution::public_provider_name(&self.repo, provider),
                        model,
                        &request.target.combo_name,
                        attempts,
                    );
                    // The context budget of the request being served (Go `injectContextHeaders`).
                    crate::context_limit::inject_context_headers(
                        &mut response.headers,
                        &crate::context_limit::resolve_context_budget(
                            request.key_context_limit,
                            provider,
                            model,
                            || {
                                request.body.as_object().map_or(0, |object| {
                                    busbar_auth::middleware::ratelimit::estimate_prompt_tokens_from_map(object)
                                        .max(0) as usize
                                })
                            },
                        ),
                    );
                    return Ok(match place {
                        Some(place) => hold_until_stream_ends(response, place),
                        None => response,
                    });
                }
                Err(AttemptError {
                    failure: Some(failure),
                    ..
                }) => {
                    // A guardrail block or hook verdict is final for the whole turn: no account
                    // rotation, no cooldown.
                    if crate::lanes::guardrails::is_terminal(&failure.headers) {
                        return Err(WalkEnd::Failure(failure));
                    }
                    tried += 1;
                    options.exclude.push(selected.conn.id.clone());
                    // Go `isProxyEgressRefusal`: nothing left the process, and another account
                    // would send the request over an egress the operator did not choose.
                    if !pinned.is_empty()
                        && selected.conn.id == pinned
                        && crate::egress::is_proxy_egress_refusal(failure.status, &failure.body)
                    {
                        return Err(WalkEnd::Failure(failure));
                    }
                    // A custom JSON endpoint may already have performed its operation: one
                    // attempt is final, with no account rotation (Go `isCustomJSONConn`).
                    if crate::connections::is_custom_json_connection(&selected.conn) {
                        return Err(WalkEnd::Failure(failure));
                    }
                    if failure
                        .body
                        .windows(b"\"scope\":\"provider\"".len())
                        .any(|part| part == b"\"scope\":\"provider\"")
                    {
                        last = Some(WalkEnd::Failure(failure));
                        continue;
                    }
                    // A flaky 200 is the answer's fault, not the account's: the combo moves on.
                    if busbar_executor::is_flaky_failure(failure.status, &failure.body) {
                        return Err(WalkEnd::Failure(failure));
                    }
                    // Our own admission queue refused: exclude the account for this pass but
                    // never cool it (Go `isLocalQueueRefusal`).
                    if crate::lanes::antigravity::is_local_queue_refusal(Some(&failure)) {
                        last = Some(WalkEnd::Failure(failure));
                        continue;
                    }
                    // An OpenCode free-tier refusal is an egress verdict, not an account or model
                    // fault: the account is only excluded for this pass, never cooled down.
                    if crate::opencode_closure::is_free_tier_refusal(provider, &failure) {
                        last = Some(WalkEnd::Failure(failure));
                        continue;
                    }
                    // free-pi wants the ad viewed in the dashboard: no other attempt, and the
                    // account is not cooled so the request works right after the view.
                    if provider == "free-pi"
                        && busbar_executor::is_free_pi_ads_required(failure.status, &failure.body)
                    {
                        return Err(WalkEnd::Failure(failure));
                    }
                    // A conversation another account opened is refused by the conversation, not
                    // the credential: the account still serves every other one.
                    if failure.is_conversation_owned_refusal() {
                        last = Some(WalkEnd::Failure(failure));
                        continue;
                    }
                    // A verdict on this account's plan: the pair is locked for it alone, and the
                    // breaker every account shares is not charged.
                    if is_codex_entitlement_refusal(provider, model, &failure) {
                        if !select.is_probe {
                            let id = &selected.conn.id;
                            let _ = self.repo.lock_connection_model(id, model, UNENTITLED_LOCK_SECONDS, 0);
                            let _ = self.repo.record_connection_scoped_error(
                                id,
                                model,
                                "chat",
                                i64::from(failure.status),
                                &extract_error_text(&failure.body),
                                0,
                            );
                        }
                        last = Some(WalkEnd::Failure(failure));
                        continue;
                    }
                    let metrics = busbar_resilience::observ::default_metrics();
                    metrics.inc_upstream_error(provider, model, i32::from(failure.status));
                    metrics.inc_fallback(
                        provider,
                        model,
                        busbar_resilience::observ::FALLBACK_UPSTREAM_ERROR,
                    );
                    let dropped =
                        busbar_providers::errors::is_transient_drop(failure.status, &failure.body);
                    if shared_breaker
                        && !dropped
                        && modelbreaker::counts_toward_breaker(&modelbreaker::classify(
                            failure.status,
                            &failure.body,
                        ))
                    {
                        breaker.set_reason(upstream_reason(
                            Some(i64::from(failure.status)),
                            &extract_error_text(&failure.body),
                        ));
                        breaker.record_failure();
                    }
                    if models::is_model_deprecation(failure.status, &failure.body) {
                        if !select.is_probe {
                            self.model_filings.retired(
                                &self.repo,
                                &selected.conn.id,
                                provider,
                                model,
                                &failure.body,
                            );
                        }
                        last = Some(WalkEnd::Failure(failure));
                        // Every account answers the same, so a combo goes to its next member, which
                        // may need this very account.
                        if !request.target.combo_models.is_empty() {
                            options.exclude.retain(|id| *id != selected.conn.id);
                            break;
                        }
                        continue;
                    }
                    let model_scoped = is_model_scoped_error(
                        failure.status,
                        &extract_error_text(&failure.body),
                        model,
                        &[failure.body.as_slice()],
                    );
                    if !select.is_probe
                        && !dropped
                        && (matches!(failure.status, 404 | 500..=504)
                            || (failure.status == 429 && model_scoped))
                    {
                        self.model_filings.cooling_down(&self.repo, provider, model);
                    }
                    // A prompt that does not fit this model fails on every account, and the account
                    // is healthy: a combo moves to its next member without cooling this one.
                    if !request.target.combo_models.is_empty()
                        && busbar_providers::errors::is_model_fit_error(failure.status, &failure.body)
                    {
                        last = Some(WalkEnd::Failure(failure));
                        options.exclude.retain(|id| *id != selected.conn.id);
                        break;
                    }
                    // Provider-specific error codes can make a request-scoped 400 a credit verdict.
                    let classification = classify_error_for_provider(
                        failure.status,
                        &extract_error_text(&failure.body),
                        0,
                        provider,
                        Some(&failure.body),
                    );
                    let retryable = is_retryable_status(failure.status)
                        || model_scoped
                        // Only a 400 or a 413 (Groq's per-minute token limit) can turn into a
                        // quota verdict; a 5xx never parks here.
                        || (matches!(failure.status, 400 | 413)
                            && classification.should_fallback
                            && classification.cooldown_ms > 0)
                        || classification.model_scoped
                        // Antigravity reads its own roster and quota; its 404 stays the answer.
                        || (failure.status == 404 && provider != "antigravity");
                    if retryable {
                        let combo_gateway_fault = !request.target.combo_models.is_empty()
                            && is_combo_gateway_fault(&failure);
                        if combo_gateway_fault {
                            not_the_account.push(selected.conn.id.clone());
                        }
                        // A probe reports the upstream's answer and leaves the account alone.
                        if !crate::probe::is_probe() {
                            self.park_after_failure(
                                &selected,
                                provider,
                                model,
                                &failure,
                                combo_gateway_fault,
                            );
                        }
                        last = Some(WalkEnd::Failure(failure));
                        continue;
                    }
                    // Neither of these says anything about the account, so a sibling model of the
                    // same combo may still need it.
                    not_the_account.push(selected.conn.id.clone());
                    if failure.status >= 500 {
                        last = Some(WalkEnd::Failure(failure));
                        continue;
                    }
                    // A request-scoped answer (400, 404, ...) is the same on every account.
                    options.exclude.retain(|id| !not_the_account.contains(id));
                    return Err(WalkEnd::Failure(failure));
                }
                Err(AttemptError {
                    error: Some(message),
                    ..
                }) => {
                    tried += 1;
                    options.exclude.push(selected.conn.id.clone());
                    not_the_account.push(selected.conn.id.clone());
                    let strict_refusal = !pinned.is_empty()
                        && selected.conn.id == pinned
                        && message.contains(busbar_executor::STRICT_PROXY_REQUIRED);
                    last = Some(WalkEnd::Error(Error::Transport(message)));
                    if strict_refusal {
                        return Err(last.take().expect("just set"));
                    }
                    if crate::connections::is_custom_json_connection(&selected.conn) {
                        return Err(last.take().expect("just set"));
                    }
                    // Transport failures park nothing: the next account may hold a working path.
                    continue;
                }
                Err(_) => continue,
            }
        }
        options
            .exclude
            .retain(|connection| !not_the_account.contains(connection));
        Err(match last {
            Some(WalkEnd::Failure(failure)) => {
                WalkEnd::Failure(crate::opencode_closure::closure_failure(provider, failure))
            }
            Some(end) => end,
            None => WalkEnd::Error(Error::Transport(format!(
                "no available connections for provider: {provider}"
            ))),
        })
    }

    /// Sends the request through one selected connection (token refresh, one forced refresh on a
    /// rejected credential, usage bookkeeping) and classifies the answer.
    pub(crate) async fn dial_connection(
        &self,
        request: &ChatRequest,
        provider: &str,
        model: &str,
        selected: &Selected,
    ) -> std::result::Result<ExecResponse, AttemptError> {
        let transport = |error: Error| AttemptError {
            failure: None,
            error: Some(crate::service::client_message_of(&error)),
        };
        let connection = selected.conn.clone();
        // Go `gemini_handler.go`: per-connection serial slot, backoff and breaker before the
        // dial. The guard rides the response stream, so the slot frees when the stream ends,
        // errors or the client disconnects, and when this future is cancelled.
        let admission = if matches!(provider, "antigravity" | "gemini-cli") {
            match crate::lanes::antigravity::admit(&connection.id).await {
                Ok(admission) => Some(admission),
                Err(crate::lanes::antigravity::AdmitError::Refused(failure)) => {
                    return Err(AttemptError {
                        failure: Some(failure),
                        error: None,
                    });
                }
                Err(crate::lanes::antigravity::AdmitError::TimedOut) => {
                    return Err(transport(Error::Transport(
                        "antigravity connection queue wait timed out".into(),
                    )));
                }
            }
        } else {
            None
        };
        let balancer = self.balancer.clone();
        self.tracker
            .with(|tracker| tracker.track_pending(model, provider, &connection.id, true));
        balancer.least_busy.note_pick(&connection.id);
        let started = Instant::now();
        let result = self
            .dial_inner(request, provider, model, connection.clone())
            .await;
        let (served, failed) = match &result {
            Ok(response) => (
                (200..300).contains(&response.status),
                !(200..300).contains(&response.status),
            ),
            Err(_) => (false, true),
        };
        balancer.least_busy.note_release(&connection.id, failed);
        if served {
            balancer
                .latency
                .record(&connection.id, started.elapsed().as_millis() as i64);
        }
        match result {
            Ok(response) if (200..300).contains(&response.status) => {
                if admission.is_some() {
                    crate::lanes::antigravity::record_outcome(&connection.id, response.status, &[]);
                }
                Ok(match admission {
                    Some(admission) => hold_until_stream_ends(response, admission),
                    None => response,
                })
            }
            Ok(response) => {
                self.tracker
                    .with(|tracker| tracker.track_pending(model, provider, &connection.id, false));
                let (response, body) = drain(response).await;
                if admission.is_some() {
                    crate::lanes::antigravity::record_outcome(
                        &connection.id,
                        response.status,
                        &body,
                    );
                }
                Err(AttemptError {
                    failure: Some(failure_of(response, body)),
                    error: None,
                })
            }
            Err(Error::Upstream { status, body }) => {
                self.tracker
                    .with(|tracker| tracker.track_pending(model, provider, &connection.id, false));
                if admission.is_some() {
                    crate::lanes::antigravity::record_outcome(
                        &connection.id,
                        status,
                        body.as_bytes(),
                    );
                }
                Err(AttemptError {
                    failure: Some(UpstreamFailure::new(status, body.into_bytes())),
                    error: None,
                })
            }
            // Go `ensureResponsesChatBody`: a Responses body the bridge refuses (an allowed_tools
            // filter that admits no declared tool, an input item without a role) is the client's
            // mistake, a local 400 the walk does not retry on a sibling account.
            Err(Error::BadRequest(message)) if request.client_format == busbar_core::ClientFormat::Responses => {
                self.tracker
                    .with(|tracker| tracker.track_pending(model, provider, &connection.id, false));
                let mut failure = UpstreamFailure::new(
                    400,
                    json!({"error": {
                        "message": message,
                        "type": "invalid_request_error",
                        "code": "bad_request",
                    }})
                    .to_string(),
                );
                failure.local = true;
                Err(AttemptError {
                    failure: Some(failure),
                    error: None,
                })
            }
            Err(error) => {
                self.tracker
                    .with(|tracker| tracker.track_pending(model, provider, &connection.id, false));
                Err(transport(error))
            }
        }
    }

    async fn dial_inner(
        &self,
        request: &ChatRequest,
        provider: &str,
        model: &str,
        connection: ProviderConnection,
    ) -> Result<ExecResponse> {
        let dial = crate::service::dial_connection_inner(self, request, provider, model, connection);
        // Go `attachProviderRetryPolicy`: the provider's configured transient-retry tuning.
        let policy = self
            .repo
            .settings_for_request(&request.request_memo)
            .and_then(|settings| settings.provider_overrides.get(provider)?.retry_policy.clone());
        match policy {
            Some(policy) => {
                let policy = busbar_executor::RetryPolicyOverride {
                    attempts: policy.attempts.max(0) as u32,
                    delay: Duration::from_millis(policy.delay_ms.max(0) as u64),
                    backoff: policy.backoff,
                    jitter: policy.jitter,
                };
                busbar_executor::with_retry_policy(policy, dial).await
            }
            None => dial.await,
        }
    }
}

/// Go `handleAccountFallback`'s credential gate: an API key or token, a provider that carries its
/// own default key, an ACP lane that resolves credentials itself, or a custom JSON node that
/// sends none.
pub(crate) fn connection_can_authenticate(provider: &str, data: &crate::conn_data::ConnectionData) -> bool {
    if !data.api_key.is_empty() || !data.access_token.is_empty() {
        return true;
    }
    if crate::lanes::acp::is_acp_provider(provider) {
        return true;
    }
    if busbar_providers::registry::get(provider)
        .is_some_and(|config| config.no_auth || config.default_api_key.is_some_and(|key| !key.is_empty()))
    {
        return true;
    }
    busbar_policy::customjson::is_connection(&data.provider_specific_data)
        && busbar_policy::customjson::from_connection(&data.provider_specific_data)
            .is_ok_and(|(config, _)| config.auth_type == busbar_policy::customjson::AuthType::None)
}

/// Keeps an admission or in-flight slot alive until the response body is dropped (stream end, error or
/// client disconnect); a buffered body is complete, so the admission ends with it.
fn hold_until_stream_ends<T: Send + 'static>(
    mut response: ExecResponse,
    admission: T,
) -> ExecResponse {
    use futures::StreamExt;
    if let ExecBody::Stream(stream) = response.body {
        response.body = ExecBody::Stream(Box::pin(stream.map(move |item| {
            let _held = &admission;
            item
        })));
    }
    response
}

fn is_combo_gateway_fault(failure: &UpstreamFailure) -> bool {
    if failure.local || !matches!(failure.status, 502..=504) {
        return false;
    }
    !serde_json::from_slice::<Value>(&failure.body)
        .ok()
        .and_then(|body| {
            body.pointer("/error/code")
                .or_else(|| body.get("code"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .is_some_and(|code| {
            matches!(
                code.as_str(),
                "empty_content" | "STREAM_READINESS_TIMEOUT" | "STREAM_EARLY_EOF"
            )
        })
}

pub fn connection_ignores_rate_limit(conn: &ProviderConnection) -> bool {
    ignores_rate_limit(conn)
}

/// Standalone view of a JSON error for logs.
pub fn error_value(failure: &UpstreamFailure) -> Value {
    serde_json::from_slice(&failure.body).unwrap_or(Value::Null)
}

pub(crate) fn capture_header_quota(
    provider: &str,
    connection: &ProviderConnection,
    headers: &HeaderMap,
) {
    let names = busbar_providers::registry::get(provider).map_or_else(
        busbar_resilience::headerquota::HeaderQuotaNames::default,
        |config| busbar_resilience::headerquota::HeaderQuotaNames {
            limit: config.quota_headers.limit.unwrap_or_default().into(),
            used: config.quota_headers.used.unwrap_or_default().into(),
            remaining: config.quota_headers.remaining.unwrap_or_default().into(),
            reset: config.quota_headers.reset.unwrap_or_default().into(),
        },
    );
    let data = crate::conn_data::parse_connection_data(&connection.data).unwrap_or_default();
    let provider_specific_data = Value::Object(data.provider_specific_data);
    let names = busbar_resilience::headerquota::resolve_names(Some(&names), Some(&provider_specific_data));
    if names.enabled() {
        busbar_resilience::headerquota::update(
            &connection.id,
            headers,
            &names,
            std::time::SystemTime::now(),
        );
    }
}
