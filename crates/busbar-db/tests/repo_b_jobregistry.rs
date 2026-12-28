use busbar_db::{
    Db,
    repo::{JobRow, JobRunRow, Repo},
    schema,
};
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("jobs.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

#[test]
fn test_job_upsert_preserves_enabled_and_created_at() {
    let (_dir, repo) = setup();
    let cron = "0 7 * * *".to_owned();
    repo.upsert_job(&JobRow {
        id: "warmup".into(),
        job_type: "cron".into(),
        cron: Some(cron.clone()),
        enabled: true,
        config: "{}".into(),
        created_at: "2026-01-01T00:00:00Z".into(),
        updated_at: "2026-01-01T00:00:00Z".into(),
        ..Default::default()
    })
    .expect("register job");
    repo.upsert_job(&JobRow {
        id: "warmup".into(),
        job_type: "cron".into(),
        cron: Some(cron),
        enabled: true,
        config: r#"{"timezone":"UTC"}"#.into(),
        created_at: "2099-01-01T00:00:00Z".into(),
        updated_at: "2026-03-15T09:00:00Z".into(),
        ..Default::default()
    })
    .expect("reregister job");
    let got = repo
        .get_job("warmup")
        .expect("get job")
        .expect("job exists");
    assert!(got.enabled);
    assert_eq!(got.created_at, "2026-01-01T00:00:00Z");
    assert_eq!(got.config, r#"{"timezone":"UTC"}"#);
    assert_eq!(got.updated_at, "2026-03-15T09:00:00Z");
}

#[test]
fn test_job_upsert_disabled_stays_disabled() {
    let (_dir, repo) = setup();
    repo.upsert_job(&JobRow {
        id: "sweep".into(),
        job_type: "interval".into(),
        interval_ms: Some(60_000),
        enabled: true,
        config: "{}".into(),
        ..Default::default()
    })
    .expect("register job");
    repo.update_job_enabled("sweep", false)
        .expect("disable job");
    repo.upsert_job(&JobRow {
        id: "sweep".into(),
        job_type: "interval".into(),
        interval_ms: Some(60_000),
        enabled: true,
        config: "{}".into(),
        updated_at: "2026-03-15T09:00:00Z".into(),
        ..Default::default()
    })
    .expect("reregister job");
    assert!(
        !repo
            .get_job("sweep")
            .expect("get job")
            .expect("row exists")
            .enabled
    );
}

#[test]
fn test_job_runs_record_latest_and_prune() {
    let (_dir, repo) = setup();
    let duration = 5000;
    repo.record_job_run(&JobRunRow {
        job_id: "sweep".into(),
        started_at: "2026-03-15T09:00:00Z".into(),
        finished_at: Some("2026-03-15T09:00:05Z".into()),
        status: "success".into(),
        records_affected: 2,
        duration_ms: Some(duration),
        ..Default::default()
    })
    .expect("record run");
    repo.record_job_run(&JobRunRow {
        job_id: "sweep".into(),
        started_at: "2026-03-15T09:10:00Z".into(),
        finished_at: Some("2026-03-15T09:10:02Z".into()),
        status: "failure".into(),
        error_message: Some("upstream refused".into()),
        records_affected: 0,
        duration_ms: Some(duration),
        ..Default::default()
    })
    .expect("record failure");
    let latest = repo
        .latest_job_run("sweep")
        .expect("latest run")
        .expect("run exists");
    assert_eq!(latest.status, "failure");
    assert_eq!(latest.error_message.as_deref(), Some("upstream refused"));
    assert_ne!(latest.id, 0);
    assert!(
        repo.latest_job_run("never_ran")
            .expect("missing latest run")
            .is_none()
    );
    for index in 0..150 {
        let minute = index % 60;
        let started = format!("2026-03-01T00:{minute:02}:00Z");
        repo.record_job_run(&JobRunRow {
            job_id: "noisy".into(),
            started_at: started.clone(),
            finished_at: Some(started),
            status: "success".into(),
            ..Default::default()
        })
        .expect("record noisy run");
    }
    repo.prune_job_runs("noisy", 100, "2099-01-01T00:00:00Z")
        .expect("prune old runs");
    let count = repo
        .db()
        .with(|conn| {
            conn.query_row(
                "SELECT COUNT(1) FROM job_runs WHERE job_id='noisy'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .map_err(|error| busbar_db::Error::Db(error.to_string()))
        })
        .expect("count noisy runs");
    assert_eq!(count, 100);
    assert!(
        repo.latest_job_run("sweep")
            .expect("sweep run remains")
            .is_some()
    );
}
