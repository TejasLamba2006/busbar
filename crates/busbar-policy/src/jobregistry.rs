use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

pub const JOB_STATUS_SUCCESS: &str = "success";
pub const JOB_STATUS_FAILURE: &str = "failure";
pub const JOB_TYPE_INTERVAL: &str = "interval";
pub const JOB_TYPE_CRON: &str = "cron";

pub type JobHandler = Arc<dyn Fn() -> Result<i64, String> + Send + Sync>;

#[derive(Clone)]
pub struct JobDef {
    pub id: String,
    pub job_type: String,
    pub cron: Option<String>,
    pub interval: Duration,
    pub env_flag: Option<String>,
    pub config: serde_json::Value,
    pub handler: JobHandler,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct JobRecord {
    pub id: String,
    #[serde(rename = "type")]
    pub job_type: String,
    pub cron: Option<String>,
    pub interval_ms: Option<u64>,
    pub enabled: bool,
    pub env_flag: Option<String>,
    pub config: serde_json::Value,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct JobRun {
    pub id: i64,
    pub job_id: String,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub status: String,
    pub error_message: Option<String>,
    pub records_affected: i64,
    pub duration_ms: Option<i64>,
}

pub trait JobStore: Send + Sync {
    fn upsert_job(&self, record: JobRecord) -> Result<(), String>;
    fn get_job(&self, id: &str) -> Result<Option<JobRecord>, String>;
    fn record_run(&self, run: JobRun) -> Result<(), String>;
    fn prune_runs(
        &self,
        id: &str,
        max_runs: usize,
        older_than: DateTime<Utc>,
    ) -> Result<(), String>;
}

#[derive(Default)]
struct State {
    definitions: BTreeMap<String, JobRecord>,
    handlers: HashMap<String, JobHandler>,
    last_interval: HashMap<String, DateTime<Utc>>,
    last_cron_minute: HashMap<String, String>,
    running: HashSet<String>,
}

pub struct JobRegistry {
    store: Arc<dyn JobStore>,
    state: Mutex<State>,
    now: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>,
    /// Tick cadence; [`DEFAULT_TICK_INTERVAL`] when zero.
    pub interval: Duration,
}

/// How often the registry looks for due jobs.
pub const DEFAULT_TICK_INTERVAL: Duration = Duration::from_secs(60);

impl JobRegistry {
    pub fn new(store: Arc<dyn JobStore>) -> Self {
        Self::with_clock(store, Arc::new(Utc::now))
    }

    pub fn with_clock(
        store: Arc<dyn JobStore>,
        now: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>,
    ) -> Self {
        Self {
            store,
            state: Mutex::new(State::default()),
            now,
            interval: DEFAULT_TICK_INTERVAL,
        }
    }

    /// Tick until `stop` flips to true. The first tick runs immediately so an
    /// interval job fires once at boot (the auto-backup boot-pass contract).
    /// Handlers are blocking, so each pass runs on the blocking pool.
    pub async fn run(self: Arc<Self>, mut stop: tokio::sync::watch::Receiver<bool>) {
        let interval = if self.interval.is_zero() {
            DEFAULT_TICK_INTERVAL
        } else {
            self.interval
        };
        loop {
            let this = self.clone();
            let _ = tokio::task::spawn_blocking(move || this.tick()).await;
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

    pub fn register(&self, definition: JobDef) -> Result<(), String> {
        if definition.id.is_empty() {
            return Err("job has no id".into());
        }
        if definition.job_type != JOB_TYPE_INTERVAL && definition.job_type != JOB_TYPE_CRON {
            return Err(format!("unknown job type {}", definition.job_type));
        }
        if definition.job_type == JOB_TYPE_CRON
            && definition.cron.as_deref().unwrap_or("").trim().is_empty()
        {
            return Err("cron job has no expression".into());
        }
        let config = if definition.config.is_object() {
            definition.config
        } else {
            return Err("job config must be an object".into());
        };
        let now = (self.now)().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let previous = self.store.get_job(&definition.id)?;
        let interval = (definition.job_type == JOB_TYPE_INTERVAL)
            .then_some(definition.interval.as_millis().max(1).min(u64::MAX as u128) as u64);
        let record = JobRecord {
            id: definition.id.clone(),
            job_type: definition.job_type,
            cron: definition.cron.map(|cron| cron.trim().to_owned()),
            interval_ms: interval,
            enabled: previous.as_ref().is_none_or(|record| record.enabled),
            env_flag: definition.env_flag,
            config,
            created_at: previous.map_or(now.clone(), |record| record.created_at),
            updated_at: now,
        };
        self.store.upsert_job(record.clone())?;
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.definitions.insert(record.id.clone(), record);
        state.handlers.insert(definition.id, definition.handler);
        Ok(())
    }

    pub fn tick(&self) {
        let now = (self.now)();
        // The operator's toggle lives in the store: reading it each tick is what makes disabling a
        // job stop it and enabling it start it again without a restart.
        let ids: Vec<String> = self.state.lock().unwrap_or_else(|e| e.into_inner()).definitions.keys().cloned().collect();
        let toggles: HashMap<String, bool> = ids
            .into_iter()
            .filter_map(|id| Some((id.clone(), self.store.get_job(&id).ok().flatten()?.enabled)))
            .collect();
        let due = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let mut due = Vec::new();
            for (id, record) in &state.definitions.clone() {
                let enabled = toggles.get(id).copied().unwrap_or(record.enabled);
                if !enabled || state.running.contains(id) || !state.handlers.contains_key(id) {
                    continue;
                }
                let should_run = if record.job_type == JOB_TYPE_CRON {
                    let Some(cron) = record.cron.as_deref() else {
                        continue;
                    };
                    if !crate::schedule::matches_cron(cron, now) {
                        continue;
                    }
                    let minute = now.format("%Y-%m-%dT%H:%M").to_string();
                    if state.last_cron_minute.get(id) == Some(&minute) {
                        continue;
                    }
                    state.last_cron_minute.insert(id.clone(), minute);
                    true
                } else {
                    let interval = Duration::from_millis(record.interval_ms.unwrap_or(60_000));
                    if state.last_interval.get(id).is_some_and(|last| {
                        now.signed_duration_since(*last)
                            .to_std()
                            .unwrap_or_default()
                            < interval
                    }) {
                        continue;
                    }
                    state.last_interval.insert(id.clone(), now);
                    true
                };
                if should_run {
                    due.push(id.clone());
                }
            }
            due
        };
        for id in due {
            self.run_job(&id, now);
        }
    }

    fn run_job(&self, id: &str, started: DateTime<Utc>) {
        let (handler, record) = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if !state.running.insert(id.to_owned()) {
                return;
            }
            (
                state.handlers.get(id).cloned(),
                state.definitions.get(id).cloned(),
            )
        };
        let (Some(handler), Some(record)) = (handler, record) else {
            self.release(id);
            return;
        };
        if let Some(flag) = record.env_flag.as_deref() {
            let default = record
                .config
                .get("envDefault")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(true);
            if !env_enabled(flag, default) {
                self.release(id);
                return;
            }
        }
        self.execute(id, started, handler);
        self.release(id);
    }

    fn execute(&self, id: &str, started: DateTime<Utc>, handler: JobHandler) {
        let start = std::time::Instant::now();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| handler()));
        let (status, affected, error) = match result {
            Ok(Ok(affected)) => (JOB_STATUS_SUCCESS.to_owned(), affected, None),
            Ok(Err(error)) => (JOB_STATUS_FAILURE.to_owned(), 0, Some(error)),
            Err(_) => (
                JOB_STATUS_FAILURE.to_owned(),
                0,
                Some("job panicked".to_owned()),
            ),
        };
        let duration = start.elapsed();
        let finished = started + chrono::Duration::from_std(duration).unwrap_or_default();
        let run = JobRun {
            id: 0,
            job_id: id.to_owned(),
            started_at: started.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            finished_at: Some(finished.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)),
            status,
            error_message: error,
            records_affected: affected,
            duration_ms: Some(duration.as_millis().min(i64::MAX as u128) as i64),
        };
        let _ = self.store.record_run(run);
        let _ = self
            .store
            .prune_runs(id, 100, started - chrono::Duration::days(30));
    }

    fn release(&self, id: &str) {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .running
            .remove(id);
    }
}

pub fn env_enabled(flag: &str, default_when_unset: bool) -> bool {
    if flag.is_empty() {
        return true;
    }
    match std::env::var(flag) {
        Err(std::env::VarError::NotPresent) => default_when_unset,
        Err(std::env::VarError::NotUnicode(_)) => false,
        Ok(value) => matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        ),
    }
}
