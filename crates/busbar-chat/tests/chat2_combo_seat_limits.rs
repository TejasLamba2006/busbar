mod common;

use common::fixture;
use busbar_chat::ChatState;
use serde_json::{Value, json};

async fn list(f: &common::Fixture) -> Vec<Value> {
    use tower::ServiceExt;
    let app = busbar_chat::routes().with_state(ChatState::new(f.db.clone(), f.repo.clone()));
    let response = app
        .oneshot(
            axum::http::Request::builder()
                .uri("/models")
                .body(axum::body::Body::empty())
                .expect("GET /models"),
        )
        .await
        .expect("route");
    assert_eq!(response.status(), axum::http::StatusCode::OK, "GET /models");
    let bytes = axum::body::to_bytes(response.into_body(), 32 << 20)
        .await
        .expect("models body");
    serde_json::from_slice::<Value>(&bytes).unwrap_or_else(|error| {
        panic!(
            "models JSON: {error}; body={}",
            String::from_utf8_lossy(&bytes)
        )
    })["data"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

fn add_combo(f: &common::Fixture, id: &str, name: &str, models: &[&str]) {
    f.repo
        .create_combo(id, name, Some("llm"), &json!(models).to_string(), "", "llm")
        .expect("combo");
}

fn model<'a>(entries: &'a [Value], id: &str) -> &'a Value {
    entries
        .iter()
        .find(|entry| entry["id"] == id)
        .unwrap_or_else(|| panic!("combo model {id} missing"))
}

// go: internal/handlers/chat/combo_seat_limits_test.go::TestHandleModels_ComboPublishesSmallestSeatContext
#[tokio::test]
async fn combo_lists_narrowest_leaf_context_and_output() {
    let f = fixture();
    add_combo(
        &f,
        "c",
        "limits-combo",
        &["deepseek/deepseek-chat", "anthropic/claude-sonnet-4-6"],
    );
    let entries = list(&f).await;
    assert_eq!(model(&entries, "limits-combo")["owned_by"], "combo");
    assert_eq!(model(&entries, "limits-combo")["context_length"], 128000);
    assert_eq!(
        model(&entries, "limits-combo")["max_completion_tokens"],
        8192
    );
}

// go: internal/handlers/chat/combo_seat_limits_test.go::TestHandleModels_NestedComboPublishesSmallestLeafLimit
#[tokio::test]
async fn nested_combo_uses_leaf_minimum_limits() {
    let f = fixture();
    add_combo(
        &f,
        "inner",
        "inner-combo",
        &["anthropic/claude-sonnet-4-6", "openai/gpt-4o"],
    );
    add_combo(
        &f,
        "outer",
        "outer-combo",
        &["inner-combo", "groq/llama-3-70b"],
    );
    let entries = list(&f).await;
    assert_eq!(model(&entries, "outer-combo")["context_length"], 128000);
    assert_eq!(
        model(&entries, "outer-combo")["max_completion_tokens"],
        4096
    );
    assert_eq!(model(&entries, "inner-combo")["context_length"], 128000);
}

// go: internal/handlers/chat/combo_seat_limits_test.go::TestHandleModels_SelfReferencingComboTerminates
#[tokio::test]
async fn cyclic_combo_listing_terminates_and_keeps_noncyclic_leaves() {
    let f = fixture();
    add_combo(
        &f,
        "self",
        "self-combo",
        &["self-combo", "deepseek/deepseek-chat"],
    );
    add_combo(
        &f,
        "mutual",
        "mutual-combo",
        &["loop-combo", "groq/llama-3-70b"],
    );
    add_combo(&f, "loop", "loop-combo", &["mutual-combo"]);
    add_combo(&f, "dead", "dead-combo", &["dead-combo"]);
    let entries = list(&f).await;
    assert_eq!(model(&entries, "self-combo")["context_length"], 128000);
    assert_eq!(model(&entries, "loop-combo")["context_length"], 128000);
    assert!(
        model(&entries, "dead-combo")
            .get("context_length")
            .is_none()
    );
}

// go: internal/handlers/chat/combo_seat_limits_test.go::TestHandleModels_WebOnlyComboPublishesNoLimits
#[tokio::test]
async fn web_only_combo_has_no_guessed_context_limits() {
    let f = fixture();
    add_combo(&f, "web", "web-combo", &["xquik/search", "tavily/fetch"]);
    let entries = list(&f).await;
    let entry = model(&entries, "web-combo");
    assert!(entry.get("context_length").is_none());
    assert!(entry.get("max_completion_tokens").is_none());
}

// go: internal/handlers/chat/combo_seat_limits_test.go::TestHandleModels_WebSeatDoesNotDragMinimumDown
#[tokio::test]
async fn web_seat_does_not_lower_chat_combo_limits() {
    let f = fixture();
    add_combo(
        &f,
        "mixed",
        "mixed-combo",
        &["xquik/search", "deepseek/deepseek-chat"],
    );
    let entries = list(&f).await;
    let entry = model(&entries, "mixed-combo");
    assert_eq!(entry["context_length"], 128000);
    assert_eq!(entry["max_completion_tokens"], 8192);
}

