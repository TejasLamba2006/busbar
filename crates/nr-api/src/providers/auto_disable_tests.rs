use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::tests::test_state;
use crate::providers;

async fn request(
    state: crate::ApiState,
    method: &str,
    uri: &str,
    payload: Option<Value>,
) -> (StatusCode, Value) {
    let builder = Request::builder().method(method).uri(uri);
    let body = payload.map_or_else(Body::empty, |value| Body::from(value.to_string()));
    let response = providers::dashboard_routes()
        .with_state(state)
        .oneshot(builder.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&body).unwrap())
}

// go: internal/handlers/dashboard/models_auto_disable_test.go::TestAutoDisableModels_MergesIntoExisting
#[tokio::test]
async fn auto_disable_merges_deduplicates_and_preserves_existing_ids() {
    let (_file, state) = test_state();
    state
        .repo
        .set_kv("disabledModels", "vsllm", r#"["also-off","already-off"]"#)
        .unwrap();
    let (status, result) = request(
        state.clone(),
        "POST",
        "/api/models/auto-disable",
        Some(
            json!({"provider":"vsllm", "models":["dead-one","already-off","dead-two","dead-one"]}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(result["disabled"], json!(["dead-one", "dead-two"]));
    assert_eq!(result["alreadyDisabled"], json!(["already-off"]));
    assert_eq!(result["total"], 3);
    let rows = state.repo.get_kv_scope("disabledModels").unwrap();
    assert_eq!(
        serde_json::from_str::<Vec<String>>(&rows["vsllm"]).unwrap(),
        ["already-off", "also-off", "dead-one", "dead-two"]
    );
}

// go: internal/handlers/dashboard/models_auto_disable_test.go::TestAutoDisableModels_DryRunWritesNothing
#[tokio::test]
async fn auto_disable_dry_run_does_not_write() {
    let (_file, state) = test_state();
    state
        .repo
        .set_kv("disabledModels", "vsllm", r#"["kept"]"#)
        .unwrap();
    let (status, result) = request(
        state.clone(),
        "POST",
        "/api/models/auto-disable",
        Some(json!({"provider":"vsllm", "models":["dead"], "dryRun":true})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(result["disabled"], json!(["dead"]));
    assert_eq!(result["dryRun"], true);
    assert_eq!(
        state.repo.get_kv("disabledModels", "vsllm").unwrap(),
        r#"["kept"]"#
    );
}

// go: internal/handlers/dashboard/models_auto_disable_test.go::TestAutoDisableModels_RejectsMissingProvider
#[tokio::test]
async fn auto_disable_rejects_missing_provider() {
    let (_file, state) = test_state();
    let (status, result) = request(
        state,
        "POST",
        "/api/models/auto-disable",
        Some(json!({"models":["dead"]})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(result["error"], "missing provider");
}













