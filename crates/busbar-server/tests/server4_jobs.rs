use std::{fs, time::Duration};

use serde_json::{Value, json};
use tower::ServiceExt;

fn app_state(directory: &std::path::Path) -> busbar_server::AppState {
    busbar_server::AppState::open(busbar_server::Config {
        port: 0,
        data_dir: directory.to_owned(),
        jwt_secret: Some("server4-jobs-jwt-secret".into()),
        ..busbar_server::Config::default()
    })
    .expect("application state")
}

#[tokio::test]
async fn daily_backup_exports_restorable_database_and_honors_disable() {
    let source_dir = tempfile::tempdir().expect("source data dir");
    let state = app_state(source_dir.path());
    state.repo.update_settings_raw(&json!({"autoBackupEnabled": true, "autoBackupKeep": 7}).as_object().unwrap().clone()).expect("enable backups");
    state.repo.create_provider_connection(
        "backup-provider",
        "deepseek",
        "apikey",
        "Backup provider",
        Some(1),
        &json!({"apiKey": "backup-secret", "baseUrl": "http://127.0.0.1:9999"}).as_object().unwrap().clone(),
    ).expect("provider connection");
    state.repo.create_api_key(busbar_db::repo::CreateApiKeyParams {
        id: "backup-key".into(),
        key: "sk-backup-key".into(),
        name: Some("backup key".into()),
        machine_id: None,
        key_display: None,
        token_quota: 0,
        context_limit: 0,
    }).expect("api key");

    let backup_dir = source_dir.path().join("backups");
    let backup_job = busbar_server::jobs::backup::start_with_interval(state.clone(), Duration::from_millis(25));
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if fs::read_dir(&backup_dir).is_ok_and(|entries| entries.flatten().any(|entry| entry.file_name().to_string_lossy().starts_with("busbar-daily-"))) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.expect("scheduled backup runs");
    state.request_stop();
    tokio::time::timeout(Duration::from_secs(1), backup_job).await.expect("scheduled backup stops").expect("backup join");
    let mut backups = fs::read_dir(&backup_dir).expect("backup dir").map(Result::unwrap).collect::<Vec<_>>();
    backups.retain(|entry| entry.file_name().to_string_lossy().starts_with("busbar-daily-"));
    assert_eq!(backups.len(), 1, "one daily snapshot");
    let bytes = fs::read(backups[0].path()).expect("backup bytes");
    let exported: Value = serde_json::from_slice(&bytes).expect("backup JSON");
    assert_eq!(exported["providerConnections"].as_array().map(Vec::len), Some(1));
    assert_eq!(exported["apiKeys"].as_array().map(Vec::len), Some(1));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(backups[0].path()).unwrap().permissions().mode() & 0o777, 0o600);
    }

    let restored_dir = tempfile::tempdir().expect("restore data dir");
    let restored = app_state(restored_dir.path());
    let req = axum::http::Request::builder()
        .method("POST")
        .uri("/api/settings/database")
        .header(busbar_auth::CLI_TOKEN_HEADER, restored.auth.cli_token.as_ref())
        .header("content-type", "application/json")
        .body(axum::body::Body::from(bytes))
        .expect("restore request");
    let api_state = <busbar_api::ApiState as axum::extract::FromRef<busbar_server::AppState>>::from_ref(&restored);
    let response = busbar_api::routes()
        .dashboard
        .with_state(api_state)
        .oneshot(req)
        .await
        .expect("restore response");
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    assert_eq!(state.repo.get_provider_connections("", false).unwrap().len(), restored.repo.get_provider_connections("", false).unwrap().len());
    assert_eq!(state.repo.get_api_keys().unwrap().len(), restored.repo.get_api_keys().unwrap().len());

    state.repo.update_settings_raw(&json!({"autoBackupEnabled": false}).as_object().unwrap().clone()).expect("disable backups");
    busbar_server::jobs::backup::backup_pass(&state).await.expect("disabled backup pass");
    let count = fs::read_dir(&backup_dir).unwrap().count();
    assert_eq!(count, 1, "disabled job writes no backup");
}

