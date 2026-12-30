//! Admission: stamp windows, concurrency slots and the FIFO wait queue.

use super::{DEFAULT_MAX_QUEUE_DEPTH, Inner, Limits, RateLimiter, Span, spans_for};
use std::{
    future::{Future, poll_fn},
    pin::pin,
    sync::Arc,
    task::Poll,
    time::{Duration, Instant},
};

impl RateLimiter {
    /// Admits one request against RPM, concurrency and TPM; refused with `(retry_after_s, scope)`.
    pub fn check(
        &self,
        key: &str,
        rpm: i64,
        tpm: i64,
        concurrency: i64,
        prompt_tokens: i64,
    ) -> Result<(), (i64, &'static str)> {
        self.check_with_windows(key, rpm, 0, 0, tpm, concurrency, prompt_tokens)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn check_with_windows(
        &self,
        key: &str,
        rpm: i64,
        rph: i64,
        rpd: i64,
        tpm: i64,
        concurrency: i64,
        prompt_tokens: i64,
    ) -> Result<(), (i64, &'static str)> {
        let spans = spans_for(rpm, rph, rpd, self.window);
        if !self.try_admit_spans(key, &spans, concurrency) {
            if concurrency > 0 && self.concurrency_full(key, concurrency) {
                return Err((1, "concurrency"));
            }
            let axis = self.blocked_axis(key, &spans);
            return Err((self.window_retry_after(key, &spans, axis), axis));
        }
        if tpm > 0 && !self.check_tpm(key, tpm, prompt_tokens, Instant::now()) {
            return Err((self.tpm_retry_after(key, tpm, prompt_tokens), "tpm"));
        }
        Ok(())
    }

    /// Seconds until a request refused over a window can pass; `None` when a held slot refused it.
    pub(crate) fn refused_retry_after(&self, key: &str, limits: &Limits) -> Option<i64> {
        if limits.concurrency > 0 && self.concurrency_full(key, limits.concurrency) {
            return None;
        }
        let spans = spans_for(limits.rpm, limits.rph, limits.rpd, self.window);
        let axis = self.lock().first_blocked_axis(key, &spans, Instant::now())?;
        Some(self.window_retry_after(key, &spans, axis))
    }

    fn blocked_axis(&self, key: &str, spans: &[Span]) -> &'static str {
        self.lock()
            .first_blocked_axis(key, spans, Instant::now())
            .unwrap_or("rpm")
    }

    fn concurrency_full(&self, key: &str, limit: i64) -> bool {
        self.lock()
            .active
            .get(key)
            .is_some_and(|held| *held >= limit)
    }

    /// Returns a concurrency slot and wakes the next parked waiter.
    pub fn release_concurrency(&self, key: &str) {
        let mut inner = self.lock();
        if let Some(held) = inner.active.get_mut(key) {
            *held = (*held - 1).max(0);
        }
        self.pump(&mut inner, key);
    }

    /// Takes a slot or parks in the key's FIFO queue for up to `timeout`.
    pub async fn acquire(
        &self,
        key: &str,
        rpm: i64,
        concurrency: i64,
        timeout: Duration,
    ) -> (Duration, bool) {
        self.acquire_with_windows(key, rpm, 0, 0, concurrency, timeout, std::future::pending())
            .await
    }

    /// Like [`Self::acquire`] with all three request windows; `cancelled` resolving gives up the
    /// wait (dropping the future does the same).
    #[allow(clippy::too_many_arguments)]
    pub async fn acquire_with_windows(
        &self,
        key: &str,
        rpm: i64,
        rph: i64,
        rpd: i64,
        concurrency: i64,
        timeout: Duration,
        cancelled: impl Future<Output = ()>,
    ) -> (Duration, bool) {
        let spans = spans_for(rpm, rph, rpd, self.window);
        self.acquire_scoped(key, spans, concurrency, timeout, cancelled)
            .await
    }

