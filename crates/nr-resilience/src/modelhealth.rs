//! Model-health configuration, persisted counters, audit records and scheduler.

use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::sync::watch;

/// Probe selection scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    History,
    Failed,
}
impl Scope {
    /// Whether value is a supported scope.
    pub fn valid(self) -> bool {
        matches!(self, Self::History | Self::Failed)
    }
}

/// Scheduler configuration, compatible with modelHealth settings JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Config {
    pub enabled: bool,
    #[serde(rename = "intervalMin")]
    pub interval_min: u32,
    pub threshold: u32,
    pub scope: Scope,
    #[serde(rename = "autoEnable")]
    pub auto_enable: bool,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            enabled: false,
            interval_min: 60,
            threshold: 3,
            scope: Scope::History,
            auto_enable: false,
        }
    }
}
impl Config {
    /// Effective scheduler cadence, clamped to supported bounds.
    pub fn interval(&self) -> Duration {
        Duration::from_secs(
            u64::from(if self.interval_min == 0 || self.interval_min > 1440 {
                60
            } else {
                self.interval_min
            }) * 60,
        )
    }
    /// Effective failure threshold.
    pub fn failure_threshold(&self) -> u32 {
        if self.threshold < 2 {
            3
        } else {
            self.threshold.min(100)
        }
    }
    /// Effective probe scope.
    pub fn probe_scope(&self) -> Scope {
        self.scope
    }
}

/// Leniently parses a stored settings value, defaulting on malformed data.
pub fn parse_config(value: &serde_json::Value) -> Config {
    let mut config = Config::default();
    let Some(object) = value.as_object() else {
        return config;
    };
    if let Some(value) = object.get("enabled").and_then(serde_json::Value::as_bool) {
        config.enabled = value;
    }
    if let Some(value) = object
        .get("intervalMin")
        .and_then(serde_json::Value::as_u64)
    {
        config.interval_min = value.min(u64::from(u32::MAX)) as u32;
    }
    if let Some(value) = object.get("threshold").and_then(serde_json::Value::as_u64) {
        config.threshold = value.min(u64::from(u32::MAX)) as u32;
    }
    if let Some(value) = object.get("scope").and_then(serde_json::Value::as_str) {
        config.scope = if value.trim() == "failed" {
            Scope::Failed
        } else {
            Scope::History
        };
    }
    if let Some(value) = object
        .get("autoEnable")
        .and_then(serde_json::Value::as_bool)
    {
        config.auto_enable = value;
    }
    config
}

/// Merges writable config fields into stored config and emits canonical values.
pub fn merge_config(
    stored: &serde_json::Value,
    payload: &serde_json::Value,
) -> Result<serde_json::Value, &'static str> {
    let Some(incoming) = payload.as_object() else {
        return Err("modelHealth must be an object");
    };
    if let Some(scope) = incoming.get("scope").and_then(serde_json::Value::as_str)
        && !scope.trim().is_empty()
        && scope.trim() != "history"
        && scope.trim() != "failed"
    {
        return Err("scope must be \"history\" or \"failed\"");
    }
    let mut merged = parse_config(stored);
    let merged_value = serde_json::to_value(&merged).unwrap_or_default();
    let mut object = merged_value.as_object().cloned().unwrap_or_default();
    for (key, value) in incoming {
        object.insert(key.clone(), value.clone());
    }
    merged = parse_config(&serde_json::Value::Object(object));
    // Store the effective values so what the dashboard reads back is what the loop runs with.
    Ok(serde_json::json!({
        "enabled": merged.enabled,
        "intervalMin": merged.interval().as_secs() / 60,
        "threshold": merged.failure_threshold(),
        "scope": merged.probe_scope(),
        "autoEnable": merged.auto_enable,
    }))
}

/// Counter for one provider/model pair.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Failures {
    pub count: u32,
    #[serde(rename = "lastError", default)]
    pub last_error: String,
    #[serde(rename = "lastFailedAt", default)]
    pub last_failed_at: String,
    #[serde(rename = "disabledByScheduler", default)]
    pub disabled_by_scheduler: bool,
    #[serde(rename = "resetAt", default)]
    pub reset_at: String,
    #[serde(rename = "everProbed", default)]
    pub ever_probed: bool,
}
/// Adds one failure, recording bounded error text and timestamp.
pub fn record_failure(
    mut failures: Failures,
    error: &str,
    reset_at: &str,
    now: SystemTime,
) -> Failures {
    failures.count = failures.count.saturating_add(1);
    failures.last_error = error.chars().take(300).collect();
    failures.last_failed_at = now
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        .to_string();
    if !reset_at.is_empty() {
        failures.reset_at = reset_at.to_owned();
    }
    failures.ever_probed = true;
    failures
}
/// Records success, clearing consecutive error details but preserving scheduler ownership.
pub fn record_success(mut failures: Failures) -> Failures {
    failures.count = 0;
    failures.last_error.clear();
    failures.last_failed_at.clear();
    failures.ever_probed = true;
    failures
}
/// Clears scheduler ownership and stale failure state after a manual enable.
pub fn clear_scheduler_mark(mut failures: Failures) -> Failures {
    failures.disabled_by_scheduler = false;
    failures.count = 0;
    failures.last_error.clear();
    failures.reset_at.clear();
    failures
}
/// Whether failure count reaches threshold.
pub fn should_disable(failures: &Failures, threshold: u32) -> bool {
    failures.count >= threshold
}

