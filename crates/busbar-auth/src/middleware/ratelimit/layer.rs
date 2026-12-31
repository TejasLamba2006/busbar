//! The axum middleware: quota, budget, TPM reservation, IP ceiling, then the key's windows.

use super::{
    Defaults, IpLimits, Limits, RateLimiter, TokenUsageReader, estimate_prompt_tokens, limits_for,
    quota::{BudgetOutcome, ReservedTokens, budget_check, quota_check, write_remaining_headers},
};
use crate::{AuthenticatedApiKey, errors::json_error, login_client_ip};
use axum::{
    body::{Body, to_bytes},
    extract::State,
    http::{HeaderMap, HeaderName, HeaderValue, Request, StatusCode, header},
    middleware::Next,
    response::Response,
};
use http_body_util::BodyExt;
use std::{
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const MAX_TOKEN_SCAN_BODY: usize = 4 << 20;

/// What the middleware needs besides the request.
#[derive(Clone)]
pub struct RateLimitState {
    pub limiter: Arc<RateLimiter>,
    pub defaults: Option<Defaults>,
    pub usage: Option<Arc<dyn TokenUsageReader>>,
}

pub(super) fn queue_limit(limits: &Limits) -> i64 {
    if limits.concurrency > 0 {
        limits.concurrency
    } else {
        limits.rpm
    }
}

pub(super) fn queue_scope(limits: &Limits) -> &'static str {
    if limits.concurrency > 0 {
        "concurrency"
    } else {
        "rpm"
    }
}

pub(super) fn queue_retry_after(limits: &Limits) -> i64 {
    if limits.queue_timeout.is_zero() {
        1
    } else {
        limits.queue_timeout.as_secs() as i64 + 1
    }
}

fn set(headers: &mut HeaderMap, name: &'static str, value: &str) {
    if let Ok(value) = HeaderValue::from_str(value) {
        headers.insert(HeaderName::from_static(name), value);
    }
}

/// The scope label a refusal is reported under; anything unknown reads as `rpm`.
pub(super) fn rate_limit_scope(scope: &str) -> &'static str {
    match scope {
        "concurrency" => "concurrency",
        "tpm" => "tpm",
        "token_quota" => "token_quota",
        _ => "rpm",
    }
}

fn reject_rate_limited(key_id: &str, limits: &Limits, retry_after: i64, scope: &str) -> Response {
    tracing::warn!(
        key = key_id,
        retry_after,
        scope = rate_limit_scope(scope),
        "rate limit"
    );
    busbar_resilience::observ::default_metrics().inc_rate_limit_reject(
        rate_limit_scope(scope),
        key_id,
    );
    let mut response = json_error(
        StatusCode::TOO_MANY_REQUESTS,
        &format!("Rate limit exceeded. Retry after {retry_after}s."),
    );
    let headers = response.headers_mut();
    set(headers, "retry-after", &retry_after.to_string());
    if limits.rpm > 0 {
        set(headers, "x-ratelimit-limit", &limits.rpm.to_string());
        set(headers, "x-ratelimit-limit-rpm", &limits.rpm.to_string());
    }
    if limits.tpm > 0 {
        set(headers, "x-ratelimit-limit-tpm", &limits.tpm.to_string());
    }
    if limits.concurrency > 0 {
        set(
            headers,
            "x-ratelimit-limit-concurrency",
            &limits.concurrency.to_string(),
        );
    }
    set(headers, "x-ratelimit-remaining", "0");
    let reset = SystemTime::now()
        .checked_add(Duration::from_secs(retry_after.max(0) as u64))
        .and_then(|at| at.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |since| since.as_secs());
    set(headers, "x-ratelimit-reset", &reset.to_string());
    response
}

fn reject_ip_rate_limited() -> Response {
    tracing::warn!(scope = "ip", retry_after = 1, "rate limit");
    busbar_resilience::observ::default_metrics().inc_rate_limit_reject("ip", "");
    let mut response = json_error(
        StatusCode::TOO_MANY_REQUESTS,
        "Rate limit exceeded for this client address. Retry after 1s.",
    );
    set(response.headers_mut(), "retry-after", "1");
    set(response.headers_mut(), "x-ratelimit-remaining", "0");
    response
}

