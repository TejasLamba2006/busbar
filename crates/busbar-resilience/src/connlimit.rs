//! Per-connection concurrency limit, retry backoff and circuit breaker.

use crate::clock::{Clock, SystemClock};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::Semaphore;

/// Connection concurrency limit refusal.
#[derive(Debug, thiserror::Error)]
#[error("connection concurrency limit reached")]
pub struct ConnLimitError;
/// Default maximum in-flight requests per connection.
pub const DEFAULT_CONCURRENCY: usize = 3;
/// Consecutive failures before breaker opens.
pub const DEFAULT_FAILURE_THRESHOLD: u32 = 3;
/// Breaker open interval.
pub const DEFAULT_COOLDOWN: Duration = Duration::from_secs(30);
/// First exponential backoff.
pub const DEFAULT_BASE_BACKOFF: Duration = Duration::from_secs(2);
/// Maximum exponential backoff.
pub const DEFAULT_MAX_BACKOFF: Duration = Duration::from_secs(60);
/// Cap on tracked connections so client-supplied IDs cannot grow the registry unbounded.
const MAX_CONNS: usize = 10_000;

/// Reports a permanent 403 `TOS_VIOLATION`, which bypasses backoff and the breaker.
pub fn is_tos_violation(status: u16, body: &[u8]) -> bool {
    status == 403
        && String::from_utf8_lossy(body)
            .to_ascii_lowercase()
            .contains("tos_violation")
}

struct Entry {
    semaphore: Arc<Semaphore>,
    failures: u32,
    backoff_until: Option<Instant>,
    opened: Option<Instant>,
    half_open: bool,
    probe_at: Option<Instant>,
    last: Instant,
}

/// Per-connection limiter with injectable clock.
pub struct Limiter {
    entries: Mutex<HashMap<String, Entry>>,
    concurrency: usize,
    threshold: u32,
    cooldown: Duration,
    base: Duration,
    max: Duration,
    clock: Arc<dyn Clock>,
}

impl Limiter {
    /// Creates limiter with default system clock.
    pub fn new(concurrency: usize, threshold: u32) -> Self {
        Self::with_clock(concurrency, threshold, Arc::new(SystemClock))
    }

