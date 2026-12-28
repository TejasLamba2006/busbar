use chrono::{DateTime, Duration, Utc};
use parking_lot::Mutex;
use std::collections::HashMap;

pub const MIN_REMAINING_DROP_PERCENT: f64 = 0.25;
pub const MAX_BURN_FRACTION_PER_HOUR: f64 = 100.0;
pub const RESET_SKEW_TOLERANCE: Duration = Duration::seconds(60);
pub const MIN_SAMPLE_AGE: Duration = Duration::seconds(60);
const EXPIRY_FIRST_MIN_HOURS: f64 = 0.25;
const EXPIRY_FIRST_EXHAUSTED_FRACTION: f64 = 0.01;
const EXPIRY_FIRST_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(60);
const MAX_EXPIRY_FIRST_CACHE_ENTRIES: usize = 500;
type ExpiryCache = Mutex<HashMap<String, (Option<f64>, std::time::Instant)>>;
type WindowCache = Mutex<HashMap<String, (Vec<QuotaWindow>, std::time::Instant)>>;
static EXPIRY_FIRST_CACHE: std::sync::LazyLock<ExpiryCache> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));
const MAX_PROVIDER_QUOTA_CACHE_ENTRIES: usize = 1024;
static PROVIDER_QUOTA_CACHE: std::sync::LazyLock<WindowCache> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Observation {
    pub remaining_percentage: f64,
    pub reset_at: DateTime<Utc>,
    pub observed_at: DateTime<Utc>,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rate {
    pub fraction_per_hour: f64,
    pub reset_at: DateTime<Utc>,
    pub observed_at: DateTime<Utc>,
}
pub struct Metrics {
    state: Mutex<BurnState>,
    /// Go `MinSampleAge` is a var so tests can shorten it; per-instance here.
    pub min_sample_age: Duration,
}
impl Default for Metrics {
    fn default() -> Self {
        Self {
            state: Mutex::new(BurnState::default()),
            min_sample_age: MIN_SAMPLE_AGE,
        }
    }
}
#[derive(Default)]
struct BurnState {
    observations: HashMap<String, Observation>,
    rates: HashMap<String, Rate>,
}

pub fn same_reset(a: DateTime<Utc>, b: DateTime<Utc>) -> bool {
    a.timestamp() != 0 && b.timestamp() != 0 && (a - b).abs() <= RESET_SKEW_TOLERANCE
}

impl Metrics {
    pub fn observe(
        &self,
        key: &str,
        remaining_percentage: f64,
        reset_at: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> Option<Rate> {
        self.observe_aged(key, remaining_percentage, reset_at, now, self.min_sample_age)
    }

    fn observe_aged(
        &self,
        key: &str,
        remaining_percentage: f64,
        reset_at: DateTime<Utc>,
        now: DateTime<Utc>,
        min_sample_age: Duration,
    ) -> Option<Rate> {
        if key.is_empty() || !remaining_percentage.is_finite() || reset_at.timestamp() == 0 {
            return None;
        }
        let mut state = self.state.lock();
        let baseline = state.observations.get(key).copied();
        let prior = state.rates.get(key).copied();
        if baseline.is_none_or(|base| {
            !same_reset(base.reset_at, reset_at)
                || remaining_percentage > base.remaining_percentage + MIN_REMAINING_DROP_PERCENT
        }) {
            state.observations.insert(
                key.to_owned(),
                Observation {
                    remaining_percentage,
                    reset_at,
                    observed_at: now,
                },
            );
            state.rates.remove(key);
            return None;
        }
        let base = baseline?;
        let elapsed = now - base.observed_at;
        let drop = base.remaining_percentage - remaining_percentage;
        if elapsed >= min_sample_age && drop >= MIN_REMAINING_DROP_PERCENT {
            let sample = (drop / 100.0 / elapsed.num_milliseconds() as f64 * 3_600_000.0)
                .min(MAX_BURN_FRACTION_PER_HOUR);
            let rate = prior
                .filter(|rate| same_reset(rate.reset_at, reset_at))
                .map_or(sample, |rate| rate.fraction_per_hour * 0.5 + sample * 0.5);
            let next = Rate {
                fraction_per_hour: rate,
                reset_at,
                observed_at: now,
            };
            state.rates.insert(key.to_owned(), next);
            state.observations.insert(
                key.to_owned(),
                Observation {
                    remaining_percentage,
                    reset_at,
                    observed_at: now,
                },
            );
            return Some(next);
        }
        prior.filter(|rate| same_reset(rate.reset_at, reset_at))
    }
    pub fn rates_for(&self, connection: &str) -> HashMap<String, Rate> {
        let prefix = format!("{connection}/");
        self.state
            .lock()
            .rates
            .iter()
            .filter_map(|(key, rate)| {
                key.strip_prefix(&prefix)
                    .filter(|window| !window.is_empty())
                    .map(|window| (window.to_owned(), *rate))
            })
            .collect()
    }
    pub fn reset(&self) {
        *self.state.lock() = BurnState::default();
    }
}

static DEFAULT_METRICS: std::sync::LazyLock<Metrics> = std::sync::LazyLock::new(Metrics::default);

static GLOBAL_MIN_SAMPLE_AGE_MS: std::sync::atomic::AtomicI64 =
    std::sync::atomic::AtomicI64::new(60_000);

/// Shortens the process-wide estimator's baseline age (Go `quota.MinSampleAge` is a var).
pub fn set_min_sample_age(age: Duration) {
    GLOBAL_MIN_SAMPLE_AGE_MS.store(
        age.num_milliseconds(),
        std::sync::atomic::Ordering::Relaxed,
    );
}

/// Records one reading in the process-wide estimator (Go `quota.Observe`).
pub fn observe(
    key: &str,
    remaining_percentage: f64,
    reset_at: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Option<Rate> {
    let age = Duration::milliseconds(GLOBAL_MIN_SAMPLE_AGE_MS.load(std::sync::atomic::Ordering::Relaxed));
    DEFAULT_METRICS.observe_aged(key, remaining_percentage, reset_at, now, age)
}

struct HeaderQuotaBurn;

impl busbar_resilience::headerquota::BurnRateObserver for HeaderQuotaBurn {
    fn observe(
        &self,
        key: &str,
        remaining_percent: f64,
        reset_at: std::time::SystemTime,
        updated_at: std::time::SystemTime,
    ) {
        observe(key, remaining_percent, reset_at.into(), updated_at.into());
    }
}

/// Feeds every complete response-header quota reading into the process-wide estimator, as Go's
/// `headerquota.Update` does through `quota.Observe`.
pub fn install_header_quota_burn_observer() {
    // A second install means the first one already feeds the same estimator.
    let _ = busbar_resilience::headerquota::set_burn_rate_observer(Box::new(HeaderQuotaBurn));
}

/// Burn rates for a connection keyed by window name (Go `quota.RatesFor`).
pub fn rates_for(connection: &str) -> HashMap<String, Rate> {
    DEFAULT_METRICS.rates_for(connection)
}

/// Drops every observation and rate in the process-wide estimator.
pub fn reset() {
    DEFAULT_METRICS.reset();
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct QuotaWindow {
    pub name: String,
    pub remaining_percentage: Option<f64>,
    pub used: Option<f64>,
    pub total: Option<f64>,
    pub reset_at: Option<DateTime<Utc>>,
    pub unlimited: bool,
}

pub fn score_expiry_first(quotas: &[QuotaWindow], now: DateTime<Utc>) -> Option<f64> {
    let mut usable: f64 = 1.0;
    let mut nearest_long = None;
    let mut nearest_session = None;
    let mut valid = false;
    for quota in quotas {
        if quota.unlimited {
            continue;
        }
        let Some(remaining) = quota_fraction(quota) else {
            continue;
        };
        valid = true;
        if remaining <= EXPIRY_FIRST_EXHAUSTED_FRACTION {
            return Some(0.0);
        }
        usable = usable.min(remaining);
        let Some(reset) = quota.reset_at.filter(|reset| *reset > now) else {
            continue;
        };
        if is_session_window(&quota.name) {
            nearest_session =
                Some(nearest_session.map_or(reset, |prior: DateTime<Utc>| prior.min(reset)));
        } else {
            nearest_long =
                Some(nearest_long.map_or(reset, |prior: DateTime<Utc>| prior.min(reset)));
        }
    }
    if !valid {
        return None;
    }
    let Some(deadline) = nearest_long.or(nearest_session) else {
        return Some(usable);
    };
    let hours =
        ((deadline - now).num_milliseconds() as f64 / 3_600_000.0).max(EXPIRY_FIRST_MIN_HOURS);
    Some(usable / hours)
}

fn quota_fraction(quota: &QuotaWindow) -> Option<f64> {
    let remaining = if let Some(value) = quota.remaining_percentage {
        if !value.is_finite() {
            return None;
        }
        value / 100.0
    } else if let (Some(used), Some(total)) = (quota.used, quota.total) {
        if !used.is_finite() || !total.is_finite() || total <= 0.0 {
            return None;
        }
        (total - used) / total
    } else {
        return None;
    };
    Some(remaining.clamp(0.0, 1.0))
}

fn is_session_window(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("session") || lower.contains("5h") || lower.contains("5-hour")
}

pub fn order_by_expiry_scores(
    models: &[String],
    scores: &HashMap<String, Option<f64>>,
) -> Vec<String> {
    let mut result = models.to_vec();
    result.sort_by(|a, b| {
        let rank = |model: &str| {
            scores
                .get(model)
                .copied()
                .flatten()
                .map_or(0.5, |score| if score <= 0.0 { 0.0 } else { 1.0 + score })
        };
        rank(b).total_cmp(&rank(a))
    });
    result
}

#[cfg(test)]
#[path = "quota_tests.rs"]
mod parity_tests;

pub(crate) fn cached_connection_quota_windows(
    connection: &busbar_db::repo::ProviderConnection,
    now: DateTime<Utc>,
) -> Vec<QuotaWindow> {
    let mut windows = serde_json::from_str::<serde_json::Value>(&connection.data)
        .ok()
        .and_then(|raw| raw.get("quotas").cloned())
        .and_then(|value| value.as_object().cloned())
        .map(|quotas| {
            quotas
                .into_iter()
                .filter_map(|(name, quota)| {
                    let quota = quota.as_object()?;
                    Some(QuotaWindow {
                        name,
                        remaining_percentage: quota
                            .get("remainingPercentage")
                            .and_then(serde_json::Value::as_f64),
                        used: quota.get("used").and_then(serde_json::Value::as_f64),
                        total: quota.get("total").and_then(serde_json::Value::as_f64),
                        reset_at: quota
                            .get("resetAt")
                            .and_then(serde_json::Value::as_str)
                            .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
                            .map(|value| value.with_timezone(&Utc)),
                        unlimited: quota
                            .get("unlimited")
                            .or_else(|| quota.get("isUnlimited"))
                            .and_then(serde_json::Value::as_bool)
                            .unwrap_or(false),
                    })
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if let Some(until) =
        busbar_db::repo::connection_cooldown_until(&connection.data).filter(|until| *until > now)
    {
        windows.push(QuotaWindow {
            name: "rateLimited".into(),
            remaining_percentage: Some(0.0),
            reset_at: Some(until),
            ..QuotaWindow::default()
        });
    }
    if connection.provider.eq_ignore_ascii_case("antigravity") {
        let values = windows
            .iter()
            .filter(|quota| quota.name.to_ascii_lowercase().contains("week"))
            .cloned()
            .collect::<Vec<_>>();
        let mut cached = PROVIDER_QUOTA_CACHE.lock();
        if let Some((cached_windows, fetched)) = cached.get(&connection.id)
            && fetched.elapsed() < EXPIRY_FIRST_CACHE_TTL
        {
            windows.retain(|quota| !quota.name.to_ascii_lowercase().contains("week"));
            windows.extend(cached_windows.clone());
        } else if !values.is_empty() {
            if cached.len() >= MAX_PROVIDER_QUOTA_CACHE_ENTRIES {
                cached.clear();
            }
            cached.insert(connection.id.clone(), (values, std::time::Instant::now()));
        }
    }
    windows
}

pub fn clear_provider_quota_cache() {
    PROVIDER_QUOTA_CACHE.lock().clear();
}

/// Reads each member's window from the limits stored for its provider node
/// (Go `comboWindowsFor`). A member that is not `provider/model`, or whose node
/// has no quota, has no entry and keeps its place.
pub fn provider_window_order(
    repo: &busbar_db::repo::Repo,
    models: &[String],
    now: DateTime<Utc>,
) -> HashMap<String, ComboWindow> {
    let mut windows = HashMap::with_capacity(models.len());
    for entry in models {
        let Some((provider, model)) = entry.split_once('/').filter(|(_, model)| !model.is_empty())
        else {
            continue;
        };
        let Ok(limits) = repo.get_provider_limits(provider) else {
            continue;
        };
        let mut window = combo_window_for(&limits, now);
        // The window is what is left; a failed usage read fails open to the
        // configured quota.
        if window.has_quota
            && let Ok(used) = repo.provider_token_usage(provider)
        {
            window.remaining = (limits.token_quota - used).max(0);
        }
        window.model = model.to_owned();
        window.provider = provider.to_owned();
        windows.insert(entry.clone(), window);
    }
    windows
}

/// A node's window from its stored limits: no quota is unlimited, an
/// unparseable renewal timestamp is "unknown" (Go `comboWindowFor`).
pub fn combo_window_for(limits: &busbar_db::repo::ProviderLimits, now: DateTime<Utc>) -> ComboWindow {
    let mut window = ComboWindow {
        has_quota: limits.token_quota > 0,
        observed_at: now,
        ..ComboWindow::default()
    };
    if !window.has_quota {
        return window;
    }
    if let Ok(renews) = DateTime::parse_from_rfc3339(limits.contract_expires_at.trim()) {
        window.renews_at = renews.with_timezone(&Utc);
    }
    window.remaining = limits.token_quota;
    window
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ComboWindow {
    pub remaining: i64,
    pub renews_at: DateTime<Utc>,
    pub has_quota: bool,
    pub model: String,
    pub provider: String,
    pub observed_at: DateTime<Utc>,
}

impl ComboWindow {
    /// Comparable only with a quota and a known renewal.
    pub fn usable(&self) -> bool {
        self.has_quota && self.renews_at.timestamp() != 0
    }

    /// Quota left per hour until renewal; an hour is the floor so a window
    /// about to renew is not divided toward zero.
    pub fn remaining_per_hour(&self, now: DateTime<Utc>) -> f64 {
        let hours = ((self.renews_at - now).num_milliseconds() as f64 / 3_600_000.0).max(1.0);
        self.remaining as f64 / hours
    }
}

pub fn order_by_window(
    models: &[String],
    windows: &HashMap<String, ComboWindow>,
    now: DateTime<Utc>,
    soonest_first: bool,
) -> Vec<String> {
    let mut ranked = Vec::with_capacity(models.len());
    let mut unknown = Vec::new();
    for model in models {
        match windows
            .get(model)
            .filter(|window| window.usable() && window.remaining > 0)
        {
            Some(window) => ranked.push((model, window)),
            None => unknown.push(model.clone()),
        }
    }
    ranked.sort_by(|(_, a), (_, b)| {
        if soonest_first {
            a.renews_at.cmp(&b.renews_at)
        } else {
            b.remaining_per_hour(now)
                .total_cmp(&a.remaining_per_hour(now))
        }
    });
    let mut result = ranked
        .into_iter()
        .map(|(model, _)| model.clone())
        .collect::<Vec<_>>();
    result.extend(unknown);
    result
}

pub fn clear_expiry_first_cache() {
    EXPIRY_FIRST_CACHE.lock().clear();
}

pub fn provider_expiry_scores(
    repo: &busbar_db::repo::Repo,
    models: &[String],
    now: DateTime<Utc>,
) -> std::collections::HashMap<String, Option<f64>> {
    use std::collections::HashMap;

    let mut scores = HashMap::with_capacity(models.len());
    let mut providers = HashMap::<String, Vec<String>>::new();
    for entry in models {
        if let Some((provider, _)) = entry.split_once('/') {
            providers
                .entry(busbar_providers::models::resolve_provider_alias(provider).to_owned())
                .or_default()
                .push(entry.clone());
        } else {
            scores.insert(entry.clone(), None);
        }
    }
    for (provider, entries) in providers {
        let uncached = entries
            .iter()
            .filter(|entry| {
                let cache = EXPIRY_FIRST_CACHE.lock();
                cache
                    .get(*entry)
                    .is_none_or(|(_, fetched)| fetched.elapsed() >= EXPIRY_FIRST_CACHE_TTL)
            })
            .cloned()
            .collect::<Vec<_>>();
        for entry in entries.iter().filter(|entry| !uncached.contains(entry)) {
            let cache = EXPIRY_FIRST_CACHE.lock();
            if let Some((score, _)) = cache.get(entry) {
                scores.insert(entry.clone(), *score);
            }
        }
        if uncached.is_empty() {
            continue;
        }
        let connections = match repo.get_provider_connections_in_scope(&provider, true, None) {
            Ok(connections) => connections,
            Err(_) => {
                let mut cache = EXPIRY_FIRST_CACHE.lock();
                for entry in uncached {
                    cache.insert(entry.clone(), (None, std::time::Instant::now()));
                    scores.insert(entry, None);
                }
                continue;
            }
        };
        for entry in uncached {
            let mut best = None;
            for connection in &connections {
                if !crate::combo::dispatch::connection_available_for_combo(connection, now) {
                    continue;
                }
                let windows = cached_connection_quota_windows(connection, now);
                if let Some(score) = score_expiry_first(&windows, now) {
                    best = Some(best.map_or(score, |prior: f64| prior.max(score)));
                }
            }
            let mut cache = EXPIRY_FIRST_CACHE.lock();
            cache.retain(|_, (_, fetched)| fetched.elapsed() < EXPIRY_FIRST_CACHE_TTL);
            if cache.len() >= MAX_EXPIRY_FIRST_CACHE_ENTRIES {
                cache.clear();
            }
            cache.insert(entry.clone(), (best, std::time::Instant::now()));
            scores.insert(entry, best);
        }
    }
    scores
}
