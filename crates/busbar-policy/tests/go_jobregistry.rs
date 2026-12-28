use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, TimeZone, Utc};
use busbar_policy::jobregistry::{
    JOB_STATUS_FAILURE, JOB_STATUS_SUCCESS, JOB_TYPE_CRON, JOB_TYPE_INTERVAL, JobDef, JobRecord,
    JobRegistry, JobRun, JobStore, env_enabled,
};
use serde_json::json;

#[derive(Default)]
struct Store {
    records: Mutex<HashMap<String, JobRecord>>,
    runs: Mutex<Vec<JobRun>>,
    pruned: Mutex<Vec<String>>,
    fail_upsert: bool,
}
impl JobStore for Store {
    fn upsert_job(&self, record: JobRecord) -> Result<(), String> {
        if self.fail_upsert {
            return Err("upsert failed".into());
        }
        self.records
            .lock()
            .unwrap()
            .insert(record.id.clone(), record);
        Ok(())
    }
    fn get_job(&self, id: &str) -> Result<Option<JobRecord>, String> {
        Ok(self.records.lock().unwrap().get(id).cloned())
    }
    fn record_run(&self, run: JobRun) -> Result<(), String> {
        self.runs.lock().unwrap().push(run);
        Ok(())
    }
    fn prune_runs(&self, id: &str, _: usize, _: DateTime<Utc>) -> Result<(), String> {
        self.pruned.lock().unwrap().push(id.to_owned());
        Ok(())
    }
}

fn instant() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 3, 15, 9, 0, 0).unwrap()
}
fn registry(store: Arc<Store>) -> JobRegistry {
    JobRegistry::with_clock(store, Arc::new(instant))
}
fn interval_job(
    id: &str,
    interval: Duration,
    handler: impl Fn() -> Result<i64, String> + Send + Sync + 'static,
) -> JobDef {
    JobDef {
        id: id.into(),
        job_type: JOB_TYPE_INTERVAL.into(),
        cron: None,
        interval,
        env_flag: None,
        config: json!({}),
        handler: Arc::new(handler),
    }
}

// go: internal/schedule/jobregistry_test.go::TestJobRegistryIntervalJobFiresOnFirstTickAndAfterInterval
#[test]
fn interval_job_fires_on_first_tick() {
    let store = Arc::new(Store::default());
    let registry = registry(store.clone());
    registry
        .register(interval_job("job", Duration::from_secs(60), || Ok(3)))
        .unwrap();
    registry.tick();
    registry.tick();
    let runs = store.runs.lock().unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(
        (runs[0].status.as_str(), runs[0].records_affected),
        (JOB_STATUS_SUCCESS, 3)
    );
    assert!(runs[0].finished_at.is_some() && runs[0].duration_ms.is_some());
}

// go: internal/schedule/jobregistry_test.go::TestJobRegistryRunJobGuardsReEntrancy
#[test]
fn run_guard_prevents_reentry() {
    let store = Arc::new(Store::default());
    let registry = Arc::new(registry(store.clone()));
    let recursive = Arc::clone(&registry);
    registry
        .register(interval_job("job", Duration::from_secs(60), move || {
            recursive.tick();
            Ok(0)
        }))
        .unwrap();
    registry.tick();
    assert_eq!(store.runs.lock().unwrap().len(), 1);
}

// go: internal/schedule/jobregistry_test.go::TestJobRegistryCronJobFiresOncePerMinute
#[test]
fn cron_job_fires_once_per_minute() {
    let store = Arc::new(Store::default());
    let registry = registry(store.clone());
    registry
        .register(JobDef {
            id: "cron".into(),
            job_type: JOB_TYPE_CRON.into(),
            cron: Some("0 9 * * *".into()),
            interval: Duration::ZERO,
            env_flag: None,
            config: json!({}),
            handler: Arc::new(|| Ok(0)),
        })
        .unwrap();
    registry.tick();
    registry.tick();
    assert_eq!(store.runs.lock().unwrap().len(), 1);
}

// go: internal/schedule/jobregistry_test.go::TestJobRegistryCronJobNeverFiresOnInvalidExpression
#[test]
fn invalid_cron_does_not_fire() {
    let store = Arc::new(Store::default());
    let registry = registry(store.clone());
    registry
        .register(JobDef {
            id: "bad".into(),
            job_type: JOB_TYPE_CRON.into(),
            cron: Some("banana * * * *".into()),
            interval: Duration::ZERO,
            env_flag: None,
            config: json!({}),
            handler: Arc::new(|| Ok(0)),
        })
        .unwrap();
    registry.tick();
    assert!(store.runs.lock().unwrap().is_empty());
}

// go: internal/schedule/jobregistry_test.go::TestJobRegistryRecordsFailureWithError
#[test]
fn records_handler_failure() {
    let store = Arc::new(Store::default());
    let registry = registry(store.clone());
    registry
        .register(interval_job("job", Duration::from_secs(60), || {
            Err("upstream refused".into())
        }))
        .unwrap();
    registry.tick();
    let runs = store.runs.lock().unwrap();
    assert_eq!(runs[0].status, JOB_STATUS_FAILURE);
    assert_eq!(runs[0].error_message.as_deref(), Some("upstream refused"));
}

// go: internal/schedule/jobregistry_test.go::TestJobRegistryDisabledJobNeverFires
#[test]
fn registration_preserves_disabled_state_and_created_time() {
    let store = Arc::new(Store::default());
    store.records.lock().unwrap().insert(
        "job".into(),
        JobRecord {
            id: "job".into(),
            job_type: JOB_TYPE_INTERVAL.into(),
            cron: None,
            interval_ms: Some(1000),
            enabled: false,
            env_flag: None,
            config: json!({}),
            created_at: "2026-01-01T00:00:00Z".into(),
            updated_at: String::new(),
        },
    );
    let registry = registry(store.clone());
    registry
        .register(interval_job("job", Duration::from_secs(60), || Ok(0)))
        .unwrap();
    registry.tick();
    let record = store.records.lock().unwrap().get("job").unwrap().clone();
    assert!(!record.enabled);
    assert_eq!(record.created_at, "2026-01-01T00:00:00Z");
    assert!(store.runs.lock().unwrap().is_empty());
}