    /// Creates limiter with an injectable monotonic clock.
    pub fn with_clock(concurrency: usize, threshold: u32, clock: Arc<dyn Clock>) -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
            concurrency: if concurrency == 0 {
                DEFAULT_CONCURRENCY
            } else {
                concurrency
            },
            threshold: if threshold == 0 {
                DEFAULT_FAILURE_THRESHOLD
            } else {
                threshold
            },
            cooldown: DEFAULT_COOLDOWN,
            base: DEFAULT_BASE_BACKOFF,
            max: DEFAULT_MAX_BACKOFF,
            clock,
        }
    }

    fn get<'a>(
        &self,
        entries: &'a mut HashMap<String, Entry>,
        id: &str,
        now: Instant,
    ) -> &'a mut Entry {
        if entries.len() >= MAX_CONNS && !entries.contains_key(id) {
            let oldest = entries
                .iter()
                .min_by_key(|(_, entry)| entry.last)
                .map(|(key, _)| key.clone());
            if let Some(key) = oldest {
                entries.remove(&key);
            }
        }
        entries.entry(id.to_owned()).or_insert_with(|| Entry {
            semaphore: Arc::new(Semaphore::new(self.concurrency)),
            failures: 0,
            backoff_until: None,
            opened: None,
            half_open: false,
            probe_at: None,
            last: now,
        })
    }

    /// Reports backoff duration and whether an attempt may proceed.
    pub fn allow(&self, id: &str) -> (Duration, bool) {
        let now = self.clock.now();
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let entry = self.get(&mut entries, id, now);
        entry.last = now;

        if let Some(opened) = entry.opened {
            let elapsed = now.saturating_duration_since(opened);
            if elapsed < self.cooldown {
                return (self.cooldown - elapsed, false);
            }
            entry.opened = None;
            entry.half_open = true;
            entry.probe_at = Some(now);
            return (Duration::ZERO, true);
        }

        if entry.half_open {
            if entry
                .probe_at
                .is_some_and(|at| now.saturating_duration_since(at) > self.cooldown)
            {
                entry.half_open = false;
                entry.opened = Some(now);
                return (self.cooldown, false);
            }
            return (Duration::ZERO, false);
        }

        if let Some(until) = entry.backoff_until
            && now < until
        {
            return (until.saturating_duration_since(now), true);
        }
        (Duration::ZERO, true)
    }

    /// Reserves one in-flight permit without waiting.
    pub fn acquire(&self, id: &str) -> Result<Permit, ConnLimitError> {
        let now = self.clock.now();
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let entry = self.get(&mut entries, id, now);
        entry.last = now;
        entry
            .semaphore
            .clone()
            .try_acquire_owned()
            .map(|permit| Permit { _permit: permit })
            .map_err(|_| ConnLimitError)
    }

    /// Records success, resetting backoff and breaker.
    pub fn record_success(&self, id: &str) {
        let now = self.clock.now();
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let entry = self.get(&mut entries, id, now);
        entry.failures = 0;
        entry.backoff_until = None;
        entry.opened = None;
        entry.half_open = false;
        entry.probe_at = None;
        entry.last = now;
    }

    /// Records 403/429 failures except permanent terms violations.
    pub fn record_failure(&self, id: &str, status: u16, body: &[u8]) {
        if is_tos_violation(status, body) || (status != 403 && status != 429) {
            return;
        }
        let now = self.clock.now();
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let entry = self.get(&mut entries, id, now);
        entry.failures = entry.failures.saturating_add(1);
        // Up to 50% jitter so concurrent connections do not retry in lockstep.
        let delay = backoff_delay(entry.failures, self.base, self.max);
        let jitter_cap = u64::try_from(delay.as_nanos() / 2).unwrap_or(u64::MAX);
        let jitter = Duration::from_nanos(if jitter_cap == 0 {
            0
        } else {
            rand::random_range(0..jitter_cap)
        });
        entry.backoff_until = now.checked_add(delay + jitter);
        if entry.half_open || entry.failures >= self.threshold {
            entry.half_open = false;
            entry.opened = Some(now);
            entry.probe_at = None;
        }
        entry.last = now;
    }

    /// Base (pre-jitter) backoff after `failures` consecutive failures.
    pub fn backoff_delay(&self, failures: u32) -> Duration {
        backoff_delay(failures, self.base, self.max)
    }

    /// Evicts connection state.
    pub fn close(&self, id: &str) {
        self.entries
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(id);
    }

    /// Number of tracked connections.
    pub fn len(&self) -> usize {
        self.entries
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .len()
    }

    /// Whether no connections are tracked.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// RAII permit; dropping releases the concurrency slot.
pub struct Permit {
    _permit: tokio::sync::OwnedSemaphorePermit,
}
impl Permit {
    /// Explicitly releases permit.
    pub fn release(self) {
        drop(self)
    }
}

