use super::super::test_support::{call, test_state};
use axum::http::StatusCode;
use serde_json::Value;

// go: internal/handlers/dashboard/database_maintenance_test.go::TestHandleDatabaseMaintenance
#[tokio::test]
async fn api2_database_maintenance() {
    let (_file, state) = test_state();
    let (status, stats) = call(&state, "GET", "/api/settings/database/stats", None).await;
    assert_eq!(status, StatusCode::OK, "{stats}");
    assert!(stats.get("databaseSizeBytes").is_some(), "{stats}");
    assert!(
        stats.get("usageHistoryOldestTimestamp").is_some(),
        "{stats}"
    );

    let (status, prune) = call(&state, "POST", "/api/settings/database/prune", None).await;
    assert_eq!(status, StatusCode::OK, "{prune}");
    let (status, vacuum) = call(&state, "POST", "/api/settings/database/vacuum", None).await;
    assert_eq!(status, StatusCode::OK, "{vacuum}");
    let (status, dry) = call(
        &state,
        "POST",
        "/api/settings/database/prune-usage?dryRun=1&days=30",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{dry}");
    assert_eq!(dry["dryRun"], true);
    let (status, applied) = call(
        &state,
        "POST",
        "/api/settings/database/prune-usage",
        Some(r#"{"days":30}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{applied}");
    assert_eq!(applied["success"], true);
    assert_eq!(applied["dryRun"], false);
    let (status, invalid): (StatusCode, Value) = call(
        &state,
        "POST",
        "/api/settings/database/prune-usage?days=-1",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{invalid}");
}

#[tokio::test]
async fn a_vacuum_takes_its_turn_behind_the_queued_usage_writes() {
    let (_file, state) = test_state();
    let (go, wait) = std::sync::mpsc::channel::<()>();
    state.chat.usage_writer.defer(move |_| {
        let _ = wait.recv();
    });
    let vacuum = call(&state, "POST", "/api/settings/database/vacuum", None);
    tokio::pin!(vacuum);
    let early = tokio::time::timeout(std::time::Duration::from_millis(300), &mut vacuum).await;
    assert!(early.is_err(), "it ran beside a usage write: {early:?}");
    go.send(()).expect("writer");
    let (status, body) = vacuum.await;
    assert_eq!(status, StatusCode::OK, "{body}");
}
