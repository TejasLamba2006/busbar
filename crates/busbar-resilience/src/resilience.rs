//! Provider circuit breaker and account concurrency limiter.

use crate::clock::{Clock, SystemClock};
use serde::Serialize;
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// Circuit state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum State {
    #[serde(rename = "CLOSED")]
    Closed,
    #[serde(rename = "DEGRADED")]
    Degraded,
    #[serde(rename = "OPEN")]
    Open,
    #[serde(rename = "HALF_OPEN")]
    HalfOpen,
}
/// Provider breaker settings.
#[derive(Debug, Clone, Copy)]
pub struct Options {
    pub failure_threshold: u32,
    pub reset_timeout: Duration,
    pub half_open_requests: u32,
    pub max_backoff_multiplier: u32,
    pub backoff_escalation_count: u32,
}
impl Default for Options {
    fn default() -> Self {
        Self {
            failure_threshold: 5,
            reset_timeout: Duration::from_secs(30),
            half_open_requests: 1,
            max_backoff_multiplier: 16,
            backoff_escalation_count: 3,
        }
    }
}
impl Options {
    fn effective(self) -> Self {
        let d = Self::default();
        Self {
            failure_threshold: if self.failure_threshold == 0 {
                d.failure_threshold
            } else {
                self.failure_threshold
            },
            reset_timeout: if self.reset_timeout.is_zero() {
                d.reset_timeout
            } else {
                self.reset_timeout
            },
            half_open_requests: if self.half_open_requests == 0 {
                d.half_open_requests
            } else {
                self.half_open_requests
            },
            max_backoff_multiplier: if self.max_backoff_multiplier == 0 {
                d.max_backoff_multiplier
            } else {
                self.max_backoff_multiplier
            },
            backoff_escalation_count: if self.backoff_escalation_count == 0 {
                d.backoff_escalation_count
            } else {
                self.backoff_escalation_count
            },
        }
    }
}
/// Provider statuses charged to breaker.
pub fn is_provider_failure_status(status: u16) -> bool {
    matches!(status, 408 | 500 | 502 | 503 | 504 | 520 | 524)
}
struct Inner {
    state: State,
    failures: u32,
    successes: u32,
    opened: Option<Instant>,
    cycles: u32,
    probes_left: u32,
    probe_at: Option<Instant>,
}
/// Provider circuit breaker.
pub struct Breaker {
    pub name: String,
    options: Options,
    clock: Arc<dyn Clock>,
    inner: Mutex<Inner>,
}
impl Breaker {
    /// Creates provider breaker with injectable monotonic clock.
    pub fn new(name: impl Into<String>, options: Options, clock: Arc<dyn Clock>) -> Self {
        Self {
            name: name.into(),
            options: options.effective(),
            clock,
            inner: Mutex::new(Inner {
                state: State::Closed,
                failures: 0,
                successes: 0,
                opened: None,
                cycles: 0,
                probes_left: 0,
                probe_at: None,
            }),
        }
    }
    /// Creates breaker with system clock.
    pub fn system(name: impl Into<String>, options: Options) -> Self {
        Self::new(name, options, Arc::new(SystemClock))
    }
    fn timeout(&self, s: &Inner) -> Duration {
        let steps = (s.cycles / self.options.backoff_escalation_count).min(31);
        let mult = 1u32
            .checked_shl(steps)
            .unwrap_or(u32::MAX)
            .min(self.options.max_backoff_multiplier);
        self.options.reset_timeout.saturating_mul(mult)
    }
    /// Current state.
    pub fn state(&self) -> State {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).state
    }
    /// Whether request may proceed; elapsed open timeout admits limited probes.
    pub fn allow(&self) -> bool {
        let now = self.clock.now();
        let mut s = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match s.state {
            State::Closed | State::Degraded => true,
            State::Open => {
                if s.opened
                    .is_some_and(|at| now.saturating_duration_since(at) >= self.timeout(&s))
                {
                    s.state = State::HalfOpen;
                    s.probes_left = self.options.half_open_requests;
                    s.probe_at = Some(now);
                    s.probes_left -= 1;
                    true
                } else {
                    false
                }
            }
            State::HalfOpen => {
                if s.probes_left > 0 {
                    s.probes_left -= 1;
                    true
                } else if s
                    .probe_at
                    .is_some_and(|at| now.saturating_duration_since(at) >= self.timeout(&s))
                {
                    s.cycles += 1;
                    s.state = State::Open;
                    s.opened = Some(now);
                    false
                } else {
                    false
                }
            }
        }
    }
    /// Records success and closes a half-open breaker or sufficiently recovered degraded breaker.
    pub fn record_success(&self) {
        let mut s = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        s.successes += 1;
        if s.state == State::HalfOpen
            || (s.state == State::Degraded && s.successes >= self.options.failure_threshold)
        {
            s.state = State::Closed;
            s.failures = 0;
            s.successes = 0;
            s.cycles = 0;
            s.opened = None;
            s.probe_at = None
        }
    }
    /// Records provider-level failure.
    pub fn record_failure(&self) {
        let now = self.clock.now();
        let mut s = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        s.failures += 1;
        match s.state {
            State::HalfOpen => {
                s.cycles += 1;
                s.state = State::Open;
                s.opened = Some(now);
                s.probes_left = 0;
                return;
            }
            State::Open => return,
            _ => (),
        }
        if s.failures >= self.options.failure_threshold {
            s.state = State::Open;
            s.opened = Some(now);
            s.probes_left = 0
        } else if s.failures >= ((self.options.failure_threshold * 3 / 5).max(1))
            && s.state == State::Closed
        {
            s.state = State::Degraded
        }
    }
    /// Retry hint while open.
    pub fn retry_after(&self) -> Duration {
        let s = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if s.state != State::Open {
            return Duration::ZERO;
        }
        s.opened.map_or(Duration::ZERO, |t| {
            self.timeout(&s)
                .saturating_sub(self.clock.now().saturating_duration_since(t))
        })
    }
    /// Forces breaker closed.
    pub fn reset(&self) {
        let mut s = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        *s = Inner {
            state: State::Closed,
            failures: 0,
            successes: 0,
            opened: None,
            cycles: 0,
            probes_left: 0,
            probe_at: None,
        }
    }
}
/// Account semaphore settings.
#[derive(Debug, Clone, Copy)]
pub struct SemaphoreOptions {
    pub max_concurrency: usize,
    pub timeout: Duration,
    pub max_queue_size: usize,
}
impl Default for SemaphoreOptions {
    fn default() -> Self {
        Self {
            max_concurrency: 3,
            timeout: Duration::from_secs(30),
            max_queue_size: 20,
        }
    }
}
struct Gate {
    semaphore: Arc<Semaphore>,
    queued: AtomicUsize,
    max_queue: usize,
    running: Arc<AtomicUsize>,
    blocked_until: Mutex<Option<Instant>>,
}
type GateMap = Mutex<HashMap<String, Arc<Gate>>>;
/// Provider breakers and account gates of one gateway instance. Each app owns its own registry,
/// so one gateway's failures (or a test's) never open another gateway's circuit.
#[derive(Default)]
pub struct Registry {
    breakers: Mutex<HashMap<String, Arc<Breaker>>>,
    gates: Arc<GateMap>,
}
/// Account-gate key, with direct egress normalized.
pub fn semaphore_key(provider: &str, account: &str, proxy: &str) -> String {
    format!(
        "{provider}:{account}:{}",
        if proxy.is_empty() { "direct" } else { proxy }
    )
}
/// A zero queue size takes the default, as in the Go limiter.
fn queue_limit(opts: SemaphoreOptions) -> usize {
    if opts.max_queue_size == 0 {
        SemaphoreOptions::default().max_queue_size
    } else {
        opts.max_queue_size
    }
}
/// Waitable connection permit.
pub struct Permit {
    _permit: Option<OwnedSemaphorePermit>,
    held: Option<Held>,
}
/// The gate a permit counts against, and the map to unregister it from when idle.
struct Held {
    key: String,
    gate: Arc<Gate>,
    gates: Arc<GateMap>,
}
impl Drop for Permit {
    fn drop(&mut self) {
        let Some(held) = &self.held else {
            return;
        };
        held.gate.running.fetch_sub(1, Ordering::AcqRel);
        cleanup_gate(&held.gates, &held.key, &held.gate);
    }
}
fn cleanup_gate(gates: &GateMap, key: &str, gate: &Arc<Gate>) {
    if gate.running.load(Ordering::Acquire) != 0
        || gate.queued.load(Ordering::Acquire) != 0
        || gate
            .blocked_until
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .is_some_and(|until| until > Instant::now())
    {
        return;
    }
    let mut gates = gates.lock().unwrap_or_else(|error| error.into_inner());
    if gates
        .get(key)
        .is_some_and(|registered| Arc::ptr_eq(registered, gate))
    {
        gates.remove(key);
    }
}
/// Queue-capacity or timeout error.
#[derive(Debug, thiserror::Error)]
#[error("semaphore capacity reached")]
pub struct SemaphoreCapacity;
/// One place in a gate's wait queue, released on every exit including cancellation.
struct QueueSlot<'a> {
    gate: &'a Arc<Gate>,
    gates: &'a GateMap,
    key: &'a str,
}
impl Drop for QueueSlot<'_> {
    fn drop(&mut self) {
        self.gate.queued.fetch_sub(1, Ordering::AcqRel);
        cleanup_gate(self.gates, self.key, self.gate);
    }
}
impl Registry {
    fn gate_for(&self, key: &str, opts: SemaphoreOptions) -> Arc<Gate> {
        let mut gates = self.gates.lock().unwrap_or_else(|e| e.into_inner());
        gates
            .entry(key.to_owned())
            .or_insert_with(|| {
                Arc::new(Gate {
                    semaphore: Arc::new(Semaphore::new(opts.max_concurrency)),
                    queued: AtomicUsize::new(0),
                    max_queue: queue_limit(opts),
                    running: Arc::new(AtomicUsize::new(0)),
                    blocked_until: Mutex::new(None),
                })
            })
            .clone()
    }
    fn held(&self, key: &str, gate: Arc<Gate>) -> Option<Held> {
        Some(Held {
            key: key.to_owned(),
            gate,
            gates: self.gates.clone(),
        })
    }
    /// Acquires a per-key permit, bounded by queue and timeout.
    pub async fn acquire(
        &self,
        key: &str,
        opts: SemaphoreOptions,
    ) -> Result<Permit, SemaphoreCapacity> {
        if opts.max_concurrency == 0 {
            return Ok(Permit {
                _permit: None,
                held: None,
            });
        }
        let g = self.gate_for(key, opts);
        // Fast path: a free slot and no active block never counts against the queue.
        let blocked = g
            .blocked_until
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some_and(|until| until > Instant::now());
        if !blocked && let Ok(permit) = g.semaphore.clone().try_acquire_owned() {
            g.running.fetch_add(1, Ordering::AcqRel);
            return Ok(Permit {
                _permit: Some(permit),
                held: self.held(key, g),
            });
        }
        let queued = g.queued.fetch_add(1, Ordering::AcqRel);
        // Dropping the future (the caller's cancellation) must leave the queue too.
        let slot = QueueSlot {
            gate: &g,
            gates: &self.gates,
            key,
        };
        if queued >= queue_limit(opts) {
            return Err(SemaphoreCapacity);
        }
        let result = tokio::time::timeout(
            if opts.timeout.is_zero() {
                SemaphoreOptions::default().timeout
            } else {
                opts.timeout
            },
            async {
                loop {
                    let blocked = *g.blocked_until.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(until) = blocked.filter(|until| *until > Instant::now()) {
                        tokio::time::sleep_until(tokio::time::Instant::from_std(until)).await;
                        continue;
                    }
                    break g.semaphore.clone().acquire_owned().await;
                }
            },
        )
        .await;
        drop(slot);
        result
            .ok()
            .and_then(Result::ok)
            .map(|permit| {
                g.running.fetch_add(1, Ordering::AcqRel);
                Permit {
                    _permit: Some(permit),
                    held: self.held(key, g.clone()),
                }
            })
            .ok_or_else(|| {
                cleanup_gate(&self.gates, key, &g);
                SemaphoreCapacity
            })
    }
    /// Holds a gate until the duration expires; concurrent blocks extend the deadline.
    pub fn block(&self, key: &str, duration: Duration) {
        if duration.is_zero() {
            return;
        }
        let g = self.gate_for(key, SemaphoreOptions::default());
        let until = Instant::now() + duration;
        let mut blocked = g.blocked_until.lock().unwrap_or_else(|e| e.into_inner());
        if blocked.is_none_or(|previous| previous < until) {
            *blocked = Some(until);
        }
    }
    /// Snapshot of every currently registered semaphore.
    pub fn semaphore_stats(&self) -> Vec<SemaphoreSnapshot> {
        let gates = self.gates.lock().unwrap_or_else(|e| e.into_inner());
        let mut out: Vec<_> = gates
            .iter()
            .map(|(key, gate)| {
                let blocked = *gate.blocked_until.lock().unwrap_or_else(|e| e.into_inner());
                SemaphoreSnapshot {
                    key: key.clone(),
                    running: gate.running.load(Ordering::Acquire),
                    queued: gate.queued.load(Ordering::Acquire),
                    max_concurrency: gate.semaphore.available_permits()
                        + gate.running.load(Ordering::Acquire),
                    blocked_until: blocked
                        .filter(|time| *time > Instant::now())
                        .map(|time| {
                            let remaining = time.saturating_duration_since(Instant::now());
                            (chrono::Utc::now() + remaining)
                                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
                        }),
                }
            })
            .collect();
        out.sort_by(|a, b| a.key.cmp(&b.key));
        out
    }
    /// Clears all semaphore gates.
    pub fn reset_semaphores(&self) {
        self.gates.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
    /// Returns the registry's breaker for provider and egress.
    pub fn breaker_for(&self, provider: &str, proxy_hash: &str, options: Options) -> Arc<Breaker> {
        let key = breaker_key(provider, proxy_hash);
        let mut breakers = self.breakers.lock().unwrap_or_else(|e| e.into_inner());
        breakers
            .entry(key.clone())
            .or_insert_with(|| Arc::new(Breaker::system(key, options)))
            .clone()
    }
    /// Direct-path breaker for a provider.
    pub fn breaker_for_provider(&self, provider: &str, options: Options) -> Arc<Breaker> {
        self.breaker_for(provider, "", options)
    }
    /// Returns sorted snapshots of registered breakers.
    pub fn all_breaker_statuses(&self) -> Vec<BreakerSnapshot> {
        let mut out: Vec<_> = self
            .breakers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .map(|breaker| breaker.status())
            .collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }
    /// Closes all breakers while retaining registry entries.
    pub fn reset_all_breakers(&self) {
        for breaker in self.breakers.lock().unwrap_or_else(|e| e.into_inner()).values() {
            breaker.reset();
        }
    }
}
/// Exponential backoff, capped by maximum.
pub fn backoff_delay(failures: u32, base: Duration, maximum: Duration) -> Duration {
    if failures == 0 {
        return Duration::ZERO;
    }
    let shift = (failures - 1).min(31);
    base.saturating_mul(1u32.checked_shl(shift).unwrap_or(u32::MAX))
        .min(maximum)
}

/// Provider and optional egress key; direct/no-pool names share bare provider key.
pub fn breaker_key(provider: &str, proxy_hash: &str) -> String {
    if proxy_hash.is_empty() || proxy_hash == "direct" {
        provider.to_owned()
    } else {
        format!("{provider}|{proxy_hash}")
    }
}
/// Controller decision without reserving account concurrency.
#[derive(Debug, Clone, Serialize)]
pub struct Decision {
    pub allowed: bool,
    #[serde(rename = "retryAfterMs")]
    pub retry_after_ms: u128,
    pub reason: Option<String>,
}
/// Coordinates provider circuit breaker and per-account semaphore.
pub struct Controller {
    pub breaker_options: Options,
    pub semaphore_options: SemaphoreOptions,
    /// This controller's breakers and gates; nothing is shared with other controllers.
    pub registry: Registry,
}
impl Controller {
    /// Builds controller with configured defaults.
    pub fn new(breaker_options: Options, semaphore_options: SemaphoreOptions) -> Self {
        Self {
            breaker_options,
            semaphore_options,
            registry: Registry::default(),
        }
    }
    /// Admission check; provider circuit is consulted before account capacity.
    pub fn admit(&self, provider: &str, account: &str, proxy: &str) -> Decision {
        let breaker = self
            .registry
            .breaker_for(provider, proxy, self.breaker_options);
        if !breaker.allow() {
            return Decision {
                allowed: false,
                retry_after_ms: breaker.retry_after().as_millis(),
                reason: Some("provider_breaker".into()),
            };
        }
        let key = semaphore_key(provider, account, proxy);
        let gates = self.registry.gates.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(gate) = gates.get(&key)
            && gate.semaphore.available_permits() == 0
            && gate.queued.load(Ordering::Acquire) >= gate.max_queue
        {
            return Decision {
                allowed: false,
                retry_after_ms: 0,
                reason: Some("semaphore_capacity".into()),
            };
        }
        Decision {
            allowed: true,
            retry_after_ms: 0,
            reason: None,
        }
    }
    /// Acquires account permit only after breaker allows.
    pub async fn reserve(
        &self,
        provider: &str,
        account: &str,
        proxy: &str,
    ) -> Result<Permit, SemaphoreCapacity> {
        if !self.admit(provider, account, proxy).allowed {
            return Err(SemaphoreCapacity);
        }
        self.registry
            .acquire(
                &semaphore_key(provider, account, proxy),
                self.semaphore_options,
            )
            .await
    }
    /// Records successful upstream response.
    pub fn report_success(&self, provider: &str, proxy: &str) {
        self.registry
            .breaker_for(provider, proxy, self.breaker_options)
            .record_success()
    }
    /// Charges breaker only for provider-level status or transport failure.
    pub fn report_failure(&self, provider: &str, proxy: &str, status: Option<u16>) {
        if status.is_none_or(is_provider_failure_status) {
            self.registry
                .breaker_for(provider, proxy, self.breaker_options)
                .record_failure()
        }
    }
    /// Blocks account gate after rate limiting.
    pub fn block_account(&self, provider: &str, account: &str, proxy: &str, duration: Duration) {
        self.registry
            .block(&semaphore_key(provider, account, proxy), duration)
    }
    /// Resets every breaker and account gate.
    pub fn reset(&self) {
        self.registry.reset_all_breakers();
        self.registry.reset_semaphores()
    }
}
/// Snapshot of every breaker state.
#[derive(Debug, Clone, Serialize)]
pub struct BreakerSnapshot {
    pub name: String,
    pub state: State,
    #[serde(rename = "failureCount")]
    pub failure_count: u32,
    #[serde(rename = "successCount")]
    pub success_count: u32,
    #[serde(rename = "retryAfterMs")]
    pub retry_after_ms: u128,
}
impl Breaker {
    /// Dashboard breaker state.
    pub fn status(&self) -> BreakerSnapshot {
        let s = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let retry = if s.state == State::Open {
            s.opened.map_or(Duration::ZERO, |at| {
                self.timeout(&s)
                    .saturating_sub(self.clock.now().saturating_duration_since(at))
            })
        } else {
            Duration::ZERO
        };
        BreakerSnapshot {
            name: self.name.clone(),
            state: s.state,
            failure_count: s.failures,
            success_count: s.successes,
            retry_after_ms: retry.as_millis(),
        }
    }
}
/// Keyed semaphore snapshot.
#[derive(Debug, Clone, Serialize)]
pub struct SemaphoreSnapshot {
    pub key: String,
    pub running: usize,
    pub queued: usize,
    #[serde(rename = "maxConcurrency")]
    pub max_concurrency: usize,
    #[serde(rename = "blockedUntil")]
    pub blocked_until: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;
    struct Fake(Instant, AtomicU64);
    impl Clock for Fake {
        fn now(&self) -> Instant {
            self.0 + Duration::from_secs(self.1.load(Ordering::Relaxed))
        }
    }
    #[test]
    fn provider_breaker_degrades_opens_and_probe_recovers() {
        let clock = Arc::new(Fake(Instant::now(), AtomicU64::new(0)));
        let b = Breaker::new(
            "p",
            Options {
                failure_threshold: 3,
                reset_timeout: Duration::from_secs(2),
                ..Options::default()
            },
            clock.clone(),
        );
        b.record_failure();
        b.record_failure();
        assert_eq!(b.state(), State::Degraded);
        b.record_failure();
        assert_eq!(b.state(), State::Open);
        assert!(!b.allow());
        clock.1.store(2, Ordering::Relaxed);
        assert!(b.allow());
        assert_eq!(b.state(), State::HalfOpen);
        b.record_success();
        assert_eq!(b.state(), State::Closed);
    }
    #[test]
    fn provider_failure_and_backoff_tables() {
        for n in [408, 500, 502, 503, 504, 520, 524] {
            assert!(is_provider_failure_status(n))
        }
        for n in [400, 401, 403, 404, 429] {
            assert!(!is_provider_failure_status(n))
        }
        assert_eq!(
            backoff_delay(4, Duration::from_secs(2), Duration::from_secs(60)),
            Duration::from_secs(16)
        );
        assert_eq!(semaphore_key("p", "a", ""), "p:a:direct");
    }
    #[tokio::test]
    async fn account_gate_caps_inflight_requests() {
        let opts = SemaphoreOptions {
            max_concurrency: 1,
            max_queue_size: 2,
            timeout: Duration::from_millis(5),
        };
        let registry = Registry::default();
        let first = registry.acquire("gate-test-unit-limiter", opts).await.unwrap();
        assert!(registry.acquire("gate-test-unit-limiter", opts).await.is_err());
        drop(first);
        assert!(registry.acquire("gate-test-unit-limiter", opts).await.is_ok());
    }
    #[test]
    fn provider_breaker_registry_keys_by_egress_and_clears() {
        let registry = Registry::default();
        let direct = registry.breaker_for_provider(
            "registry-provider",
            Options {
                failure_threshold: 1,
                ..Options::default()
            },
        );
        let pool = registry.breaker_for(
            "registry-provider",
            "proxy",
            Options {
                failure_threshold: 1,
                ..Options::default()
            },
        );
        assert_ne!(
            breaker_key("registry-provider", ""),
            breaker_key("registry-provider", "proxy")
        );
        direct.record_failure();
        assert_eq!(direct.state(), State::Open);
        assert_eq!(pool.state(), State::Closed);
        assert!(
            registry
                .all_breaker_statuses()
                .iter()
                .any(|s| s.name == "registry-provider" && s.retry_after_ms > 0)
        );
        registry.reset_all_breakers();
        assert_eq!(direct.state(), State::Closed);
        assert!(
            Registry::default().all_breaker_statuses().is_empty(),
            "a second registry shares nothing"
        );
    }
    #[tokio::test]
    async fn controller_checks_breaker_before_account_gate_and_blocks() {
        let c = Controller::new(
            Options {
                failure_threshold: 1,
                ..Options::default()
            },
            SemaphoreOptions {
                max_concurrency: 1,
                max_queue_size: 2,
                timeout: Duration::from_secs(1),
            },
        );
        c.report_failure("ctrl", "", Some(500));
        assert!(!c.admit("ctrl", "a", "").allowed);
        c.registry
            .breaker_for_provider("ctrl", c.breaker_options)
            .reset();
        let permit = c.reserve("ctrl", "a", "").await.unwrap();
        assert!(
            c.registry
                .semaphore_stats()
                .iter()
                .any(|s| s.key == "ctrl:a:direct" && s.running == 1)
        );
        drop(permit);
        c.block_account("ctrl", "a", "", Duration::from_secs(30));
        assert!(c.reserve("ctrl", "a", "").await.is_err());
        assert!(
            c.registry
                .semaphore_stats()
                .iter()
                .any(|s| s.key == "ctrl:a:direct" && s.blocked_until.is_some())
        );
    }
}