/// Exponential retry delay, capped before jitter.
pub fn backoff_delay(failures: u32, base: Duration, maximum: Duration) -> Duration {
    if failures == 0 {
        return Duration::ZERO;
    }
    base.saturating_mul(1u32.checked_shl((failures - 1).min(31)).unwrap_or(u32::MAX))
        .min(maximum)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

    struct FakeClock(Mutex<Instant>);
    impl FakeClock {
        fn advance(&self, by: Duration) {
            *self.0.lock().unwrap() += by;
        }
    }
    impl Clock for FakeClock {
        fn now(&self) -> Instant {
            *self.0.lock().unwrap()
        }
    }
    fn fake() -> Arc<FakeClock> {
        Arc::new(FakeClock(Mutex::new(Instant::now())))
    }
    impl Limiter {
        fn failures_of(&self, id: &str) -> u32 {
            self.entries
                .lock()
                .unwrap()
                .get(id)
                .map_or(0, |e| e.failures)
        }
        fn state_of(&self, id: &str) -> &'static str {
            match self.entries.lock().unwrap().get(id) {
                Some(e) if e.opened.is_some() => "open",
                Some(e) if e.half_open => "half_open",
                _ => "closed",
            }
        }
    }
    const FORBIDDEN_BODY: &[u8] = br#"{"error":{"code":403}}"#;
    const TOS_BODY: &[u8] = br#"{"error":{"code":"TOS_VIOLATION","message":"terms of service"}}"#;

    // go: internal/connlimit/connlimit_test.go::TestConnLimit_BoundsConcurrency
    #[test]
    fn conn_limit_bounds_concurrency() {
        let limiter = Arc::new(Limiter::new(2, 3));
        let running = Arc::new(AtomicU32::new(0));
        let peak = Arc::new(AtomicU32::new(0));
        let granted = Arc::new(AtomicUsize::new(0));
        let refused = Arc::new(AtomicUsize::new(0));
        let barrier = Arc::new(std::sync::Barrier::new(6));
        let handles: Vec<_> = (0..6)
            .map(|_| {
                let (limiter, running, peak, granted, refused, barrier) = (
                    limiter.clone(),
                    running.clone(),
                    peak.clone(),
                    granted.clone(),
                    refused.clone(),
                    barrier.clone(),
                );
                std::thread::spawn(move || {
                    barrier.wait();
                    match limiter.acquire("conn-bound") {
                        Err(_) => {
                            refused.fetch_add(1, Ordering::SeqCst);
                        }
                        Ok(permit) => {
                            granted.fetch_add(1, Ordering::SeqCst);
                            let now = running.fetch_add(1, Ordering::SeqCst) + 1;
                            peak.fetch_max(now, Ordering::SeqCst);
                            std::thread::sleep(Duration::from_millis(50));
                            running.fetch_sub(1, Ordering::SeqCst);
                            permit.release();
                        }
                    }
                })
            })
            .collect();
        for handle in handles {
            handle.join().unwrap();
        }
        assert!(peak.load(Ordering::SeqCst) <= 2);
        assert_eq!(granted.load(Ordering::SeqCst), 2);
        assert_eq!(refused.load(Ordering::SeqCst), 4);
    }

    // go: internal/connlimit/connlimit_test.go::TestConnLimit_ExtraRequestGetsLabelledError
    #[test]
    fn conn_limit_extra_request_gets_labelled_error() {
        let limiter = Limiter::new(1, 3);
        let _held = limiter.acquire("conn-labelled").expect("first acquire");
        let error = limiter
            .acquire("conn-labelled")
            .err()
            .expect("second acquire refused");
        assert!(!error.to_string().is_empty());
    }

    // go: internal/connlimit/connlimit_test.go::TestBackoff_ProgressiveDelay
    #[test]
    fn backoff_progressive_delay() {
        let limiter = Limiter::new(1, 3);
        for _ in 0..3 {
            limiter.record_failure(
                "conn-backoff",
                403,
                br#"{"error":{"code":403,"message":"rate limited"}}"#,
            );
        }
        assert_eq!(limiter.backoff_delay(1), Duration::from_secs(2));
        assert_eq!(limiter.backoff_delay(2), Duration::from_secs(4));
        assert_eq!(limiter.backoff_delay(3), Duration::from_secs(8));
        assert!(limiter.backoff_delay(3) < limiter.backoff_delay(20));
        let (wait, allowed) = limiter.allow("conn-backoff");
        assert!(!allowed);
        assert!(wait >= limiter.backoff_delay(3));
    }

    // go: internal/connlimit/connlimit_test.go::TestBackoff_ResetsOnSuccess
    #[test]
    fn backoff_resets_on_success() {
        let limiter = Limiter::new(1, 3);
        limiter.record_failure("conn-reset", 403, FORBIDDEN_BODY);
        limiter.record_failure("conn-reset", 403, FORBIDDEN_BODY);
        assert!(limiter.allow("conn-reset").0 > Duration::ZERO);
        limiter.record_success("conn-reset");
        assert_eq!(limiter.allow("conn-reset"), (Duration::ZERO, true));
    }

    // go: internal/connlimit/connlimit_test.go::TestTOSViolationBypassesBackoffAndBreaker
    #[test]
    fn tos_violation_bypasses_backoff_and_breaker() {
        let limiter = Limiter::new(1, 3);
        assert!(!is_tos_violation(429, TOS_BODY));
        assert!(!is_tos_violation(403, br#"{"error":{"code":"other"}}"#));
        assert!(is_tos_violation(403, TOS_BODY));
        for _ in 0..5 {
            limiter.record_failure("conn-tos", 403, TOS_BODY);
        }
        assert_eq!(limiter.allow("conn-tos").0, Duration::ZERO);
        assert!(limiter.allow("conn-tos").1);
        assert_eq!(limiter.failures_of("conn-tos"), 0);
    }

    // go: internal/connlimit/connlimit_test.go::TestCircuitBreaker_OpenThenSingleProbe
    #[test]
    fn circuit_breaker_open_then_single_probe() {
        let clock = fake();
        let limiter = Limiter::with_clock(1, 3, clock.clone());
        for _ in 0..3 {
            limiter.record_failure("conn-breaker", 403, FORBIDDEN_BODY);
        }
        assert_eq!(limiter.state_of("conn-breaker"), "open");
        let (wait, allowed) = limiter.allow("conn-breaker");
        assert!(!allowed && wait > Duration::ZERO);
        clock.advance(DEFAULT_COOLDOWN);
        assert_eq!(limiter.allow("conn-breaker"), (Duration::ZERO, true));
        assert_eq!(limiter.state_of("conn-breaker"), "half_open");
        assert!(!limiter.allow("conn-breaker").1);
        limiter.record_success("conn-breaker");
        assert_eq!(limiter.state_of("conn-breaker"), "closed");
        assert_eq!(limiter.allow("conn-breaker"), (Duration::ZERO, true));
    }

    // go: internal/connlimit/connlimit_test.go::TestCircuitBreaker_FailedProbeReopens
    #[test]
    fn circuit_breaker_failed_probe_reopens() {
        let clock = fake();
        let limiter = Limiter::with_clock(1, 3, clock.clone());
        for _ in 0..3 {
            limiter.record_failure("conn-reopen", 403, FORBIDDEN_BODY);
        }
        clock.advance(DEFAULT_COOLDOWN);
        assert!(limiter.allow("conn-reopen").1);
        limiter.record_failure("conn-reopen", 403, FORBIDDEN_BODY);
        assert_eq!(limiter.state_of("conn-reopen"), "open");
    }

    // go: internal/connlimit/connlimit_test.go::TestCloseEvictsConnectionState
    #[test]
    fn close_evicts_connection_state() {
        let limiter = Limiter::new(1, 3);
        limiter.record_failure("conn-evict", 403, FORBIDDEN_BODY);
        assert_eq!(limiter.len(), 1);
        limiter.close("conn-evict");
        assert_eq!(limiter.len(), 0);
    }

    // Registry stays bounded under many distinct IDs and Close evicts state.
    #[test]
    fn registry_is_capped() {
        let limiter = Limiter::new(3, 3);
        for i in 0..MAX_CONNS + 5 {
            limiter.record_failure(&format!("c{i}"), 403, FORBIDDEN_BODY);
        }
        assert_eq!(limiter.len(), MAX_CONNS);
        limiter.close("c10000");
        assert_eq!(limiter.len(), MAX_CONNS - 1);
    }
}
