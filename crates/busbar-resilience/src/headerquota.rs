//! Configurable upstream quota-header parsing, capture context, and process cache.

use http::HeaderMap;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    sync::{LazyLock, RwLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// Provider-configured quota header names, matching provider JSON field names.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeaderQuotaNames {
    pub limit: String,
    pub used: String,
    pub remaining: String,
    pub reset: String,
}
impl HeaderQuotaNames {
    /// True when any quota header is configured.
    pub fn enabled(&self) -> bool {
        [&self.limit, &self.used, &self.remaining, &self.reset]
            .iter()
            .any(|name| !name.trim().is_empty())
    }
}

/// One parsed quota reading.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Snapshot {
    pub used: f64,
    pub total: f64,
    pub has_used: bool,
    pub has_total: bool,
    pub reset_at: String,
    pub updated_at: SystemTime,
}
impl Default for Snapshot {
    fn default() -> Self {
        Self {
            used: 0.0,
            total: 0.0,
            has_used: false,
            has_total: false,
            reset_at: String::new(),
            updated_at: UNIX_EPOCH,
        }
    }
}
impl Snapshot {
    /// Whether reading is complete and current.
    pub fn fresh(&self, now: SystemTime) -> bool {
        if !self.has_used || !self.has_total || self.total <= 0.0 {
            return false;
        }
        if let Some(reset) = parse_reset_time(&self.reset_at) {
            return reset > now;
        }
        now.duration_since(self.updated_at).unwrap_or_default() < Duration::from_secs(86400)
    }
}
fn parse_reset_time(raw: &str) -> Option<SystemTime> {
    if let Ok(value) = raw.parse::<f64>()
        && value.is_finite()
        && value >= 0.0
    {
        let millis = if value < 1e12 { value * 1000.0 } else { value };
        return UNIX_EPOCH.checked_add(Duration::from_millis(millis as u64));
    }
    let date = chrono::DateTime::parse_from_rfc3339(raw).ok()?;
    if date.timestamp() < 0 {
        return None;
    }
    UNIX_EPOCH.checked_add(Duration::from_secs(date.timestamp() as u64))
}
fn reset_string(time: SystemTime) -> String {
    let seconds = time
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    chrono::DateTime::from_timestamp(seconds.min(i64::MAX as u64) as i64, 0)
        .map(|date| date.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
        .unwrap_or_default()
}
fn lookup<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    if name.trim().is_empty() {
        return None;
    }
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .or_else(|| {
            headers
                .iter()
                .find(|(key, _)| key.as_str().eq_ignore_ascii_case(name))
                .and_then(|(_, value)| value.to_str().ok())
        })
}
fn number(headers: &HeaderMap, name: &str) -> Option<f64> {
    let value = lookup(headers, name)?.trim().parse::<f64>().ok()?;
    (value.is_finite() && value >= 0.0).then_some(value)
}

/// Parses configured headers and merges by reset window; returns None if no valid values arrived.
pub fn parse(
    headers: &HeaderMap,
    names: &HeaderQuotaNames,
    previous: &Snapshot,
    now: SystemTime,
) -> Option<Snapshot> {
    if !names.enabled() {
        return None;
    }
    let limit = number(headers, &names.limit);
    let used = number(headers, &names.used);
    let remaining = number(headers, &names.remaining);
    let reset = lookup(headers, &names.reset)
        .and_then(parse_reset_time)
        .map(|time| (time, reset_string(time)));
    if limit.is_none() && used.is_none() && remaining.is_none() && reset.is_none() {
        return None;
    }
    let mut next = previous.clone();
    if let Some((_, reset_at)) = &reset {
        if !next.reset_at.is_empty() && next.reset_at != *reset_at {
            next = Snapshot {
                reset_at: reset_at.clone(),
                updated_at: now,
                ..Snapshot::default()
            };
        } else {
            next.reset_at = reset_at.clone();
        }
    }
    if let Some(limit) = limit {
        next.total = limit;
        next.has_total = true;
    } else if let (Some(used), Some(remaining)) = (used, remaining) {
        next.total = used + remaining;
        next.has_total = true;
    }
    if let Some(used) = used {
        next.used = used;
        next.has_used = true;
    } else if let Some(remaining) = remaining.filter(|_| next.has_total) {
        next.used = next.total - remaining;
        next.has_used = true;
    }
    if limit.is_some_and(|limit| {
        used.is_none() && remaining.is_none() && previous.has_total && previous.total != limit
    }) {
        next.used = 0.0;
        next.has_used = false;
    }
    next.used = next.used.max(0.0);
    next.updated_at = now;
    Some(next)
}

