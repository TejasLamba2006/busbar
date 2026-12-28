//! Fires connection pings at their configured wall-clock slots.
//!
//! One slot fires once. The dedupe key is the slot's own `<date>#<index>`, not
//! the wall clock, so a tick that lands twice inside the grace window cannot ping
//! twice, and a restart inside the window still fires the slot that came due
//! while the process was down, exactly once.

use super::config::{Config, PROVIDERS};
use super::{ReactiveState, reactive_cooldown_end};
use chrono::{DateTime, Utc};
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

/// Tick interval matches upstream `QUOTA_AUTOPING_CONFIG.tickIntervalMs`.
pub const DEFAULT_TICK_INTERVAL: Duration = Duration::from_secs(60);

/// How long a slot key is remembered. A slot is only reachable from the
/// three-day window `due_slot` walks, so two days of history is plenty; keeping
/// it bounded stops the map from growing for the life of the process.
pub const FIRED_TTL: Duration = Duration::from_secs(48 * 3600);

/// A boxed future, so the scheduler can drive any async executor seam.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Fires one ping for a connection. The scheduler owns *when*; the caller owns
/// *how*, because sending a provider-specific request belongs next to the executors.
pub trait Pinger: Send + Sync {
    fn ping<'a>(
        &'a self,
        provider: &'a str,
        connection_id: &'a str,
    ) -> BoxFuture<'a, Result<(), String>>;
}

/// Current auto-ping configuration for one provider. Read every tick rather than
/// cached, so a schedule saved in the dashboard takes effect on the next tick.
pub type ConfigSource = Arc<dyn Fn(&str) -> Config + Send + Sync>;

/// Scoped data and ping seam for opt-in reactive auto-ping.
pub trait ReactiveDeps: Send + Sync {
    /// Decide and (maybe) ping for one opted-in connection. Returns the new
    /// state, whether a ping succeeded, and the error of a failed ping.
    fn reactive_tick<'a>(
        &'a self,
        provider: &'a str,
        conn_id: &'a str,
        cfg: &'a Config,
        last: ReactiveState,
        ping: &'a dyn Pinger,
    ) -> BoxFuture<'a, (ReactiveState, bool, Option<String>)>;

    /// Drop cached observations for connections that are no longer enabled, once
    /// per pass, against the full enabled set (`provider:connection` keys).
    fn prune_reactive_observations(&self, _keep: &HashSet<String>) {}
}

/// Providers carrying a reactive auto-ping contract.
pub const REACTIVE_PROVIDERS: &[&str] = &["claude", "codex"];

#[derive(Default)]
struct State {
    fired: HashMap<String, DateTime<Utc>>,
    reactive: HashMap<String, ReactiveState>,
    running: bool,
}

pub struct Scheduler {
    pub interval: Duration,
    pub source: Option<ConfigSource>,
    pub ping: Option<Arc<dyn Pinger>>,
    pub now: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>,
    pub reactive: Option<Arc<dyn ReactiveDeps>>,
    state: Mutex<State>,
}

impl Scheduler {
    /// A scheduler with the production tick interval.
    pub fn new(source: Option<ConfigSource>, ping: Option<Arc<dyn Pinger>>) -> Self {
        Self {
            interval: DEFAULT_TICK_INTERVAL,
            source,
            ping,
            now: Arc::new(Utc::now),
            reactive: None,
            state: Mutex::new(State::default()),
        }
    }

    /// Run one pass: for every configured connection whose next-due slot has not
    /// fired yet, ping once and mark the slot.
    ///
    /// A ping error is reported and the slot stays marked: retrying a failed ping
    /// on every tick for the whole grace window would hammer a provider that just
    /// refused, and the operator sees the log line.
    pub async fn tick(&self) -> Vec<String> {
        if self.source.is_none() || (self.reactive.is_none() && self.ping.is_none()) {
            return Vec::new();
        }
        let now = (self.now)();
        {
            let mut st = self.state.lock();
            if st.running {
                return Vec::new();
            }
            st.running = true;
            purge_fired(&mut st.fired, now);
        }
        let errs = self.tick_inner(now).await;
        self.state.lock().running = false;
        errs
    }

    async fn tick_inner(&self, now: DateTime<Utc>) -> Vec<String> {
        let mut errs = Vec::new();
        if let (Some(source), Some(ping)) = (&self.source, &self.ping) {
            for provider in PROVIDERS {
                let cfg = source(provider);
                for (conn_id, sched) in &cfg.schedules {
                    let Some(slot) = sched.due_slot(now) else {
                        continue;
                    };
                    let key = format!("{provider}:{conn_id}:{}", slot.key);
                    if self.claim(key, now) {
                        continue;
                    }
                    if let Err(e) = ping.ping(provider, conn_id).await {
                        errs.push(e);
                    }
                }
            }
        }
        errs.extend(self.reactive_tick().await);
        errs
    }

