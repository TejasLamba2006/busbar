#[path = "it/common.rs"]
mod common;

use common::Env;
use serde_json::Value;

fn model_ids(response: &Value) -> Vec<String> {
    response["data"]
        .as_array()
        .expect("models data array")
        .iter()
        .map(|entry| entry["id"].as_str().expect("model id").to_owned())
        .collect()
}

// go: internal/integration/models_test.go::TestModelsListReflectsConnectedProviders
#[tokio::test]
async fn models_list_reflects_connected_providers() {
    let (env, _) = Env::provider().await;
    let response = env.get("/v1/models").await;
    response.assert_status(200);
    let models = response.json();
    assert_eq!(models["object"], "list");
    assert_eq!(models["connections"], 1);
    let ids = model_ids(&models);
    assert!(
        ids.iter().any(|id| id == "ds/deepseek-chat"),
        "models: {ids:?}"
    );
    assert!(
        !ids.iter().any(|id| id.starts_with("gq/")),
        "unconnected provider advertised: {ids:?}"
    );
    assert!(models["data"].as_array().unwrap().iter().all(|model| {
        model["id"].as_str().is_some_and(|id| !id.is_empty()) && model["object"] == "model"
    }));
}

// go: internal/integration/models_test.go::TestModelsListIncludesCombos
#[tokio::test]
async fn models_list_includes_combos() {
    let (env, _) = Env::provider().await;
    env.add_combo("combo-1", "resilient", &["deepseek/deepseek-chat"]);
    let response = env.get("/v1/models").await;
    response.assert_status(200);
    let models = response.json();
    let first = &models["data"][0];
    assert_eq!(first["id"], "resilient");
    assert_eq!(first["owned_by"], "combo");
    assert!(model_ids(&models).iter().any(|id| id == "resilient"));
}

// go: internal/integration/models_test.go::TestModelsListComboPublishesSmallestSeatLimit
#[tokio::test]
async fn models_list_combo_publishes_smallest_seat_limit() {
    let (env, _) = Env::provider().await;
    env.add_combo(
        "combo-inner",
        "inner-seat",
        &["anthropic/claude-sonnet-4-6", "openai/gpt-4o"],
    );
    env.add_combo(
        "combo-outer",
        "wide-combo",
        &["inner-seat", "deepseek/deepseek-chat"],
    );
    let response = env.get("/v1/models").await;
    response.assert_status(200);
    let models = response.json();
    let wide = models["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["id"] == "wide-combo")
        .expect("wide combo advertised");
    assert_eq!(wide["owned_by"], "combo");
    assert_eq!(wide["context_length"], 128_000);
    assert_eq!(wide["max_completion_tokens"], 8192);
}

// go: internal/integration/models_test.go::TestModelsInfoDescribesASingleModel
#[tokio::test]
async fn models_info_describes_a_single_model() {
    let (env, _) = Env::provider().await;
    let response = env.get("/v1/models/info?id=deepseek/deepseek-chat").await;
    response.assert_status(200);
    let info = response.json();
    assert_eq!(info["id"], "deepseek/deepseek-chat");
    assert_eq!(info["owned_by"], "deepseek");
    assert_eq!(info["endpoint"], "/v1/chat/completions");
    assert!(
        info["context_length"]
            .as_i64()
            .is_some_and(|limit| limit > 0)
    );
}