/// Captures a configured reading under a connection ID.
pub fn capture(
    connection_id: &str,
    headers: &HeaderMap,
    names: &HeaderQuotaNames,
    now: SystemTime,
) -> Option<Snapshot> {
    if connection_id.trim().is_empty() || !names.enabled() {
        return None;
    }
    update(connection_id, headers, names, now)
}
/// Resolves quota header names from JSON `quotaHeaders`, accepting short and serialized keys.
pub fn resolve_names(
    provider: Option<&HeaderQuotaNames>,
    provider_specific_data: Option<&serde_json::Value>,
) -> HeaderQuotaNames {
    let override_names = provider_specific_data
        .and_then(|value| value.get("quotaHeaders"))
        .and_then(serde_json::Value::as_object);
    if let Some(raw) = override_names {
        let pick = |long: &str, short: &str| {
            raw.get(long)
                .or_else(|| raw.get(short))
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_default()
        };
        let names = HeaderQuotaNames {
            limit: pick("limit", "limit"),
            used: pick("used", "used"),
            remaining: pick("remaining", "remaining"),
            reset: pick("reset", "reset"),
        };
        if names.enabled() {
            return names;
        }
    }
    provider.cloned().unwrap_or_default()
}

static STORE: LazyLock<RwLock<HashMap<String, Snapshot>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));
/// Merges and caches quota reading for connection.
pub fn update(
    id: &str,
    headers: &HeaderMap,
    names: &HeaderQuotaNames,
    now: SystemTime,
) -> Option<Snapshot> {
    if id.trim().is_empty() {
        return None;
    }
    let next = {
        let mut store = STORE.write().unwrap_or_else(|e| e.into_inner());
        let previous = store.get(id).cloned().unwrap_or_default();
        let next = parse(headers, names, &previous, now)?;
        store.insert(id.to_owned(), next.clone());
        next
    };
    observe_burn_rate(id, &next, now);
    Some(next)
}
/// Returns cached quota reading.
pub fn snapshot_for(id: &str) -> Option<Snapshot> {
    STORE
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(id)
        .cloned()
}
/// Removes cached reading for one connection.
pub fn clear(id: &str) {
    STORE.write().unwrap_or_else(|e| e.into_inner()).remove(id);
}
/// Clears all cached readings.
pub fn clear_all() {
    STORE.write().unwrap_or_else(|e| e.into_inner()).clear();
}
/// Burn-rate observer boundary for integrations maintaining provider quota trends.
pub trait BurnRateObserver: Send + Sync {
    /// Records remaining quota percentage and reset instant.
    fn observe(
        &self,
        key: &str,
        remaining_percent: f64,
        reset_at: SystemTime,
        updated_at: SystemTime,
    );
}
static BURN_OBSERVER: std::sync::OnceLock<Box<dyn BurnRateObserver>> = std::sync::OnceLock::new();
/// Installs the process-wide burn-rate estimator (Go `quota.Observe`); false when one is already set.
pub fn set_burn_rate_observer(observer: Box<dyn BurnRateObserver>) -> bool {
    BURN_OBSERVER.set(observer).is_ok()
}
/// A complete reading (total, used, parseable reset) observes the daily window: the estimator keys
/// every rate on the window it applies to.
fn observe_burn_rate(id: &str, snapshot: &Snapshot, now: SystemTime) {
    if let Some(observer) = BURN_OBSERVER.get()
        && snapshot.has_total
        && snapshot.has_used
        && snapshot.total > 0.0
        && let Some(reset) = parse_reset_time(&snapshot.reset_at)
    {
        let percent = (100.0 * (1.0 - snapshot.used / snapshot.total)).clamp(0.0, 100.0);
        observer.observe(&format!("{id}/daily"), percent, reset, now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    static OBSERVED: std::sync::Mutex<Vec<(String, f64)>> = std::sync::Mutex::new(Vec::new());
    struct Observer;
    impl BurnRateObserver for Observer {
        fn observe(&self, key: &str, pct: f64, _: SystemTime, _: SystemTime) {
            OBSERVED.lock().unwrap().push((key.into(), pct));
        }
    }
    fn names() -> HeaderQuotaNames {
        HeaderQuotaNames {
            limit: "x-quota-limit".into(),
            used: "x-quota-used".into(),
            remaining: "x-quota-remaining".into(),
            reset: "x-quota-reset".into(),
        }
    }
    fn headers(items: &[(&str, &str)]) -> HeaderMap {
        let mut result = HeaderMap::new();
        for (key, value) in items {
            result.insert(
                http::header::HeaderName::from_bytes(key.as_bytes()).unwrap(),
                value.parse().unwrap(),
            );
        }
        result
    }
    #[test]
    fn parses_merge_rollover_and_malformed_headers() {
        let now = UNIX_EPOCH + Duration::from_secs(1_795_000_000);
        let name = names();
        let h = headers(&[
            ("x-quota-limit", "100"),
            ("x-quota-used", "40"),
            ("x-quota-remaining", "60"),
            ("x-quota-reset", "1795910400"),
        ]);
        let current = parse(&h, &name, &Snapshot::default(), now).unwrap();
        assert_eq!((current.total, current.used), (100.0, 40.0));
        assert!(current.fresh(now));
        let partial = parse(&headers(&[("x-quota-used", "55")]), &name, &current, now).unwrap();
        assert_eq!((partial.total, partial.used), (100.0, 55.0));
        let next = parse(
            &headers(&[("x-quota-reset", "1796000000000")]),
            &name,
            &partial,
            now,
        )
        .unwrap();
        assert!(!next.has_total && !next.has_used);
        assert!(
            parse(
                &headers(&[("x-quota-limit", "NaN")]),
                &name,
                &Snapshot::default(),
                now
            )
            .is_none()
        );
        assert!(parse(&h, &HeaderQuotaNames::default(), &Snapshot::default(), now).is_none());
    }
    #[test]
    fn cache_override_context_and_burn_rate() {
        clear_all();
        let now = UNIX_EPOCH + Duration::from_secs(1_795_000_000);
        assert!(set_burn_rate_observer(Box::new(Observer)));
        let name = names();
        let h = headers(&[
            ("x-quota-limit", "100"),
            ("x-quota-used", "25"),
            ("x-quota-reset", "1795910400"),
        ]);
        update("connection", &h, &name, now).unwrap();
        assert_eq!(snapshot_for("connection").unwrap().used, 25.0);
        assert_eq!(
            *OBSERVED.lock().unwrap(),
            [("connection/daily".to_owned(), 75.0)]
        );
        let fallback = HeaderQuotaNames {
            limit: "configured".into(),
            ..HeaderQuotaNames::default()
        };
        let psd = serde_json::json!({"quotaHeaders":{"limit":" x-custom "}});
        assert_eq!(resolve_names(Some(&fallback), Some(&psd)).limit, "x-custom");
        assert_eq!(resolve_names(Some(&fallback), None), fallback);
        assert!(capture(" ", &h, &name, now).is_none());
        clear("connection");
        assert!(snapshot_for("connection").is_none());
    }
}