    /// Whether the key already fired, marking it when it had not.
    fn claim(&self, key: String, now: DateTime<Utc>) -> bool {
        let mut st = self.state.lock();
        if st.fired.get(&key).is_some_and(|at| {
            now - *at <= chrono::Duration::from_std(FIRED_TTL).unwrap_or_default()
        }) {
            return true;
        }
        st.fired.insert(key, now);
        false
    }

    /// One reactive pass over every opted-in connection.
    async fn reactive_tick(&self) -> Vec<String> {
        let (Some(reactive), Some(ping)) = (&self.reactive, &self.ping) else {
            return Vec::new();
        };
        let mut keep = HashSet::new();
        let mut errs = Vec::new();
        for provider in REACTIVE_PROVIDERS {
            let cfg = self
                .source
                .as_ref()
                .map(|s| s(provider))
                .unwrap_or_default();
            for (conn_id, on) in &cfg.connections {
                if !*on {
                    continue;
                }
                let key = format!("{provider}:{conn_id}");
                keep.insert(key.clone());
                let last = self
                    .state
                    .lock()
                    .reactive
                    .get(&key)
                    .cloned()
                    .unwrap_or_default();
                let (state, pinged, err) = reactive
                    .reactive_tick(provider, conn_id, &cfg, last.clone(), ping.as_ref())
                    .await;
                errs.extend(err);
                if pinged || state != last {
                    self.state.lock().reactive.insert(key, state);
                }
            }
        }
        reactive.prune_reactive_observations(&keep);
        // Drop markers for connections that are no longer opted in, so a removed
        // or disabled connection cannot grow the map for the process life.
        let mut st = self.state.lock();
        let enabled: HashSet<String> = REACTIVE_PROVIDERS
            .iter()
            .flat_map(|p| {
                let cfg = self.source.as_ref().map(|s| s(p)).unwrap_or_default();
                cfg.connections
                    .into_iter()
                    .filter(|(_, on)| *on)
                    .map(|(id, _)| format!("{p}:{id}"))
                    .collect::<Vec<_>>()
            })
            .collect();
        st.reactive.retain(|k, _| enabled.contains(k));
        errs
    }

    /// Tick until `stop` flips to true. The first tick runs immediately so a
    /// process that starts inside a grace window fires the slot it missed.
    pub async fn run(&self, mut stop: tokio::sync::watch::Receiver<bool>) {
        let interval = if self.interval.is_zero() {
            DEFAULT_TICK_INTERVAL
        } else {
            self.interval
        };
        loop {
            if *stop.borrow() {
                return;
            }
            let tick = self.tick();
            tokio::select! {
                _ = stop.changed() => {
                    if stop.has_changed().is_err() || *stop.borrow() {
                        return;
                    }
                }
                errors = tick => {
                    for error in errors {
                        tracing::warn!(error = %error, "auto-ping failed");
                    }
                }
            }
            tokio::select! {
                _ = tokio::time::sleep(interval) => {}
                r = stop.changed() => {
                    if r.is_err() || *stop.borrow() {
                        return;
                    }
                }
            }
        }
    }

    /// Number of remembered slot keys.
    pub fn fired_len(&self) -> usize {
        self.state.lock().fired.len()
    }

    /// Remember a slot key as fired at `at`; lets a restart-recovered ledger be seeded.
    pub fn mark_fired(&self, key: &str, at: DateTime<Utc>) {
        self.state.lock().fired.insert(key.to_owned(), at);
    }

    /// Whether a reactive marker is kept for `provider:connection`.
    pub fn has_reactive_state(&self, key: &str) -> bool {
        self.state.lock().reactive.contains_key(key)
    }
}

fn purge_fired(fired: &mut HashMap<String, DateTime<Utc>>, now: DateTime<Utc>) {
    let ttl = chrono::Duration::from_std(FIRED_TTL).unwrap_or_default();
    fired.retain(|_, at| now - *at <= ttl);
}

/// Cooldown stamp a failed reactive ping leaves in a [`ReactiveState`].
pub fn failure_stamp(now: DateTime<Utc>) -> String {
    reactive_cooldown_end(now, Duration::ZERO).to_rfc3339_opts(chrono::SecondsFormat::Nanos, true)
}
