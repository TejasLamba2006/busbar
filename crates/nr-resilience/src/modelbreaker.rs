//! Per-model circuit breaker with escalating cooldown and operator disable.

use crate::clock::{Clock, SystemClock};
use serde::Serialize;
use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};

/// Breaker admission state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Closed,
    Cooling,
    Disabled,
}

/// Model breaker tuning.
#[derive(Debug, Clone, Copy)]
pub struct Options {
    pub failure_threshold: u32,
    pub cooldown_base: Duration,
    pub cooldown_max: Duration,
    pub cooldowns_before_disable: u32,
}
impl Default for Options {
    fn default() -> Self {
        Self {
            failure_threshold: 5,
            cooldown_base: Duration::from_secs(60),
            cooldown_max: Duration::from_secs(600),
            cooldowns_before_disable: 3,
        }
    }
}
impl Options {
    fn effective(self) -> Self {
        let d = Self::default();
        let base = if self.cooldown_base.is_zero() {
            d.cooldown_base
        } else {
            self.cooldown_base
        };
        Self {
            failure_threshold: if self.failure_threshold == 0 {
                d.failure_threshold
            } else {
                self.failure_threshold
            },
            cooldown_base: base,
            cooldown_max: if self.cooldown_max.is_zero() {
                d.cooldown_max.max(base)
            } else {
                self.cooldown_max.max(base)
            },
            cooldowns_before_disable: if self.cooldowns_before_disable == 0 {
                d.cooldowns_before_disable
            } else {
                self.cooldowns_before_disable
            },
        }
    }
    /// Duration for one-based cooldown cycle, exponentially capped.
    pub fn cooldown_for(self, cycle: u32) -> Duration {
        let o = self.effective();
        let mut d = o.cooldown_base;
        for _ in 1..cycle.max(1) {
            d = d.saturating_mul(2).min(o.cooldown_max);
        }
        d
    }
}

/// Dashboard snapshot for one provider/model pair.
#[derive(Debug, Clone, Serialize)]
pub struct StatusSnapshot {
    pub provider: String,
    pub model: String,
    pub state: State,
    pub failures: u32,
    pub cooldowns: u32,
    #[serde(rename = "retryAfterMs")]
    pub retry_after_ms: u128,
}

/// One model's breaker.
pub struct Breaker {
    provider: String,
    model: String,
    options: Options,
    clock: Arc<dyn Clock>,
    state: Mutex<Inner>,
}
struct Inner {
    state: State,
    failures: u32,
    cooldowns: u32,
    since: u32,
    until: Option<Instant>,
    last_failure: Instant,
    reason: Option<String>,
}
impl Breaker {
    /// Creates a breaker with an injectable clock.
    pub fn new(
        provider: impl Into<String>,
        model: impl Into<String>,
        options: Options,
        clock: Arc<dyn Clock>,
    ) -> Self {
        let clock = clock;
        let now = clock.now();
        Self {
            provider: provider.into().to_lowercase(),
            model: model.into().to_lowercase(),
            options: options.effective(),
            clock,
            state: Mutex::new(Inner {
                state: State::Closed,
                failures: 0,
                cooldowns: 0,
                since: 0,
                until: None,
                last_failure: now,
                reason: None,
            }),
        }
    }
    /// Creates a breaker using monotonic system time.
    pub fn system(provider: impl Into<String>, model: impl Into<String>, options: Options) -> Self {
        Self::new(provider, model, options, Arc::new(SystemClock))
    }
    /// Returns true when a request may proceed; expired cooldown admits one probe.
    pub fn allow(&self) -> bool {
        let now = self.clock.now();
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        match s.state {
            State::Closed => true,
            State::Disabled => false,
            State::Cooling => {
                if s.until.is_some_and(|t| now < t) {
                    return false;
                }
                s.state = State::Closed;
                s.failures = 0;
                s.since = 0;
                s.until = None;
                s.reason = None;
                true
            }
        }
    }
    /// Records a successful model request and clears cooldown escalation unless disabled.
    pub fn record_success(&self) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if s.state != State::Disabled {
            *s = Inner {
                state: State::Closed,
                failures: 0,
                cooldowns: 0,
                since: 0,
                until: None,
                last_failure: self.clock.now(),
                reason: None,
            };
        }
    }
    /// Keeps what the latest failure said; the caller has already redacted and shortened it.
    pub fn set_reason(&self, reason: String) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).reason = Some(reason);
    }
    /// What the latest failure said.
    pub fn reason(&self) -> Option<String> {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).reason.clone()
    }
    /// Records a model-scoped failure.
    pub fn record_failure(&self) {
        let now = self.clock.now();
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if s.state == State::Disabled {
            return;
        }
        s.failures = s.failures.saturating_add(1);
        s.last_failure = now;
        if s.failures < s.since.saturating_add(self.options.failure_threshold) {
            return;
        }
        s.cooldowns = s.cooldowns.saturating_add(1);
        if s.cooldowns >= self.options.cooldowns_before_disable {
            s.state = State::Disabled;
            s.until = None
        } else {
            s.state = State::Cooling;
            s.since = s.failures;
            s.until = now.checked_add(self.options.cooldown_for(s.cooldowns));
        }
    }
    /// Resets state manually, including a permanent disable.
    pub fn reset(&self) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        *s = Inner {
            state: State::Closed,
            failures: 0,
            cooldowns: 0,
            since: 0,
            until: None,
            last_failure: self.clock.now(),
            reason: None,
        };
    }
    /// Current admission state.
    pub fn state(&self) -> State {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).state
    }
    /// Time remaining in cooldown.
    pub fn retry_after(&self) -> Duration {
        let s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.until.map_or(Duration::ZERO, |t| {
            t.saturating_duration_since(self.clock.now())
        })
    }
    /// Dashboard snapshot.
    pub fn status(&self) -> StatusSnapshot {
        let s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let retry = if s.state == State::Cooling {
            s.until.map_or(Duration::ZERO, |t| {
                t.saturating_duration_since(self.clock.now())
            })
        } else {
            Duration::ZERO
        };
        StatusSnapshot {
            provider: self.provider.clone(),
            model: self.model.clone(),
            state: s.state,
            failures: s.failures,
            cooldowns: s.cooldowns,
            retry_after_ms: retry.as_millis(),
        }
    }
}

