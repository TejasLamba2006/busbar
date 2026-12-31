//! Per-key admission control: sliding request windows, token-per-minute buckets, concurrency
//! slots with a FIFO wait queue, per-IP and per-provider scopes (Go `middleware/ratelimit*.go`).

mod admission;
mod ip;
mod layer;
mod limits;
mod provider;
mod quota;
#[cfg(test)]
mod tests;
mod tokens;
mod tpm;

pub use ip::{IpLimits, ip_scope_key};
pub use layer::{KeySlot, RateLimitState, require_rate_limit};
pub use limits::{DEFAULT_QUEUE_TIMEOUT, Defaults, Limits, effective_tpm, limits_for};
pub use provider::{ProviderRefusal, ProviderSlot, provider_scope_key};
pub use quota::{
    QuotaNotifier, ReservedTokens, TokenSettler, TokenUsageReader, reject_budget_exhausted,
    reject_model_budget_exhausted, reject_session_budget_exhausted, reject_session_id_required,
    reject_session_iterations_exhausted, reject_tag_budget_exhausted,
};
pub use tokens::{estimate_prompt_tokens, estimate_prompt_tokens_from_map};

use busbar_policy::{budget, policy::PlanSource};
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex, MutexGuard, RwLock, Weak},
    time::{Duration, Instant},
};
use tokio::{sync::oneshot, task::AbortHandle};

/// Waiters parked per key before a new arrival is refused outright.
pub const DEFAULT_MAX_QUEUE_DEPTH: usize = 1024;
const DEFAULT_MAX_KEYS: usize = 10_000;
pub(crate) const HOUR: Duration = Duration::from_secs(3600);
pub(crate) const DAY: Duration = Duration::from_secs(24 * 3600);

/// One request ceiling: at most `limit` admissions inside `length`.
#[derive(Clone, Debug)]
pub(crate) struct Span {
    pub(crate) limit: i64,
    pub(crate) length: Duration,
    pub(crate) axis: &'static str,
}

pub(crate) fn spans_for(rpm: i64, rph: i64, rpd: i64, minute: Duration) -> Vec<Span> {
    let mut spans = Vec::with_capacity(3);
    for (limit, length, axis) in [(rpm, minute, "rpm"), (rph, HOUR, "rph"), (rpd, DAY, "rpd")] {
        if limit > 0 {
            spans.push(Span {
                limit,
                length,
                axis,
            });
        }
    }
    spans
}

fn longest_span(spans: &[Span]) -> Duration {
    spans
        .iter()
        .map(|span| span.length)
        .max()
        .unwrap_or_default()
}

/// Admission stamps for one key; every span of the key shares this one list.
#[derive(Debug, Default)]
pub(crate) struct SlidingWindow {
    pub(crate) stamps: Vec<Instant>,
}

#[derive(Debug)]
pub(crate) struct TokenBucket {
    pub(crate) tokens: f64,
    pub(crate) last_refill: Instant,
}

pub(crate) struct Waiter {
    pub(crate) id: u64,
    pub(crate) spans: Arc<[Span]>,
    pub(crate) concurrency: i64,
    grant: Option<oneshot::Sender<()>>,
}

#[derive(Default)]
pub(crate) struct WaitQueue {
    pub(crate) waiters: VecDeque<Waiter>,
}

/// Everything the limiter guards with its one mutex.
pub(crate) struct Inner {
    pub(crate) windows: HashMap<String, SlidingWindow>,
    pub(crate) tokens: HashMap<String, TokenBucket>,
    pub(crate) active: HashMap<String, i64>,
    pub(crate) queues: HashMap<String, WaitQueue>,
    pub(crate) window_timers: HashMap<String, AbortHandle>,
    pub(crate) max_keys: usize,
    pub(crate) max_queue_depth: usize,
    next_waiter: u64,
}