#[tokio::test]
async fn disabled_backup_worker_stops_without_writing() {
    let dir = tempfile::tempdir().expect("data dir");
    let state = app_state(dir.path());
    state.repo.update_settings_raw(&json!({"autoBackupEnabled": false}).as_object().unwrap().clone()).expect("disable backup");
    let backup_job = busbar_server::jobs::backup::start_with_interval(state.clone(), Duration::from_millis(10));
    tokio::time::sleep(Duration::from_millis(40)).await;
    state.request_stop();
    tokio::time::timeout(Duration::from_secs(1), backup_job).await.expect("disabled backup stops").expect("backup join");
    assert!(!dir.path().join("backups").exists(), "disabled backup creates no backup directory");
}

// go: internal/handlers/dashboard/settings_backup_import_test.go::TestImportDatabase_TakesSafetySnapshotBeforeWipe
#[tokio::test]
async fn database_import_takes_restorable_pre_import_safety_snapshot() {
    let directory = tempfile::tempdir().expect("source data dir");
    let state = app_state(directory.path());
    state.repo.create_provider_connection(
        "before-import",
        "deepseek",
        "apikey",
        "Before import",
        Some(1),
        &json!({"apiKey":"before-import-secret"}).as_object().unwrap().clone(),
    ).expect("seed provider connection");

    let imported = json!({
        "settings": {}, "providerConnections": [], "providerNodes": [], "proxyPools": [],
        "apiKeys": [], "combos": [], "modelAliases": {}, "customModels": [],
        "mitmAlias": {}, "pricing": {}, "modelGroups": []
    });
    let request = axum::http::Request::builder()
        .method("POST")
        .uri("/api/settings/database")
        .header(busbar_auth::CLI_TOKEN_HEADER, state.auth.cli_token.as_ref())
        .header("content-type", "application/json")
        .body(axum::body::Body::from(imported.to_string()))
        .expect("import request");
    let api_state = <busbar_api::ApiState as axum::extract::FromRef<busbar_server::AppState>>::from_ref(&state);
    let response = busbar_api::routes().dashboard.with_state(api_state).oneshot(request).await.expect("import response");
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    assert!(state.repo.get_provider_connections("", false).unwrap().is_empty());

    let backup_dir = directory.path().join("backups");
    let snapshots = fs::read_dir(&backup_dir).expect("backup dir")
        .map(Result::unwrap)
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("busbar-safety-"))
        .collect::<Vec<_>>();
    assert_eq!(snapshots.len(), 1, "one safety snapshot per import");
    let bytes = fs::read(snapshots[0].path()).expect("safety snapshot bytes");
    let payload: Value = serde_json::from_slice(&bytes).expect("snapshot JSON");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(snapshots[0].path()).unwrap().permissions().mode() & 0o777, 0o600);
    }
    assert!(payload["providerConnections"].as_array().unwrap().iter().any(|row| row["id"] == "before-import"));

    let restore_dir = tempfile::tempdir().expect("restore data dir");
    let restored = app_state(restore_dir.path());
    let request = axum::http::Request::builder()
        .method("POST")
        .uri("/api/settings/database")
        .header(busbar_auth::CLI_TOKEN_HEADER, restored.auth.cli_token.as_ref())
        .header("content-type", "application/json")
        .body(axum::body::Body::from(bytes))
        .expect("restore request");
    let api_state = <busbar_api::ApiState as axum::extract::FromRef<busbar_server::AppState>>::from_ref(&restored);
    let response = busbar_api::routes().dashboard.with_state(api_state).oneshot(request).await.expect("restore response");
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    let restored_connections = restored.repo.get_provider_connections("", false).unwrap();
    assert_eq!(restored_connections.len(), 1);
    assert_eq!(restored_connections[0].id, "before-import");
}