/// Reports whether classification describes a model availability failure.
pub fn counts_toward_breaker(classification: &crate::errclass::Classification) -> bool {
    classification.scope == crate::errclass::Scope::Model
        && classification.kind == crate::errclass::Kind::ModelUnavailable
}
/// Classifies an upstream body for model-breaker decisions.
pub fn classify(status: u16, body: &[u8]) -> crate::errclass::Classification {
    crate::errclass::classify_body(status, body)
}
static REGISTRY: LazyLock<Mutex<HashMap<String, Arc<Breaker>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
#[cfg(test)]
const MAX_ENTRIES: usize = 256;
#[cfg(not(test))]
const MAX_ENTRIES: usize = 4096;
const IDLE_RETENTION: Duration = Duration::from_secs(1800);
/// Lowercase provider/model key.
pub fn key(provider: &str, model: &str) -> String {
    format!("{}/{}", provider.to_lowercase(), model.to_lowercase())
}
/// Returns shared breaker for pair; existing tuning remains unchanged.
pub fn breaker_for(provider: &str, model: &str, options: Options) -> Arc<Breaker> {
    let k = key(provider, model);
    let mut r = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(found) = r.get(&k) {
        return found.clone();
    }
    evict_registry(&mut r);
    let breaker = Arc::new(Breaker::system(provider, model, options));
    r.insert(k, breaker.clone());
    breaker
}
fn evict_registry(registry: &mut HashMap<String, Arc<Breaker>>) {
    let cutoff = Instant::now() - IDLE_RETENTION;
    registry.retain(|_, breaker| {
        let inner = breaker.state.lock().unwrap_or_else(|e| e.into_inner());
        inner.last_failure > cutoff
    });
    if registry.len() < MAX_ENTRIES {
        return;
    }
    let mut oldest: Vec<_> = registry
        .iter()
        .map(|(key, breaker)| {
            let state = breaker.state.lock().unwrap_or_else(|e| e.into_inner());
            (key.clone(), state.last_failure)
        })
        .collect();
    oldest.sort_by_key(|(_, instant)| *instant);
    for (key, _) in oldest {
        if registry.len() < MAX_ENTRIES {
            break;
        }
        registry.remove(&key);
    }
}

/// Snapshot of registered model breakers.
pub fn all_statuses() -> Vec<StatusSnapshot> {
    REGISTRY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .values()
        .map(|b| b.status())
        .collect()
}
/// Resets every registered breaker.
pub fn reset_all() {
    for b in REGISTRY.lock().unwrap_or_else(|e| e.into_inner()).values() {
        b.reset()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    struct Fake(AtomicU64);
    impl Clock for Fake {
        fn now(&self) -> Instant {
            Instant::now() + Duration::from_secs(self.0.load(Ordering::Relaxed))
        }
    }
    #[test]
    fn cycles_escalate_then_disable_and_reset() {
        let clock = Arc::new(Fake(AtomicU64::new(0)));
        let b = Breaker::new(
            "P",
            "M",
            Options {
                failure_threshold: 2,
                cooldown_base: Duration::from_secs(3),
                cooldown_max: Duration::from_secs(10),
                cooldowns_before_disable: 3,
            },
            clock.clone(),
        );
        for _ in 0..2 {
            b.record_failure()
        }
        assert_eq!(b.state(), State::Cooling);
        assert!(b.retry_after() <= Duration::from_secs(3));
        assert!(b.retry_after() > Duration::from_secs(2));
        clock.0.store(3, Ordering::Relaxed);
        assert!(b.allow());
        b.record_failure();
        b.record_failure();
        assert!(b.retry_after() <= Duration::from_secs(6));
        assert!(b.retry_after() > Duration::from_secs(5));
        clock.0.store(9, Ordering::Relaxed);
        assert!(b.allow());
        b.record_failure();
        b.record_failure();
        assert_eq!(b.state(), State::Disabled);
        b.record_success();
        assert_eq!(b.state(), State::Disabled);
        b.reset();
        assert!(b.allow());
    }
    #[test]
    fn cooldown_caps_and_name_normalizes() {
        assert_eq!(Options::default().cooldown_for(9), Duration::from_secs(600));
        assert_eq!(key("P", "Vendor/Model"), "p/vendor/model");
    }
    #[test]
    fn model_scope_filter_does_not_charge_request_or_account_errors() {
        use crate::errclass::{Classification, Kind, Scope};
        assert!(counts_toward_breaker(&Classification {
            kind: Kind::ModelUnavailable,
            scope: Scope::Model,
            status_code: 404,
            message: String::new()
        }));
        assert!(!counts_toward_breaker(&Classification {
            kind: Kind::ContextWindow,
            scope: Scope::Model,
            status_code: 400,
            message: String::new()
        }));
        assert!(!counts_toward_breaker(&Classification {
            kind: Kind::RateLimit,
            scope: Scope::Account,
            status_code: 429,
            message: String::new()
        }));
    }
}