/// One audit row.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEntry {
    pub provider: String,
    pub model: String,
    pub action: String,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub reason: String,
    pub actor: String,
    pub at: String,
}
/// Scheduler and operator action labels.
pub const ACTION_DISABLED: &str = "disabled";
pub const ACTION_ENABLED: &str = "enabled";
pub const ACTOR_SCHEDULER: &str = "scheduler";
pub const ACTOR_OPERATOR: &str = "operator";
/// Prepends an audit row and enforces the persisted history bound.
pub fn append_audit(
    mut entries: Vec<AuditEntry>,
    entry: AuditEntry,
    maximum: usize,
) -> Vec<AuditEntry> {
    entries.insert(0, entry);
    entries.truncate(maximum);
    entries
}
/// Current audit cap.
pub const MAX_AUDIT_ENTRIES: usize = 200;

/// Candidate model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub provider: String,
    pub model: String,
}
/// Probe result.
#[derive(Debug, Clone)]
pub struct Verdict {
    pub ok: bool,
    pub error: String,
    pub blocked: bool,
    pub reset_at: String,
}
/// Store boundary for scheduler settings and disabled models.
pub trait HealthStore: Send + Sync {
    /// Reads a JSON value from one scope/key.
    fn get(&self, scope: &str, key: &str) -> Result<Option<serde_json::Value>, String>;
    /// Persists JSON value to one scope/key.
    fn set(&self, scope: &str, key: &str, value: serde_json::Value) -> Result<(), String>;
    /// Lists manually and automatically disabled model IDs.
    fn disabled_models(&self, provider: &str) -> Result<Vec<String>, String>;
    /// Persists disabled model IDs.
    fn save_disabled_models(&self, provider: &str, models: Vec<String>) -> Result<(), String>;
}
/// Async upstream model probe boundary.
#[async_trait::async_trait]
pub trait Probe: Send + Sync {
    /// Probes one provider/model pair.
    async fn probe(&self, provider: &str, model: &str) -> Verdict;
}
/// Supplies models for a scheduler pass.
pub trait Candidates: Send + Sync {
    /// Returns provider/model pairs considered by one pass.
    fn candidates(&self) -> Vec<Candidate>;
}

