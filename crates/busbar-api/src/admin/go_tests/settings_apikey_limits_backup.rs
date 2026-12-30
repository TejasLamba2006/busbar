use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::super::test_support::test_state;

async fn backup_call(
    state: &crate::ApiState,
    method: &str,
    uri: &str,
    body: Option<String>,
) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .header(busbar_auth::CLI_TOKEN_HEADER, state.auth.cli_token.as_ref());
    let body = match body {
        Some(body) => {
            request = request.header("content-type", "application/json");
            Body::from(body)
        }
        None => Body::empty(),
    };
    let response = crate::routes()
        .dashboard
        .with_state(state.clone())
        .oneshot(request.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn create_limited_key(state: &crate::ApiState, id: &str) {
    state
        .repo
        .create_api_key(busbar_db::repo::CreateApiKeyParams {
            id: id.into(),
            key: format!("sk-{id}-abcdefghijklmnop"),
            name: Some("backup key".into()),
            machine_id: None,
            key_display: None,
            token_quota: 0,
            context_limit: 0,
        })
        .unwrap();
}

async fn export_and_restore(state: &crate::ApiState, id: &str) -> Value {
    let (status, exported) = backup_call(state, "GET", "/api/settings/database", None).await;
    assert_eq!(status, StatusCode::OK, "{exported}");
    state.repo.delete_api_key(id).unwrap();
    let (status, restored) = backup_call(
        state,
        "POST",
        "/api/settings/database",
        Some(exported.to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{restored}");
    restored
}

// go: internal/handlers/dashboard/settings_apikey_limits_backup_test.go::TestBackupPreservesApiKeyLimits
#[tokio::test]
async fn backup_preserves_api_key_limits() {
    let (_file, state) = test_state();
    create_limited_key(&state, "bk1").await;
    state
        .repo
        .set_api_key_rate_windows("bk1", 120, 250000, 0, 0, 8)
        .unwrap();
    state
        .repo
        .set_api_key_budget("bk1", 9000000, 45000)
        .unwrap();
    export_and_restore(&state, "bk1").await;
    let key = state.repo.get_api_key_by_id("bk1").unwrap().unwrap();
    for (field, got, want) in [
        (
            "rateLimitRPM",
            key.extra["rateLimitRPM"].as_i64().unwrap(),
            120,
        ),
        (
            "rateLimitTPM",
            key.extra["rateLimitTPM"].as_i64().unwrap(),
            250000,
        ),
        (
            "rateLimitConcurrency",
            key.extra["rateLimitConcurrency"].as_i64().unwrap(),
            8,
        ),
        (
            "tokenQuota",
            key.extra["tokenQuota"].as_i64().unwrap(),
            9000000,
        ),
        (
            "queueTimeoutMs",
            key.extra["queueTimeoutMs"].as_i64().unwrap(),
            45000,
        ),
    ] {
        assert_eq!(got, want, "{field}");
    }
}

// go: internal/handlers/dashboard/settings_apikey_limits_backup_test.go::TestBackupExportIncludesApiKeyLimitKeys
#[tokio::test]
async fn backup_export_includes_api_key_limit_keys() {
    let (_file, state) = test_state();
    create_limited_key(&state, "bk2").await;
    state.repo.set_api_key_budget("bk2", 777, 1234).unwrap();
    let (status, payload) = backup_call(&state, "GET", "/api/settings/database", None).await;
    assert_eq!(status, StatusCode::OK, "{payload}");
    let rows = payload["apiKeys"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    for field in [
        "tokenQuota",
        "queueTimeoutMs",
        "rateLimitRPM",
        "rateLimitTPM",
        "rateLimitConcurrency",
    ] {
        assert!(rows[0].get(field).is_some(), "missing {field}: {}", rows[0]);
    }
}

// go: internal/handlers/dashboard/settings_apikey_limits_backup_test.go::TestBackupPreservesApiKeyPeriodBudget
#[tokio::test]
async fn backup_preserves_api_key_period_budget() {
    let (_file, state) = test_state();
    create_limited_key(&state, "bk3").await;
    state
        .repo
        .set_api_key_period_budget("bk3", 5_000_000, 1_000_000, "weekly", 75, true)
        .unwrap();
    let (status, exported) = backup_call(&state, "GET", "/api/settings/database", None).await;
    assert_eq!(status, StatusCode::OK, "{exported}");
    assert_eq!(exported["apiKeys"].as_array().unwrap().len(), 1);
    let rows = exported["apiKeys"].as_array().unwrap();
    for field in [
        "limitMicros",
        "limitTokens",
        "budgetPeriod",
        "alertPct",
        "hardCutoff",
    ] {
        assert!(rows[0].get(field).is_some(), "missing {field}: {}", rows[0]);
    }
    export_and_restore(&state, "bk3").await;
    let key = state.repo.get_api_key_by_id("bk3").unwrap().unwrap();
    assert_eq!(key.extra["limitMicros"], json!(5_000_000));
    assert_eq!(key.extra["limitTokens"], json!(1_000_000));
    assert_eq!(key.extra["budgetPeriod"], json!("weekly"));
    assert_eq!(key.extra["alertPct"], json!(75));
    assert_eq!(key.extra["hardCutoff"], json!(true));
}

#[tokio::test]
async fn a_backup_neither_holds_nor_replaces_the_audit_log_key() {
    let (_dir, state) = test_state();
    state.repo.set_audit_chain_key(&[7; 32]).unwrap();
    let (_, mut backup) = backup_call(&state, "GET", "/api/settings/database", None).await;
    assert!(backup["settings"].get("audit_chain_key").is_none(), "{backup}");
    // Backups made by an earlier version hold the key of the installation they came from.
    backup["settings"]["audit_chain_key"] = json!("AAAA");
    let (status, restored) = backup_call(&state, "POST", "/api/settings/database", Some(backup.to_string())).await;
    assert_eq!(status, StatusCode::OK, "{restored}");
    assert_eq!(state.repo.audit_chain_key().unwrap(), Some(vec![7; 32]));
}
