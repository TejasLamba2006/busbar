mod common;

use common::fixture;
use serde_json::{Value, json};
use tower::ServiceExt;

// go: internal/handlers/chat/models_perf_test.go::TestAggregateComboCapabilities_UsesLoadedRow
#[tokio::test]
async fn aggregate_combo_capabilities_use_supplied_combo_state() {
    let f = fixture();
    f.repo
        .create_combo(
            "combo-loaded",
            "test-combo",
            Some("llm"),
            &json!(["deepseek/deepseek-chat"]).to_string(),
            "",
            "llm",
        )
        .expect("create combo");
    let response = f
        .app()
        .oneshot(
            axum::http::Request::builder()
                .uri("/models")
                .body(axum::body::Body::empty())
                .expect("request"),
        )
        .await
        .expect("route");
    let bytes = axum::body::to_bytes(response.into_body(), 32 << 20)
        .await
        .expect("body");
    let value: Value = serde_json::from_slice(&bytes).expect("JSON");
    let combo = value["data"]
        .as_array()
        .and_then(|entries| entries.iter().find(|entry| entry["id"] == "test-combo"))
        .expect("combo entry");
    assert!(combo.get("capabilities").is_some());
}