// go: internal/schedule/jobregistry_test.go::TestJobRegistryEnvEnabled
#[test]
fn env_flag_truthy_values() {
    for (value, expected) in [
        ("1", true),
        ("true", true),
        ("TRUE", true),
        (" yes ", true),
        ("on", true),
        ("0", false),
        ("false", false),
        ("no", false),
        ("off", false),
        ("banana", false),
    ] {
        unsafe {
            std::env::set_var("NR_POLICY_JOB_GATE_TEST", value);
        }
        assert_eq!(
            env_enabled("NR_POLICY_JOB_GATE_TEST", true),
            expected,
            "{value}"
        );
    }
    unsafe {
        std::env::remove_var("NR_POLICY_JOB_GATE_TEST");
    }
    assert!(env_enabled("", false));
}

// go: internal/schedule/jobregistry_test.go::TestJobRegistryEnvFlagGatesTheRun
#[test]
fn job_flag_gate_and_config_default() {
    let store = Arc::new(Store::default());
    let registry = registry(store.clone());
    registry
        .register(JobDef {
            id: "gate".into(),
            job_type: JOB_TYPE_INTERVAL.into(),
            cron: None,
            interval: Duration::from_secs(1),
            env_flag: Some("NR_POLICY_UNSET_GATE".into()),
            config: json!({"envDefault":false}),
            handler: Arc::new(|| Ok(0)),
        })
        .unwrap();
    registry.tick();
    assert!(store.runs.lock().unwrap().is_empty());
}

// go: internal/schedule/jobregistry_test.go::TestJobRegistryPrunesRunsAfterEachRun
#[test]
fn prunes_after_run() {
    let store = Arc::new(Store::default());
    let registry = registry(store.clone());
    registry
        .register(interval_job("job", Duration::from_secs(60), || Ok(0)))
        .unwrap();
    registry.tick();
    assert_eq!(*store.pruned.lock().unwrap(), ["job"]);
}

// go: internal/schedule/jobregistry_test.go::TestJobRegistryUpsertErrorSurfaces
#[test]
fn upsert_error_surfaces() {
    let store = Arc::new(Store {
        fail_upsert: true,
        ..Store::default()
    });
    assert!(
        registry(store)
            .register(interval_job("job", Duration::from_secs(1), || Ok(0)))
            .is_err()
    );
}

// go: internal/schedule/jobregistry_test.go::TestJobRegisterRejectsUnknownType
#[test]
fn rejects_unknown_job_type() {
    let store = Arc::new(Store::default());
    let mut job = interval_job("job", Duration::from_secs(1), || Ok(0));
    job.job_type = "yearly".into();
    assert!(registry(store).register(job).is_err());
}

// go: internal/schedule/jobregistry_test.go::TestJobRecordDTOWhitelist
#[test]
fn job_record_wire_shape() {
    let record = JobRecord {
        id: "warmup".into(),
        job_type: JOB_TYPE_CRON.into(),
        cron: Some("0 7 * * *".into()),
        interval_ms: None,
        enabled: true,
        env_flag: None,
        config: json!({"timezone":"UTC"}),
        created_at: "2026-03-15T09:00:00Z".into(),
        updated_at: "2026-03-15T09:00:00Z".into(),
    };
    assert_eq!(
        serde_json::to_string(&record).unwrap(),
        r#"{"id":"warmup","type":"cron","cron":"0 7 * * *","intervalMs":null,"enabled":true,"envFlag":null,"config":{"timezone":"UTC"},"createdAt":"2026-03-15T09:00:00Z","updatedAt":"2026-03-15T09:00:00Z"}"#
    );
}

// go: internal/schedule/jobregistry_test.go::TestJobRunDTOShape
#[test]
fn job_run_wire_shape() {
    let run = JobRun {
        id: 1,
        job_id: "sweep".into(),
        started_at: "2026-03-15T09:00:00Z".into(),
        finished_at: Some("2026-03-15T09:00:05Z".into()),
        status: JOB_STATUS_SUCCESS.into(),
        error_message: None,
        records_affected: 2,
        duration_ms: Some(5000),
    };
    assert_eq!(
        serde_json::to_string(&run).unwrap(),
        r#"{"id":1,"jobId":"sweep","startedAt":"2026-03-15T09:00:00Z","finishedAt":"2026-03-15T09:00:05Z","status":"success","errorMessage":null,"recordsAffected":2,"durationMs":5000}"#
    );
}

// go: internal/schedule/jobregistry_test.go::TestJobRegistryRunStopsOnCancelledContext
#[tokio::test]
async fn job_registry_run_stops_when_cancelled() {
    let mut reg = registry(Arc::new(Store::default()));
    reg.interval = Duration::from_millis(1);
    let ticks = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let t = ticks.clone();
    reg.register(interval_job("sweep", Duration::from_millis(1), move || {
        t.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(0)
    }))
    .unwrap();
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    let handle = tokio::spawn(Arc::new(reg).run(stop_rx));
    tokio::time::sleep(Duration::from_millis(50)).await;
    stop_tx.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(2), handle)
        .await
        .expect("run did not return after cancel")
        .unwrap();
    assert!(
        ticks.load(std::sync::atomic::Ordering::SeqCst) >= 1,
        "the boot tick must run"
    );
}
