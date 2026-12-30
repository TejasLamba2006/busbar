//! Port of `internal/proxy/retry.go`: how many extra attempts a temporarily unavailable upstream
//! gets and how long to wait between them (upstream's `DEFAULT_RETRY_CONFIG`).
//!
//! 429 is deliberately absent: a throttled credential is handed to the next account instead of
//! being retried against the same window, so a 429 belongs to the account-fallback path.

use std::{
    future::Future,
    time::{Duration, Instant},
};

/// Extra attempts and the wait between them for one retryable status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TransientRetry {
    pub attempts: u32,
    pub delay: Duration,
}

/// `502: 3 attempts @3s   503: 3 attempts @2s   504: 2 attempts @3s`.
pub(crate) fn transient_policy(status: u16) -> Option<TransientRetry> {
    let (attempts, seconds) = match status {
        502 => (3, 3),
        503 => (3, 2),
        504 => (2, 3),
        _ => return None,
    };
    Some(TransientRetry {
        attempts,
        delay: Duration::from_secs(seconds),
    })
}

/// The per-provider policy an operator configured. The default IS the built-in policy: every field
/// unset inherits what [`transient_policy`] defines for the status.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct RetryPolicyOverride {
    /// Extra attempts per retryable status.
    pub attempts: u32,
    /// Base wait between attempts.
    pub delay: Duration,
    /// Per-attempt multiplier (>1 = exponential).
    pub backoff: f64,
    /// 0..=1 random spread around the computed wait.
    pub jitter: f64,
}

tokio::task_local! {
    static RETRY_POLICY: RetryPolicyOverride;
    static SEAT_BUDGET_MS: u64;
}

/// Runs `future` with a provider's configured retry policy in scope.
// Not an `async fn`: that would hold `future` twice, as its argument and inside the scope.
pub fn with_retry_policy<F: Future>(policy: RetryPolicyOverride, future: F) -> impl Future<Output = F::Output> {
    RETRY_POLICY.scope(policy, future)
}

/// Runs `future` with a seat attempt budget (milliseconds) in scope.
pub fn with_seat_budget<F: Future>(ms: u64, future: F) -> impl Future<Output = F::Output> {
    SEAT_BUDGET_MS.scope(ms, future)
}

pub(crate) fn resolve_retry_policy() -> RetryPolicyOverride {
    RETRY_POLICY.try_with(|policy| *policy).unwrap_or_default()
}

/// Scoped budget, else `SEAT_ATTEMPT_BUDGET_MS` / `NINEROUTER_SEAT_ATTEMPT_BUDGET_MS`; 0 = none.
pub(crate) fn resolve_seat_budget() -> u64 {
    if let Ok(ms) = SEAT_BUDGET_MS.try_with(|ms| *ms)
        && ms > 0
    {
        return ms;
    }
    [
        "SEAT_ATTEMPT_BUDGET_MS",
        "NINEROUTER_SEAT_ATTEMPT_BUDGET_MS",
    ]
    .into_iter()
    .filter_map(|name| std::env::var(name).ok())
    .find_map(|raw| raw.parse::<u64>().ok().filter(|ms| *ms > 0))
    .unwrap_or(0)
}

/// Scales one wait by the configured backoff and jitter. Backoff <= 1 keeps the delay fixed, and
/// jitter 0 keeps the wait exactly the configured delay. Jitter draws uniformly from
/// `[(1-j)*wait, (1+j)*wait]` and never turns a wait negative.
pub(crate) fn retry_wait(base: Duration, attempt: u32, policy: &RetryPolicyOverride) -> Duration {
    let mut wait = base.as_secs_f64();
    if policy.backoff > 1.0 {
        wait *= policy.backoff.powi(attempt as i32 - 1);
    }
    if policy.jitter > 0.0 {
        let jitter = policy.jitter.min(1.0);
        wait *= 1.0 - jitter + 2.0 * jitter * rand::random::<f64>();
    }
    Duration::from_secs_f64(wait.max(0.0))
}

/// Repeats a failed transient attempt per [`transient_policy`], bounded by the per-seat attempt
/// budget. `status_of` names the status of an attempt that failed with one (`None` = not an
/// upstream failure, return it as is). Dropping the future abandons the backoff, so a client that
/// went away never keeps the upstream answering for a turn nobody reads.
pub(crate) async fn retry_transient_upstream<T, F, Fut>(
    status_of: impl Fn(&T) -> Option<u16>,
    mut send: F,
) -> T
where
    F: FnMut() -> Fut,
    Fut: Future<Output = T>,
{
    let seat_budget_ms = resolve_seat_budget();
    let started = Instant::now();
    let mut result = send().await;
    let Some(first) = status_of(&result) else {
        return result;
    };

    let policy = resolve_retry_policy();
    let mut retryable = transient_policy(first);
    let defaults = retryable.unwrap_or(TransientRetry {
        attempts: 0,
        delay: Duration::ZERO,
    });
    // The configured policy replaces one dimension at a time.
    let attempts = if policy.attempts > 0 {
        policy.attempts
    } else {
        defaults.attempts
    };
    let base_delay = if policy.delay > Duration::ZERO {
        policy.delay
    } else {
        defaults.delay
    };
    let mut attempt = 1;
    while retryable.is_some() && attempt <= attempts {
        let wait = retry_wait(base_delay, attempt, &policy);
        if seat_budget_ms > 0
            && started.elapsed().as_millis() as u64 + wait.as_millis() as u64 > seat_budget_ms
        {
            tracing::debug!(
                elapsed_ms = started.elapsed().as_millis() as u64,
                budget_ms = seat_budget_ms,
                "seat attempt budget exceeded, skipping retry"
            );
            return result;
        }
        tokio::time::sleep(wait).await;
        tracing::debug!(
            attempt,
            max = attempts,
            delay_ms = wait.as_millis() as u64,
            "transient upstream failure, retrying"
        );
        result = send().await;
        let Some(status) = status_of(&result) else {
            return result;
        };
        retryable = transient_policy(status);
        attempt += 1;
    }
    result
}