// Rust equivalent of the Go failure case: a file at `backups` blocks the snapshot directory.
#[tokio::test]
async fn database_import_refuses_when_safety_snapshot_cannot_be_written() {
    let directory = tempfile::tempdir().expect("source data dir");
    let backups = directory.path().join("backups");
    fs::write(&backups, b"not a directory").expect("block backup directory");
    let state = app_state(directory.path());
    state.repo.create_provider_connection(
        "kept-on-failure",
        "deepseek",
        "apikey",
        "Existing connection",
        Some(1),
        &json!({"apiKey":"existing-secret"}).as_object().unwrap().clone(),
    ).expect("seed provider connection");
    state.repo.update_settings_raw(&json!({"appName":"unchanged"}).as_object().unwrap().clone()).expect("seed setting");
    let before_settings = state.repo.get_settings_raw().unwrap();
    let before = state.repo.get_provider_connections("", false).unwrap()
        .into_iter().map(|connection| connection.id).collect::<Vec<_>>();

    let request = axum::http::Request::builder()
        .method("POST")
        .uri("/api/settings/database")
        .header(busbar_auth::CLI_TOKEN_HEADER, state.auth.cli_token.as_ref())
        .header("content-type", "application/json")
        .body(axum::body::Body::from(json!({"settings":{"appName":"changed"},"providerConnections":[]}).to_string()))
        .expect("import request");
    let api_state = <busbar_api::ApiState as axum::extract::FromRef<busbar_server::AppState>>::from_ref(&state);
    let response = busbar_api::routes().dashboard.with_state(api_state).oneshot(request).await.expect("import response");
    assert_eq!(response.status(), axum::http::StatusCode::INTERNAL_SERVER_ERROR);
    let body = axum::body::to_bytes(response.into_body(), 1024).await.expect("response body");
    assert_eq!(serde_json::from_slice::<Value>(&body).unwrap(), json!({"error":"Failed to write safety snapshot"}));
    let after = state.repo.get_provider_connections("", false).unwrap()
        .into_iter().map(|connection| connection.id).collect::<Vec<_>>();
    assert_eq!(after, before);
    assert_eq!(state.repo.get_settings_raw().unwrap(), before_settings);
}

// go: internal/handlers/dashboard/settings_backup_test.go::TestDailySnapshotsKeepConfiguredCount
#[tokio::test]
async fn snapshot_retention_prunes_only_old_matching_daily_files() {
    let directory = tempfile::tempdir().expect("backup dir");
    let snapshots = directory.path();
    for name in [
        "busbar-daily-19990101T000000.000000000.json",
        "busbar-daily-19990102T000000.000000000.json",
        "busbar-daily-19990103T000000.000000000.json",
        "busbar-safety-19990101T000000.000000000.json",
        "busbar-daily-notes.json",
        "unrelated.json",
    ] {
        fs::write(snapshots.join(name), b"{}").expect("seed snapshot file");
    }
    tokio::task::spawn_blocking({
        let snapshots = snapshots.to_owned();
        move || busbar_api::system::snapshot::write_snapshot(&snapshots, "busbar-daily-", &json!({"current":true}), 2)
    }).await.expect("snapshot task").expect("write snapshot");

    let names = fs::read_dir(snapshots).expect("snapshot dir")
        .map(Result::unwrap)
        .map(|entry| entry.file_name().into_string().unwrap())
        .collect::<std::collections::BTreeSet<_>>();
    assert!(!names.contains("busbar-daily-19990101T000000.000000000.json"));
    assert!(!names.contains("busbar-daily-19990102T000000.000000000.json"));
    assert!(names.contains("busbar-daily-19990103T000000.000000000.json"));
    assert_eq!(names.iter().filter(|name| name.starts_with("busbar-daily-") && name.ends_with(".json") && name.contains('T')).count(), 2);
    assert!(names.contains("busbar-safety-19990101T000000.000000000.json"));
    assert!(names.contains("busbar-daily-notes.json"));
    assert!(names.contains("unrelated.json"));
}

#[tokio::test]
async fn health_reports_stall_values() {
    let dir = tempfile::tempdir().expect("data dir");
    let state = app_state(dir.path());
    busbar_server::jobs::stall::start(&state);
    let response = busbar_server::build_router(state.clone())
        .oneshot(axum::http::Request::get("/health").body(axum::body::Body::empty()).unwrap())
        .await
        .expect("health response");
    let body = axum::body::to_bytes(response.into_body(), 1024).await.expect("health body");
    let payload: Value = serde_json::from_slice(&body).expect("health json");
    assert!(payload["stall"]["count"].as_u64().is_some());
    assert!(payload["stall"]["maxMs"].as_u64().is_some());
    state.request_stop();
}