/// Scheduled model-health evaluator. All storage/network effects sit behind traits.
pub struct Scheduler {
    store: Arc<dyn HealthStore>,
    probe: Arc<dyn Probe>,
    candidates: Arc<dyn Candidates>,
    config: Arc<dyn Fn() -> Config + Send + Sync>,
    clock: Arc<dyn Fn() -> SystemTime + Send + Sync>,
}
impl Scheduler {
    /// Creates scheduler with injected store, probe, candidate source and config.
    pub fn new(
        store: Arc<dyn HealthStore>,
        probe: Arc<dyn Probe>,
        candidates: Arc<dyn Candidates>,
        config: Arc<dyn Fn() -> Config + Send + Sync>,
    ) -> Self {
        Self {
            store,
            probe,
            candidates,
            config,
            clock: Arc::new(SystemTime::now),
        }
    }
    /// Replaces wall clock for deterministic audit timestamps.
    pub fn with_clock(mut self, clock: Arc<dyn Fn() -> SystemTime + Send + Sync>) -> Self {
        self.clock = clock;
        self
    }
    /// Runs passes immediately, polls disabled state every 2s and honors shutdown.
    pub async fn run(&self, mut shutdown: watch::Receiver<bool>) {
        loop {
            if *shutdown.borrow() {
                return;
            }
            let config = (self.config)();
            if !config.enabled {
                if wait_or_shutdown(&mut shutdown, Duration::from_secs(2)).await {
                    return;
                }
                continue;
            }
            self.pass(&config).await;
            let until = tokio::time::Instant::now() + config.interval();
            while tokio::time::Instant::now() < until {
                let current = (self.config)();
                if !current.enabled || current.interval() < config.interval() {
                    break;
                }
                let remaining = until
                    .saturating_duration_since(tokio::time::Instant::now())
                    .min(Duration::from_secs(2));
                if wait_or_shutdown(&mut shutdown, remaining).await {
                    return;
                }
            }
        }
    }
    /// Executes one pass over configured candidates.
    pub async fn pass(&self, config: &Config) {
        if !config.enabled {
            return;
        }
        for candidate in self.candidates.candidates() {
            if candidate.provider.is_empty() || candidate.model.is_empty() {
                continue;
            }
            let key = format!(
                "{}/{}",
                candidate.provider.to_lowercase(),
                candidate.model.to_lowercase()
            );
            let prior = match self.store.get("modelHealth.failures", &key) {
                Ok(Some(value)) => serde_json::from_value(value).unwrap_or_default(),
                Ok(None) => Failures::default(),
                Err(_) => continue,
            };
            if config.scope == Scope::Failed
                && prior.count == 0
                && !prior.disabled_by_scheduler
                && prior.ever_probed
            {
                continue;
            }
            let verdict = self
                .probe
                .probe(&candidate.provider, &candidate.model)
                .await;
            if verdict.ok {
                self.on_success(&candidate, &key, prior, config);
                continue;
            }
            self.on_failure(&candidate, &key, prior, verdict, config);
        }
    }
    fn on_success(&self, candidate: &Candidate, key: &str, prior: Failures, config: &Config) {
        let updated = record_success(prior.clone());
        if self
            .store
            .set(
                "modelHealth.failures",
                key,
                serde_json::to_value(updated).unwrap_or_default(),
            )
            .is_err()
            || !prior.disabled_by_scheduler
            || !config.auto_enable
        {
            return;
        }
        if let Ok(mut disabled) = self.store.disabled_models(&candidate.provider) {
            disabled.retain(|model| model != &candidate.model);
            if self
                .store
                .save_disabled_models(&candidate.provider, disabled)
                .is_ok()
            {
                let _ = self.store.set(
                    "modelHealth.failures",
                    key,
                    serde_json::to_value(clear_scheduler_mark(prior)).unwrap_or_default(),
                );
                self.audit(
                    candidate,
                    ACTION_ENABLED,
                    "probe succeeded after a block lifted",
                    ACTOR_SCHEDULER,
                );
            }
        }
    }
    fn on_failure(
        &self,
        candidate: &Candidate,
        key: &str,
        prior: Failures,
        verdict: Verdict,
        config: &Config,
    ) {
        let updated = record_failure(
            prior.clone(),
            &verdict.error,
            &verdict.reset_at,
            (self.clock)(),
        );
        if self
            .store
            .set(
                "modelHealth.failures",
                key,
                serde_json::to_value(&updated).unwrap_or_default(),
            )
            .is_err()
            || !should_disable(&updated, config.failure_threshold())
            || prior.disabled_by_scheduler
        {
            return;
        }
        let Ok(mut disabled) = self.store.disabled_models(&candidate.provider) else {
            return;
        };
        if disabled.iter().any(|model| model == &candidate.model) {
            return;
        }
        disabled.push(candidate.model.clone());
        if self
            .store
            .save_disabled_models(&candidate.provider, disabled)
            .is_ok()
        {
            let mut mark = updated;
            mark.disabled_by_scheduler = true;
            let _ = self.store.set(
                "modelHealth.failures",
                key,
                serde_json::to_value(mark).unwrap_or_default(),
            );
            self.audit(candidate, ACTION_DISABLED, &verdict.error, ACTOR_SCHEDULER);
        }
    }

    fn audit(&self, candidate: &Candidate, action: &str, reason: &str, actor: &str) {
        let stored = self
            .store
            .get("modelHealth.audit", "log")
            .ok()
            .flatten()
            .unwrap_or(serde_json::Value::Null);
        let mut entries: Vec<AuditEntry> = serde_json::from_value(stored).unwrap_or_default();
        entries = append_audit(
            entries,
            AuditEntry {
                provider: candidate.provider.clone(),
                model: candidate.model.clone(),
                action: action.to_owned(),
                reason: reason.chars().take(300).collect(),
                actor: actor.to_owned(),
                at: chrono::DateTime::<chrono::Utc>::from((self.clock)())
                    .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            },
            MAX_AUDIT_ENTRIES,
        );
        let _ = self.store.set(
            "modelHealth.audit",
            "log",
            serde_json::to_value(entries).unwrap_or_default(),
        );
    }
}

async fn wait_or_shutdown(shutdown: &mut watch::Receiver<bool>, duration: Duration) -> bool {
    tokio::select! { _ = tokio::time::sleep(duration) => false, changed = shutdown.changed() => changed.is_err() || *shutdown.borrow() }
}