impl Inner {
    fn new() -> Self {
        Self {
            windows: HashMap::new(),
            tokens: HashMap::new(),
            active: HashMap::new(),
            queues: HashMap::new(),
            window_timers: HashMap::new(),
            max_keys: DEFAULT_MAX_KEYS,
            max_queue_depth: DEFAULT_MAX_QUEUE_DEPTH,
            next_waiter: 0,
        }
    }

    /// Drops idle keys down to 90% of the cap. A key with a held slot or a parked waiter, and the
    /// key being admitted right now, are never evicted.
    pub(crate) fn evict_if_needed(&mut self, keep: &str) {
        if self.windows.len() + self.active.len() < self.max_keys {
            return;
        }
        let target = self.max_keys * 9 / 10;
        let mut candidates: Vec<String> = self.windows.keys().cloned().collect();
        candidates.extend(
            self.active
                .keys()
                .filter(|key| !self.windows.contains_key(*key))
                .cloned(),
        );
        let mut remaining = candidates.len();
        for key in candidates {
            if remaining <= target {
                break;
            }
            if key == keep
                || self.active.get(&key).is_some_and(|held| *held > 0)
                || self
                    .queues
                    .get(&key)
                    .is_some_and(|queue| !queue.waiters.is_empty())
            {
                continue;
            }
            self.windows.remove(&key);
            self.tokens.remove(&key);
            self.active.remove(&key);
            self.queues.remove(&key);
            if let Some(timer) = self.window_timers.remove(&key) {
                timer.abort();
            }
            remaining -= 1;
        }
    }

    /// Prunes stamps outside the longest span and names the first span that is full.
    pub(crate) fn first_blocked_axis(
        &mut self,
        key: &str,
        spans: &[Span],
        now: Instant,
    ) -> Option<&'static str> {
        let list = self.windows.entry(key.to_owned()).or_default();
        if let Some(cutoff) = now.checked_sub(longest_span(spans)) {
            list.stamps.retain(|stamp| *stamp > cutoff);
        }
        spans.iter().find_map(|span| {
            let cutoff = now.checked_sub(span.length);
            let live = list
                .stamps
                .iter()
                .filter(|stamp| cutoff.is_none_or(|cutoff| **stamp > cutoff))
                .count();
            (live as i64 >= span.limit).then_some(span.axis)
        })
    }

    /// Admits against every span and the concurrency cap, or against none of them.
    pub(crate) fn try_admit(
        &mut self,
        key: &str,
        spans: &[Span],
        concurrency: i64,
        now: Instant,
    ) -> bool {
        let has_stamp = !spans.is_empty();
        if has_stamp && self.first_blocked_axis(key, spans, now).is_some() {
            return false;
        }
        if concurrency > 0 {
            if self.active.len() >= self.max_keys {
                self.evict_if_needed(key);
            }
            let held = self.active.entry(key.to_owned()).or_insert(0);
            if *held >= concurrency {
                return false;
            }
            *held += 1;
        }
        if has_stamp {
            self.evict_if_needed(key);
            self.windows
                .entry(key.to_owned())
                .or_default()
                .stamps
                .push(now);
        }
        true
    }

    /// How long until the earliest full span frees a slot, if any span is full.
    fn blocked_window_wake(&self, key: &str, spans: &[Span], now: Instant) -> Option<Duration> {
        let list = self
            .windows
            .get(key)
            .filter(|list| !list.stamps.is_empty())?;
        let mut earliest: Option<Duration> = None;
        for span in spans.iter().filter(|span| span.limit > 0) {
            let cutoff = now.checked_sub(span.length);
            let mut live = 0_i64;
            let mut oldest: Option<Instant> = None;
            for stamp in &list.stamps {
                if cutoff.is_some_and(|cutoff| *stamp <= cutoff) {
                    continue;
                }
                live += 1;
                oldest = Some(oldest.map_or(*stamp, |current| current.min(*stamp)));
            }
            let Some(oldest) = oldest.filter(|_| live >= span.limit) else {
                continue;
            };
            let wake = (oldest + span.length)
                .saturating_duration_since(now)
                .max(Duration::from_millis(1));
            earliest = Some(earliest.map_or(wake, |current| current.min(wake)));
        }
        earliest
    }
}

