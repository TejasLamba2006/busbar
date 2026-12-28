use std::{sync::Arc, time::Duration};

use busbar_db::repo::{JobRow, JobRunRow, Repo};
use busbar_policy::jobregistry::{
    DEFAULT_TICK_INTERVAL, JOB_TYPE_INTERVAL, JobDef, JobRecord, JobRegistry, JobRun, JobStore,
};

use crate::AppState;

const JOB_ID: &str = "auto_backup";
const INTERVAL: Duration = Duration::from_secs(60 * 60);

/// Go `repoJobs`: the registry persists its jobs and runs through the repository.
pub struct RepoJobs(pub Arc<Repo>);

fn record_of(row: JobRow) -> JobRecord {
    JobRecord {
        id: row.id,
        job_type: row.job_type,
        cron: row.cron,
        interval_ms: row.interval_ms.and_then(|ms| u64::try_from(ms).ok()),
        enabled: row.enabled,
        env_flag: row.env_flag,
        config: serde_json::from_str(&row.config).unwrap_or_else(|_| serde_json::json!({})),
        created_at: row.created_at,
        updated_at: row.updated_at,
    }
}

impl JobStore for RepoJobs {
    fn upsert_job(&self, record: JobRecord) -> Result<(), String> {
        self.0
            .upsert_job(&JobRow {
                id: record.id,
                job_type: record.job_type,
                cron: record.cron,
                interval_ms: record.interval_ms.and_then(|ms| i64::try_from(ms).ok()),
                enabled: record.enabled,
                env_flag: record.env_flag,
                config: record.config.to_string(),
                created_at: record.created_at,
                updated_at: record.updated_at,
            })
            .map_err(|e| e.to_string())
    }

    fn get_job(&self, id: &str) -> Result<Option<JobRecord>, String> {
        self.0.get_job(id).map(|row| row.map(record_of)).map_err(|e| e.to_string())
    }

    fn record_run(&self, run: JobRun) -> Result<(), String> {
        self.0
            .record_job_run(&JobRunRow {
                id: run.id,
                job_id: run.job_id,
                started_at: run.started_at,
                finished_at: run.finished_at,
                status: run.status,
                error_message: run.error_message,
                records_affected: run.records_affected,
                duration_ms: run.duration_ms,
            })
            .map_err(|e| e.to_string())
    }

    fn prune_runs(
        &self,
        id: &str,
        max_runs: usize,
        older_than: chrono::DateTime<chrono::Utc>,
    ) -> Result<(), String> {
        let cutoff = older_than.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        self.0.prune_job_runs(id, max_runs, &cutoff).map_err(|e| e.to_string())
    }
}

/// Go `StartJobRegistry`: the registry with the auto-backup registered, so `GET /api/jobs` shows
/// its schedule and last run, and the operator's enable toggle (re-read every tick) stops and
/// starts it. Needs a tokio runtime: the handler drives the async export from the tick thread.
fn registry(state: &AppState, interval: Duration) -> Result<Arc<JobRegistry>, String> {
    let mut registry = JobRegistry::new(Arc::new(RepoJobs(state.repo.clone())));
    registry.interval = interval.min(DEFAULT_TICK_INTERVAL);
    let runtime = tokio::runtime::Handle::current();
    let job_state = state.clone();
    registry.register(JobDef {
        id: JOB_ID.into(),
        job_type: JOB_TYPE_INTERVAL.into(),
        cron: None,
        interval,
        env_flag: None,
        config: serde_json::json!({}),
        handler: Arc::new(move || runtime.block_on(backup_pass_inner(&job_state))),
    })?;
    Ok(Arc::new(registry))
}

pub(crate) fn start(state: &AppState) {
    start_with_interval(state.clone(), INTERVAL);
}

pub fn start_with_interval(state: AppState, interval: Duration) -> tokio::task::JoinHandle<()> {
    let mut shutdown = state.shutdown.subscribe();
    tokio::spawn(async move {
        let registry = match registry(&state, interval) {
            Ok(registry) => registry,
            Err(error) => {
                tracing::warn!(%error, tag = "dashboard", job = JOB_ID, "job registration failed");
                return;
            }
        };
        let (stop, stopped) = tokio::sync::watch::channel(false);
        let run = registry.run(stopped);
        tokio::pin!(run);
        tokio::select! {
            _ = &mut run => {}
            _ = shutdown.recv() => {
                let _ = stop.send(true);
                run.await;
            }
        }
    })
}

#[doc(hidden)]
pub async fn backup_pass(state: &AppState) -> Result<(), String> {
    // One registry tick: the job is due on its first tick, unless the operator disabled it.
    let registry = registry(state, INTERVAL)?;
    let ticked = tokio::task::spawn_blocking(move || registry.tick()).await;
    ticked.map_err(|error| error.to_string())?;
    let run = state.repo.latest_job_run(JOB_ID).map_err(|error| error.to_string())?;
    match run {
        Some(run) if run.status == "failure" => Err(run.error_message.unwrap_or_default()),
        _ => Ok(()),
    }
}

/// Go `RunAutoBackupPass`: the daily snapshot with its once-a-day, retention and import-lock rules.
async fn backup_pass_inner(state: &AppState) -> Result<i64, String> {
    let api_state = <busbar_api::ApiState as axum::extract::FromRef<AppState>>::from_ref(state);
    busbar_api::system::auto_backup_pass(&api_state)
        .await
        .map(|records| records as i64)
}