/// Estimated prompt size, leaving the body readable for the handler. A body whose declared length
/// is over the scan limit is estimated from the length alone and not read.
async fn prompt_tokens_for_request(request: &mut Request<Body>) -> Result<i64, Response> {
    let declared = request
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<usize>().ok());
    if declared.is_some_and(|length| length > MAX_TOKEN_SCAN_BODY) {
        return Ok(declared.map_or(0, |length| (length / 4) as i64 + 1));
    }
    let body = std::mem::take(request.body_mut());
    let bytes = to_bytes(body, MAX_TOKEN_SCAN_BODY).await.map_err(|_| {
        json_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "request body too large to rate limit",
        )
    })?;
    let tokens = estimate_prompt_tokens(&bytes);
    *request.body_mut() = Body::from(bytes);
    Ok(tokens)
}

/// Releases a concurrency slot when dropped: the handler finishing, the client going away, or the
/// response body ending.
struct Slot {
    limiter: Arc<RateLimiter>,
    key: String,
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.limiter.release_concurrency(&self.key);
    }
}

/// The key's concurrency slot, in the request's extensions. A handler whose work outlives the
/// response body (an upgraded socket) keeps a clone for as long as it runs.
#[derive(Clone)]
pub struct KeySlot {
    _slot: Arc<Slot>,
}

/// Admission control for authenticated API keys. Requests without a resolved key pass untouched.
pub async fn require_rate_limit(
    State(state): State<RateLimitState>,
    mut request: Request<Body>,
    next: Next,
) -> Response {
    let Some(key) = request
        .extensions()
        .get::<AuthenticatedApiKey>()
        .map(|key| key.0.clone())
    else {
        return next.run(request).await;
    };
    let limiter = &state.limiter;
    let plans = limiter.plan_source();
    let limits = limits_for(&key, state.defaults.as_ref(), plans.as_deref());

    if let Some(response) = quota_check(&key, &limits, state.usage.as_ref()).await {
        return response;
    }
    let budget_status = match budget_check(limiter, &key, &limits).await {
        BudgetOutcome::Refused(response) => return response,
        BudgetOutcome::Approaching => true,
        BudgetOutcome::Clear => false,
    };

    let mut pending_tpm = 0;
    if limits.tpm > 0 {
        pending_tpm = match prompt_tokens_for_request(&mut request).await {
            Ok(tokens) => tokens,
            Err(response) => return response,
        };
        if let Err((retry_after, scope)) = limiter.check_tpm_only(&key.id, limits.tpm, pending_tpm)
        {
            return reject_rate_limited(&key.id, &limits, retry_after, scope);
        }
    }

    let ip_limits: IpLimits = limiter.ip_limits();
    if ip_limits.armed() {
        let ip = login_client_ip(&request);
        if !limiter.acquire_ip(&ip, &ip_limits, Duration::ZERO).await.1 {
            return reject_ip_rate_limited();
        }
    }

    let (waited, admitted) = limiter
        .acquire_with_windows(
            &key.id,
            limits.rpm,
            limits.rph,
            limits.rpd,
            limits.concurrency,
            limits.queue_timeout,
            std::future::pending(),
        )
        .await;
    if waited > Duration::ZERO {
        busbar_resilience::observ::default_metrics().observe_rate_limit_queue_wait(waited.as_secs_f64());
    }
    if !admitted {
        if pending_tpm > 0 {
            limiter.refund_tpm(&key.id, limits.tpm, pending_tpm);
        }
        return reject_rate_limited(
            &key.id,
            &limits,
            limiter
                .refused_retry_after(&key.id, &limits)
                .unwrap_or_else(|| queue_retry_after(&limits)),
            queue_scope(&limits),
        );
    }
    let slot = (limits.concurrency > 0).then(|| KeySlot {
        _slot: Arc::new(Slot {
            limiter: Arc::clone(limiter),
            key: key.id.clone(),
        }),
    });
    if let Some(slot) = &slot {
        request.extensions_mut().insert(slot.clone());
    }

    let remaining = limiter.remaining_quota(&key.id, &limits);
    if limits.tpm > 0 {
        request.extensions_mut().insert(ReservedTokens(pending_tpm));
    }
    let mut response = next.run(request).await;
    write_remaining_headers(response.headers_mut(), &remaining);
    if budget_status {
        set(response.headers_mut(), "x-budget-status", "approaching");
    }
    match slot {
        // The slot stays held while the body streams.
        Some(slot) => response.map(|body| {
            Body::new(body.map_frame(move |frame| {
                let _held = &slot;
                frame
            }))
        }),
        None => response,
    }
}