/// In-memory HealthStore useful for embedding and tests.
#[derive(Default)]
pub struct MemoryStore {
    values: std::sync::Mutex<HashMap<(String, String), serde_json::Value>>,
    disabled: std::sync::Mutex<HashMap<String, Vec<String>>>,
}
impl HealthStore for MemoryStore {
    fn get(&self, scope: &str, key: &str) -> Result<Option<serde_json::Value>, String> {
        Ok(self
            .values
            .lock()
            .map_err(|error| error.to_string())?
            .get(&(scope.to_owned(), key.to_owned()))
            .cloned())
    }
    fn set(&self, scope: &str, key: &str, value: serde_json::Value) -> Result<(), String> {
        self.values
            .lock()
            .map_err(|error| error.to_string())?
            .insert((scope.to_owned(), key.to_owned()), value);
        Ok(())
    }
    fn disabled_models(&self, provider: &str) -> Result<Vec<String>, String> {
        Ok(self
            .disabled
            .lock()
            .map_err(|error| error.to_string())?
            .get(provider)
            .cloned()
            .unwrap_or_default())
    }
    fn save_disabled_models(&self, provider: &str, models: Vec<String>) -> Result<(), String> {
        self.disabled
            .lock()
            .map_err(|error| error.to_string())?
            .insert(provider.to_owned(), models);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct FixedCandidates(Vec<Candidate>);
    impl Candidates for FixedCandidates {
        fn candidates(&self) -> Vec<Candidate> {
            self.0.clone()
        }
    }
    struct FixedProbe(Verdict);
    #[async_trait::async_trait]
    impl Probe for FixedProbe {
        async fn probe(&self, _: &str, _: &str) -> Verdict {
            self.0.clone()
        }
    }
    #[tokio::test]
    async fn scheduler_disables_at_threshold_and_reenables_its_own_model() {
        let store = Arc::new(MemoryStore::default());
        let candidates = Arc::new(FixedCandidates(vec![Candidate {
            provider: "p".into(),
            model: "m".into(),
        }]));
        let probe = Arc::new(FixedProbe(Verdict {
            ok: false,
            error: "offline".into(),
            blocked: false,
            reset_at: String::new(),
        }));
        let config = Config {
            enabled: true,
            threshold: 2,
            auto_enable: true,
            ..Config::default()
        };
        let configured = config.clone();
        let scheduler = Scheduler::new(
            store.clone(),
            probe,
            candidates,
            Arc::new(move || configured.clone()),
        );
        scheduler.pass(&config).await;
        scheduler.pass(&config).await;
        assert_eq!(store.disabled_models("p").unwrap(), vec!["m"]);
        let audit: Vec<AuditEntry> =
            serde_json::from_value(store.get("modelHealth.audit", "log").unwrap().unwrap())
                .unwrap();
        assert_eq!(audit[0].action, ACTION_DISABLED);
        assert_eq!(audit[0].actor, ACTOR_SCHEDULER);
        let pass = FixedProbe(Verdict {
            ok: true,
            error: String::new(),
            blocked: false,
            reset_at: String::new(),
        });
        let recovery_config = config.clone();
        let recovering = Scheduler::new(
            store.clone(),
            Arc::new(pass),
            Arc::new(FixedCandidates(vec![Candidate {
                provider: "p".into(),
                model: "m".into(),
            }])),
            Arc::new(move || recovery_config.clone()),
        );
        recovering.pass(&config).await;
        assert!(store.disabled_models("p").unwrap().is_empty());
        let audit: Vec<AuditEntry> =
            serde_json::from_value(store.get("modelHealth.audit", "log").unwrap().unwrap())
                .unwrap();
        assert_eq!(audit[0].action, ACTION_ENABLED);
        assert_eq!(audit[0].actor, ACTOR_SCHEDULER);
        let state: Failures =
            serde_json::from_value(store.get("modelHealth.failures", "p/m").unwrap().unwrap())
                .unwrap();
        assert!(!state.disabled_by_scheduler && state.count == 0);
    }
    #[test]
    fn config_clamps_fields_and_merges_partial_writes() {
        let stored = serde_json::json!({"enabled":true,"intervalMin":30,"threshold":5,"scope":"failed","autoEnable":true});
        let merged = merge_config(&stored, &serde_json::json!({"threshold":1})).unwrap();
        let config = parse_config(&merged);
        assert!(config.enabled && config.auto_enable);
        assert_eq!(config.interval(), Duration::from_secs(1800));
        assert_eq!(config.failure_threshold(), 3);
        assert_eq!(config.scope, Scope::Failed);
        assert!(merge_config(&stored, &serde_json::json!({"scope":"all"})).is_err());
    }
}
