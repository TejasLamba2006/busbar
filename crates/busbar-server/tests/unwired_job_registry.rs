use axum::{body::Body, http::Request};
use serde_json::Value;
use tower::ServiceExt;

// go: internal/handlers/dashboard/jobs_test.go::TestJobsHandlerContract
#[tokio::test]
async fn backup_pass_records_run_visible_from_jobs_route() {
    let directory = tempfile::tempdir().expect("data dir");
    let state = busbar_server::AppState::open(busbar_server::Config {
        port: 0,
        data_dir: directory.path().to_owned(),
        jwt_secret: Some("jobs-test-secret".into()),
        initial_password: None,
        ..busbar_server::Config::default()
    })
    .expect("app state");
    state
        .repo
        .update_settings_raw(
            &serde_json::from_value(serde_json::json!({
                "autoBackupEnabled": true,
                "autoBackupKeep": 7
            }))
            .expect("settings map"),
        )
        .expect("enable backup");

    busbar_server::jobs::backup::backup_pass(&state)
        .await
        .expect("one backup pass");
    let job = state.repo.get_job("auto_backup").expect("job read").expect("registered job");
    assert!(job.enabled);
    assert_eq!(job.interval_ms, Some(3_600_000));
    let run = state
        .repo
        .latest_job_run("auto_backup")
        .expect("run read")
        .expect("recorded run");
    assert_eq!(run.status, "success");
    assert_eq!(run.records_affected, 1);
    assert!(run.finished_at.is_some());
    assert!(run.duration_ms.is_some());

    let response = busbar_server::build_router(state.clone())
        .oneshot(
            Request::get("/api/jobs")
                .header(busbar_auth::CLI_TOKEN_HEADER, state.auth.cli_token.as_ref())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("jobs route response");
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 4096)
        .await
        .expect("jobs response body");
    let payload: Value = serde_json::from_slice(&bytes).expect("jobs response JSON");
    let backup = payload["data"]
        .as_array()
        .expect("jobs array")
        .iter()
        .find(|job| job["id"] == "auto_backup")
        .expect("backup job entry");
    assert_eq!(backup["intervalMs"], 3_600_000);
    assert_eq!(backup["lastRun"]["status"], "success");
    assert_eq!(backup["lastRun"]["recordsAffected"], 1);

}
