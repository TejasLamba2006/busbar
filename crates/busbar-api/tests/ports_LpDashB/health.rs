use axum::http::StatusCode;
use serde_json::{Value, json};

use crate::support::state;

async fn call(state: &busbar_api::ApiState, method: &str, uri: &str, body: Option<&str>) -> (StatusCode, Value) {
    let response = crate::support::call(state, method, uri, body).await;
    (response.status, response.json())
}

async fn get_health(state: &busbar_api::ApiState) -> Value {
    let (status, body) = call(state, "GET", "/api/models/health", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

// go: internal/handlers/dashboard/models_health_test.go::TestModelHealthDefaultsToOff
#[tokio::test]
async fn model_health_defaults_to_off() {
    let (_file, state) = state();
    let config = get_health(&state).await["config"].clone();
    assert_eq!(config["enabled"], false);
    assert_eq!(config["threshold"], 3);
    assert_eq!(config["scope"], "history");
}

// go: internal/handlers/dashboard/models_health_test.go::TestModelHealthSaveMerges
#[tokio::test]
async fn model_health_patch_preserves_unspecified_values() {
    let (_file, state) = state();
    let (status, response) = call(&state, "PUT", "/api/models/health", Some(r#"{"enabled":true,"intervalMin":30,"threshold":5,"scope":"failed","autoEnable":true}"#)).await;
    assert_eq!(status, StatusCode::OK, "{response}");
    let (status, response) = call(&state, "PUT", "/api/models/health", Some(r#"{"threshold":4}"#)).await;
    assert_eq!(status, StatusCode::OK, "{response}");
    let config = get_health(&state).await["config"].clone();
    assert_eq!(config["threshold"], 4);
    assert_eq!(config["enabled"], true);
    assert_eq!(config["intervalMin"], 30);
    assert_eq!(config["scope"], "failed");
    assert_eq!(config["autoEnable"], true);
}

// go: internal/handlers/dashboard/models_health_test.go::TestModelHealthRejectsUnknownScope
#[tokio::test]
async fn model_health_rejects_unknown_scope() {
    let (_file, state) = state();
    let (status, _) = call(&state, "PUT", "/api/models/health", Some(r#"{"scope":"everything"}"#)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

// go: internal/handlers/dashboard/models_health_test.go::TestModelHealthStoresEffectiveThreshold
#[tokio::test]
async fn model_health_stores_minimum_effective_threshold() {
    let (_file, state) = state();
    let (status, response) = call(&state, "PUT", "/api/models/health", Some(r#"{"threshold":1}"#)).await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(get_health(&state).await["config"]["threshold"], 3);
}

// go: internal/handlers/dashboard/models_health_test.go::TestModelHealthAuditRoundTrip
#[tokio::test]
async fn model_health_returns_audit_history() {
    let (_file, state) = state();
    state.repo.set_kv("modelHealth.audit", "log", r#"[{"provider":"vsllm","model":"m1","action":"disabled","reason":"boom","actor":"scheduler","at":"2026-10-25T12:00:00Z"}]"#).unwrap();
    let body = get_health(&state).await;
    assert_eq!(body["audit"][0]["model"], "m1");
    assert_eq!(body["audit"][0]["action"], "disabled");
    assert_eq!(body["audit"][0]["actor"], "scheduler");
}

// go: internal/handlers/dashboard/models_health_test.go::TestModelHealthReportsFailureCounters
#[tokio::test]
async fn model_health_returns_failure_counters() {
    let (_file, state) = state();
    state.repo.set_kv("modelHealth.failures", "vsllm/m1", r#"{"count":2,"lastError":"boom","disabledByScheduler":true}"#).unwrap();
    let body = get_health(&state).await;
    assert_eq!(body["failures"]["vsllm/m1"]["count"], 2);
    assert_eq!(body["failures"]["vsllm/m1"]["disabledByScheduler"], true);
}

// go: internal/handlers/dashboard/models_health_operator_test.go::TestSaveDisabledModelsRecordsOperatorActions
#[tokio::test]
async fn manual_disabled_model_changes_record_operator_actions() {
    let (_file, state) = state();
    for models in [r#"["m1","m2"]"#, r#"["m1","m3"]"#] {
        let (status, body) = call(&state, "PUT", "/api/models/disabled/vsllm", Some(models)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    let raw = state.repo.get_kv("modelHealth.audit", "log").unwrap();
    let entries: Vec<Value> = serde_json::from_str(&raw).unwrap();
    let latest_m2 = entries.iter().find(|entry| entry["model"] == "m2").unwrap();
    let latest_m3 = entries.iter().find(|entry| entry["model"] == "m3").unwrap();
    assert_eq!(latest_m2["action"], "enabled");
    assert_eq!(latest_m3["action"], "disabled");
    // m1 was already off and stays off: no operator action for it in the second write.
    // m2 was disabled in write 1, then enabled in write 2; m3 was disabled in write 2.
    let second_write = entries.iter().filter(|entry| entry["provider"] == "vsllm" && (entry["model"] == "m2" || entry["model"] == "m3")).count();
    assert_eq!(second_write, 3, "m2/m3 entries: {entries:?}");
    for entry in entries.iter().filter(|entry| entry["provider"] == "vsllm") {
        assert_eq!(entry["actor"], "operator", "{entry}");
    }
}

// go: internal/handlers/dashboard/models_health_operator_test.go::TestSaveDisabledModelsClearsSchedulerMarkOnReEnable
#[tokio::test]
async fn manual_reenable_clears_scheduler_owned_failure_mark() {
    let (_file, state) = state();
    state.repo.set_kv("modelHealth.failures", "vsllm/m1", r#"{"count":3,"disabledByScheduler":true,"everProbed":true}"#).unwrap();
    state.repo.set_kv("disabledModels", "vsllm", r#"["m1"]"#).unwrap();
    let (status, body) = call(&state, "PUT", "/api/models/disabled/vsllm", Some("[]")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let failures: Value = serde_json::from_str(&state.repo.get_kv("modelHealth.failures", "vsllm/m1").unwrap()).unwrap();
    assert_eq!(failures["disabledByScheduler"], false);
}

// go: internal/handlers/dashboard/models_health_operator_test.go::TestSaveDisabledModelsWithoutLoopStillWrites
#[tokio::test]
async fn disabled_models_are_saved_without_a_health_loop() {
    let (_file, state) = state();
    let (status, body) = call(&state, "PUT", "/api/models/disabled/vsllm", Some(r#"["m1"]"#)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(state.repo.get_kv("disabledModels", "vsllm").unwrap(), r#"["m1"]"#);
}

// go: internal/handlers/dashboard/models_health_operator_test.go::TestSaveDisabledModelsSkipsHealthActionsForCombos
#[tokio::test]
async fn combo_disable_does_not_record_model_health_actions() {
    let (_file, state) = state();
    let (status, body) = call(&state, "PUT", "/api/models/disabled/combos", Some(r#"["fast-cheap"]"#)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let raw = state.repo.get_kv("modelHealth.audit", "log").unwrap();
    let entries: Vec<Value> = if raw.is_empty() { Vec::new() } else { serde_json::from_str(&raw).unwrap() };
    assert!(entries.iter().all(|entry| entry["provider"] != "combos"), "{entries:?}");
}

// go: internal/handlers/dashboard/models_auto_disable_test.go::TestAutoDisableModels_MergesIntoExisting
#[tokio::test]
async fn auto_disable_merges_new_ids_and_reports_existing() {
    let (_file, state) = state();
    state.repo.set_kv("disabledModels", "vsllm", r#"["also-off","already-off"]"#).unwrap();
    let (status, result) = call(&state, "POST", "/api/models/auto-disable", Some(r#"{"provider":"vsllm","models":["dead-one","already-off","dead-two","dead-one"]}"#)).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["disabled"], json!(["dead-one", "dead-two"]));
    assert_eq!(result["alreadyDisabled"], json!(["already-off"]));
    let stored: Vec<String> = serde_json::from_str(&state.repo.get_kv("disabledModels", "vsllm").unwrap()).unwrap();
    assert_eq!(stored, ["already-off", "also-off", "dead-one", "dead-two"]);
}

// go: internal/handlers/dashboard/models_auto_disable_test.go::TestAutoDisableModels_DryRunWritesNothing
#[tokio::test]
async fn auto_disable_dry_run_leaves_storage_unchanged() {
    let (_file, state) = state();
    state.repo.set_kv("disabledModels", "vsllm", r#"["also-off"]"#).unwrap();
    let (status, result) = call(&state, "POST", "/api/models/auto-disable", Some(r#"{"provider":"vsllm","models":["new"],"dryRun":true}"#)).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["dryRun"], true);
    assert_eq!(result["disabled"], json!(["new"]));
    assert_eq!(state.repo.get_kv("disabledModels", "vsllm").unwrap(), r#"["also-off"]"#);
}

// go: internal/handlers/dashboard/models_auto_disable_test.go::TestAutoDisableModels_NoNewIdsIsANoOp
#[tokio::test]
async fn auto_disable_with_no_new_ids_does_not_rewrite_row() {
    let (_file, state) = state();
    let original = r#"["z","a"]"#;
    state.repo.set_kv("disabledModels", "vsllm", original).unwrap();
    let (status, result) = call(&state, "POST", "/api/models/auto-disable", Some(r#"{"provider":"vsllm","models":["z","a","z"]}"#)).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["disabled"], json!([]));
    assert_eq!(result["alreadyDisabled"], json!(["a", "z"]), "duplicates collapse");
    assert_eq!(state.repo.get_kv("disabledModels", "vsllm").unwrap(), original);
}

// go: internal/handlers/dashboard/models_auto_disable_test.go::TestAutoDisableModels_RejectsMissingProvider
#[tokio::test]
async fn auto_disable_rejects_missing_provider() {
    let (_file, state) = state();
    let (status, _) = call(&state, "POST", "/api/models/auto-disable", Some(r#"{"models":["m1"]}"#)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

// go: internal/handlers/dashboard/models_auto_disable_test.go::TestAutoDisableModels_CompatibleNodeKey
#[tokio::test]
async fn auto_disable_uses_compatible_node_storage_key() {
    let (_file, state) = state();
    let (status, _) = call(&state, "POST", "/api/models/auto-disable", Some(r#"{"provider":"openai-compatible-chat-custom","models":["m1"]}"#)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(state.repo.get_kv("disabledModels", "openai-compatible-chat-custom").unwrap(), r#"["m1"]"#);
}