    pub(crate) async fn acquire_scoped(
        &self,
        key: &str,
        spans: Vec<Span>,
        concurrency: i64,
        timeout: Duration,
        cancelled: impl Future<Output = ()>,
    ) -> (Duration, bool) {
        let start = Instant::now();
        if self.try_admit_spans(key, &spans, concurrency) {
            return (Duration::ZERO, true);
        }
        if timeout.is_zero() {
            return (Duration::ZERO, false);
        }
        let mut cancelled = pin!(cancelled);
        if poll_fn(|cx| Poll::Ready(cancelled.as_mut().poll(cx).is_ready())).await {
            return (Duration::ZERO, false);
        }
        let deadline = start + timeout;
        let (id, grant) = {
            let mut inner = self.lock();
            let depth = if inner.max_queue_depth == 0 {
                DEFAULT_MAX_QUEUE_DEPTH
            } else {
                inner.max_queue_depth
            };
            if inner
                .queues
                .get(key)
                .is_some_and(|queue| queue.waiters.len() >= depth)
            {
                return (start.elapsed(), false);
            }
            let (waiter, grant) = Self::new_waiter(&mut inner, spans.into(), concurrency);
            let id = waiter.id;
            inner
                .queues
                .entry(key.to_owned())
                .or_default()
                .waiters
                .push_back(waiter);
            self.pump(&mut inner, key);
            (id, grant)
        };
        let mut wait = WaitGuard {
            limiter: self,
            key,
            id,
            concurrency,
            armed: true,
        };
        tokio::select! {
            granted = grant => {
                if granted.is_ok() {
                    wait.armed = false;
                    return (start.elapsed(), true);
                }
            }
            () = tokio::time::sleep_until(deadline.into()) => {}
            () = cancelled.as_mut() => {}
        }
        drop(wait);
        (start.elapsed(), false)
    }

    pub(crate) fn try_admit_spans(&self, key: &str, spans: &[Span], concurrency: i64) -> bool {
        self.lock()
            .try_admit(key, spans, concurrency, Instant::now())
    }

    /// Admits parked waiters head-first for as long as the head fits; the head blocks the rest.
    pub(crate) fn pump(&self, inner: &mut Inner, key: &str) {
        if !inner.queues.contains_key(key) {
            return;
        }
        while let Some(head) = inner
            .queues
            .get(key)
            .and_then(|queue| queue.waiters.front())
        {
            let (spans, concurrency) = (Arc::clone(&head.spans), head.concurrency);
            let now = Instant::now();
            if !inner.try_admit(key, &spans, concurrency, now) {
                if let Some(wake) = inner.blocked_window_wake(key, &spans, now) {
                    self.schedule_wake(inner, key, wake);
                }
                return;
            }
            let waiter = inner
                .queues
                .get_mut(key)
                .and_then(|queue| queue.waiters.pop_front());
            if let Some(grant) = waiter.and_then(|mut waiter| waiter.grant.take()) {
                let _ = grant.send(());
            }
        }
        inner.queues.remove(key);
    }

    /// One timer per key: the window frees a slot later without anything else calling in.
    fn schedule_wake(&self, inner: &mut Inner, key: &str, wake: Duration) {
        if inner.window_timers.contains_key(key) {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let (weak, owned) = (self.weak.clone(), key.to_owned());
        let task = runtime.spawn(async move {
            tokio::time::sleep(wake).await;
            if let Some(limiter) = weak.upgrade() {
                let mut inner = limiter.lock();
                inner.window_timers.remove(&owned);
                limiter.pump(&mut inner, &owned);
            }
        });
        inner
            .window_timers
            .insert(key.to_owned(), task.abort_handle());
    }
}

/// Leaves the queue when the wait ends without a grant: timeout, cancellation or a dropped future.
struct WaitGuard<'a> {
    limiter: &'a RateLimiter,
    key: &'a str,
    id: u64,
    concurrency: i64,
    armed: bool,
}

impl Drop for WaitGuard<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let mut inner = self.limiter.lock();
        let parked = inner.queues.get_mut(self.key).and_then(|queue| {
            let position = queue
                .waiters
                .iter()
                .position(|waiter| waiter.id == self.id)?;
            queue.waiters.remove(position)
        });
        // Gone from the queue means a grant raced the give-up: hand the slot back.
        if parked.is_none()
            && self.concurrency > 0
            && let Some(held) = inner.active.get_mut(self.key)
        {
            *held = (*held - 1).max(0);
        }
        self.limiter.pump(&mut inner, self.key);
    }
}