/// Admission control shared by every request. Cheap to clone through its `Arc`.
pub struct RateLimiter {
    pub(crate) inner: Mutex<Inner>,
    pub(crate) window: Duration,
    weak: Weak<RateLimiter>,
    plans: RwLock<Option<Arc<dyn PlanSource>>>,
    budget: RwLock<Option<Arc<DynBudgetReader>>>,
    ip_limits: RwLock<IpLimits>,
    notifier: RwLock<Option<Arc<dyn QuotaNotifier>>>,
}

/// A shareable budget ledger.
pub struct DynBudgetReader(pub Arc<dyn budget::Reader + Send + Sync>);

impl budget::Reader for DynBudgetReader {
    fn spend_for_key_since(&self, raw_key: &str, since: &str) -> Result<budget::Spend, String> {
        self.0.spend_for_key_since(raw_key, since)
    }
}

impl RateLimiter {
    /// `window` is the "per minute" length of RPM and TPM accounting; non-positive means a minute.
    pub fn new(window: Duration) -> Arc<Self> {
        let window = if window.is_zero() {
            Duration::from_secs(60)
        } else {
            window
        };
        Arc::new_cyclic(|weak| Self {
            inner: Mutex::new(Inner::new()),
            window,
            weak: weak.clone(),
            plans: RwLock::new(None),
            budget: RwLock::new(None),
            ip_limits: RwLock::new(IpLimits::default()),
            notifier: RwLock::new(None),
        })
    }

    pub(crate) fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn next_waiter_id(inner: &mut Inner) -> u64 {
        inner.next_waiter += 1;
        inner.next_waiter
    }

    pub(crate) fn new_waiter(
        inner: &mut Inner,
        spans: Arc<[Span]>,
        concurrency: i64,
    ) -> (Waiter, oneshot::Receiver<()>) {
        let (grant, receiver) = oneshot::channel();
        let waiter = Waiter {
            id: Self::next_waiter_id(inner),
            spans,
            concurrency,
            grant: Some(grant),
        };
        (waiter, receiver)
    }

    /// Plans resolve limits for keys that name one.
    pub fn set_plan_source(&self, plans: Arc<dyn PlanSource>) {
        *self
            .plans
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(plans);
    }

    pub(crate) fn plan_source(&self) -> Option<Arc<dyn PlanSource>> {
        self.plans
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// The ledger the per-key budget gate reads spend from; without one the gate fails open.
    pub fn set_budget_reader(&self, reader: Arc<dyn budget::Reader + Send + Sync>) {
        *self
            .budget
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some(Arc::new(DynBudgetReader(reader)));
    }

    pub(crate) fn budget_reader(&self) -> Option<Arc<DynBudgetReader>> {
        self.budget
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }


    /// Receives `quota` events when a key nears or exhausts its budget.
    pub fn set_notifier(&self, notifier: Arc<dyn QuotaNotifier>) {
        *self
            .notifier
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(notifier);
    }
    pub(crate) fn notifier(&self) -> Option<Arc<dyn QuotaNotifier>> {
        self.notifier
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub fn set_ip_limits(&self, limits: IpLimits) {
        *self
            .ip_limits
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = limits;
    }

    pub fn ip_limits(&self) -> IpLimits {
        self.ip_limits
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Live stamps inside the limiter's window and the slots currently held for a key.
    pub fn snapshot(&self, key: &str) -> (usize, i64) {
        if key.is_empty() {
            return (0, 0);
        }
        let inner = self.lock();
        let cutoff = Instant::now().checked_sub(self.window);
        let live = inner.windows.get(key).map_or(0, |list| {
            list.stamps
                .iter()
                .filter(|stamp| cutoff.is_none_or(|cutoff| **stamp > cutoff))
                .count()
        });
        (live, inner.active.get(key).copied().unwrap_or(0))
    }
}
