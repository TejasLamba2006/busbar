//! `GET /api/jobs` lists the auto-backup from boot, and the stored enable toggle really stops and
//! starts the running job (Go: the registry runs it; the toggle is re-read every tick).

use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tower::ServiceExt;

async fn latest_run_id(state: &busbar_server::AppState) -> Option<i64> {
    state.repo.latest_job_run("auto_backup").expect("run read").map(|run| run.id)
}

async fn wait_for(what: &str, mut ready: impl AsyncFnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !ready().await {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn stored_toggle_stops_and_starts_the_running_backup_job() {
    let dir = tempfile::tempdir().expect("data dir");
    let state = busbar_server::AppState::open(busbar_server::Config {
        port: 0,
        data_dir: dir.path().to_owned(),
        jwt_secret: Some("rowsc-jobs-jwt-secret".into()),
        ..busbar_server::Config::default()
    })
    .expect("application state");
    state
        .repo
        .update_settings_raw(json!({"autoBackupEnabled": true, "autoBackupKeep": 3}).as_object().unwrap())
        .expect("enable backups");
    let job = busbar_server::jobs::backup::start_with_interval(state.clone(), Duration::from_millis(20));

    // Registered by the registry at boot: listed before and after its first run.
    wait_for("first run", async || latest_run_id(&state).await.is_some()).await;
    let response = busbar_server::build_router(state.clone())
        .oneshot(
            axum::http::Request::get("/api/jobs")
                .header(busbar_auth::CLI_TOKEN_HEADER, state.auth.cli_token.as_ref())
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .expect("jobs route");
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 16).await.unwrap();
    let payload: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(payload["data"][0]["id"], "auto_backup", "{payload}");

    // Disabled: the loop is still alive but no new run appears.
    state.repo.update_job_enabled("auto_backup", false).expect("disable");
    tokio::time::sleep(Duration::from_millis(60)).await; // a tick may already be mid-flight
    let frozen = latest_run_id(&state).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(latest_run_id(&state).await, frozen, "a disabled job kept running");

    // Enabled again: the same loop starts it without a restart.
    state.repo.update_job_enabled("auto_backup", true).expect("enable");
    wait_for("run after re-enable", async || latest_run_id(&state).await != frozen).await;

    state.request_stop();
    tokio::time::timeout(Duration::from_secs(2), job).await.expect("job stops").expect("job join");
}