// go: internal/handlers/chat/combo_seat_limits_test.go::TestHandleModels_ComboSeatThinkingSuffixStrippedBeforeCaps
#[tokio::test]
async fn combo_model_thinking_suffix_does_not_change_published_limits() {
    let f = fixture();
    add_combo(
        &f,
        "think",
        "thinking-combo",
        &["oc/deepseek-v4.1-flash-free(max)"],
    );
    let entries = list(&f).await;
    let entry = model(&entries, "thinking-combo");
    assert_eq!(entry["context_length"], 330000);
    assert_eq!(entry["max_completion_tokens"], 128000);
}

// go: internal/handlers/chat/combo_seat_limits_test.go::TestHandleModels_ComboSeatConnectionAliasResolvesCapabilities
#[tokio::test]
async fn combo_connection_alias_publishes_underlying_provider_context() {
    let f = fixture();
    f.repo
        .create_provider_connection(
            "custom-conn-id",
            "openai",
            "apikey",
            "my-openai-alias",
            Some(1),
            json!({"apiKey":"sk-test"}).as_object().expect("object"),
        )
        .expect("connection");
    add_combo(&f, "alias", "alias-combo", &["custom-conn-id/gpt-4o"]);
    let entries = list(&f).await;
    let entry = model(&entries, "alias-combo");
    assert_eq!(entry["context_length"], 128000);
    assert_eq!(entry["max_completion_tokens"], 16384);
}

fn combo_with_mode(f: &common::Fixture, name: &str, mode: &str, context: i64) {
    f.raw_settings(&json!({"comboStrategies":{name:{"strategy":"fallback","contextWindowMode":mode,"contextWindow":context}}}).to_string());
}

// go: internal/handlers/chat/combo_seat_limits_test.go::TestHandleModels_ComboMaxModeAdvertisesWidestWindow
#[tokio::test]
async fn max_mode_publishes_widest_context_window() {
    let f = fixture();
    add_combo(
        &f,
        "max",
        "max-combo",
        &["anthropic/claude-sonnet-4-6", "deepseek/deepseek-chat"],
    );
    combo_with_mode(&f, "max-combo", "max", 0);
    let entries = list(&f).await;
    assert_eq!(model(&entries, "max-combo")["context_length"], 1000000);
}

// go: internal/handlers/chat/combo_seat_limits_test.go::TestHandleModels_ComboCustomModeAdvertisesDeclaredWindow
#[tokio::test]
async fn custom_mode_uses_declared_context_window() {
    let f = fixture();
    add_combo(
        &f,
        "custom",
        "custom-combo",
        &["deepseek/deepseek-chat", "groq/llama-3-70b"],
    );
    combo_with_mode(&f, "custom-combo", "custom", 1000000);
    let entries = list(&f).await;
    assert_eq!(model(&entries, "custom-combo")["context_length"], 1000000);
}

// go: internal/handlers/chat/combo_seat_limits_test.go::TestHandleModels_ComboCustomModeWithoutWindowFallsBackToMin
#[tokio::test]
async fn custom_mode_without_context_uses_narrowest_seat() {
    let f = fixture();
    add_combo(
        &f,
        "custom",
        "custom-combo",
        &["deepseek/deepseek-chat", "groq/llama-3-70b"],
    );
    combo_with_mode(&f, "custom-combo", "custom", 0);
    let entries = list(&f).await;
    assert_eq!(model(&entries, "custom-combo")["context_length"], 128000);
}

// go: internal/handlers/chat/combo_seat_limits_test.go::TestHandleModels_NestedComboModeResolvedBeforeParentFolds
#[tokio::test]
async fn nested_combo_resolved_mode_is_folded_by_parent() {
    let f = fixture();
    add_combo(
        &f,
        "inner",
        "inner-max",
        &["deepseek/deepseek-chat", "anthropic/claude-sonnet-4-6"],
    );
    add_combo(&f, "outer", "outer-wrap", &["inner-max", "openai/gpt-4.1"]);
    combo_with_mode(&f, "inner-max", "max", 0);
    let entries = list(&f).await;
    assert_eq!(model(&entries, "inner-max")["context_length"], 1000000);
    assert_eq!(model(&entries, "outer-wrap")["context_length"], 1000000);
}

// go: internal/handlers/chat/combo_seat_limits_test.go::TestHandleModels_NestedComboCustomWindowCapsParentMax
#[tokio::test]
async fn nested_custom_context_caps_parent_max() {
    let f = fixture();
    add_combo(
        &f,
        "inner",
        "inner-capped",
        &["deepseek/deepseek-chat", "anthropic/claude-sonnet-4-6"],
    );
    add_combo(&f, "outer", "outer-max", &["inner-capped"]);
    f.raw_settings(&json!({"comboStrategies":{
        "inner-capped":{"strategy":"fallback","contextWindowMode":"custom","contextWindow":200000},
        "outer-max":{"strategy":"fallback","contextWindowMode":"max","contextWindow":0},
    }}).to_string());
    let entries = list(&f).await;
    assert_eq!(model(&entries, "outer-max")["context_length"], 200000);
}

// go: internal/handlers/chat/combo_seat_limits_test.go::TestHandleModels_ComboInvalidModeResolvesToMin
#[tokio::test]
async fn invalid_combo_mode_defaults_to_narrowest_context() {
    let f = fixture();
    add_combo(&f, "bad", "bad-mode-combo", &["deepseek/deepseek-chat"]);
    combo_with_mode(&f, "bad-mode-combo", "bogus", 0);
    let entries = list(&f).await;
    assert_eq!(model(&entries, "bad-mode-combo")["context_length"], 128000);
}
