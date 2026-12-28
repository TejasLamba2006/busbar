mod common;

use common::fixture;
use serde_json::{Value, json};
use tower::ServiceExt;

async fn models(f: &common::Fixture) -> Vec<Value> {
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
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 32 << 20)
        .await
        .expect("body");
    serde_json::from_slice::<Value>(&bytes).expect("JSON")["data"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

// go: internal/handlers/chat/models_provider_test.go::TestHandleModels_ActiveCodexConnection
#[tokio::test]
async fn active_codex_connection_lists_catalog_and_capabilities() {
    let f = fixture();
    f.insert_conn(
        "codex",
        "codex-account",
        1,
        r#"{"prefix":"cx","apiKey":"token"}"#,
    );
    let entries = models(&f).await;
    let astra = entries
        .iter()
        .find(|entry| entry["id"] == "cx/gpt-6-astra")
        .expect("Astra listed");
    assert_eq!(astra["owned_by"], "cx");
    assert_eq!(
        astra.pointer("/capabilities/vision"),
        Some(&Value::Bool(true))
    );
    assert!(
        astra["context_length"]
            .as_u64()
            .is_some_and(|value| value > 0)
    );
    assert!(entries.iter().any(|entry| entry["id"] == "cx/gpt-5.6-sol"));
}

// go: internal/handlers/chat/models_provider_test.go::TestHandleModels_FallbackStaticRegistryWhenNoConnections
#[tokio::test]
async fn fresh_catalog_includes_static_codex_models() {
    let f = fixture();
    f.exec("DELETE FROM providerConnections", vec![]);
    assert!(
        models(&f)
            .await
            .iter()
            .any(|entry| entry["id"] == "cx/gpt-6-astra")
    );
}

// go: internal/handlers/chat/models_provider_test.go::TestHandleModelLookup_CodexModel
#[tokio::test]
async fn codex_model_lookup_returns_model() {
    let f = fixture();
    f.insert_conn(
        "codex",
        "codex-account",
        1,
        r#"{"prefix":"cx","apiKey":"token"}"#,
    );
    let response = f
        .app()
        .oneshot(
            axum::http::Request::builder()
                .uri("/models/cx/gpt-6-astra")
                .body(axum::body::Body::empty())
                .expect("request"),
        )
        .await
        .expect("route");
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 32 << 20)
        .await
        .expect("body");
    let value: Value = serde_json::from_slice(&bytes).expect("JSON");
    assert_eq!(value["id"], "cx/gpt-6-astra");
}

// go: internal/handlers/chat/models_provider_test.go::TestHandleModels_ActiveConnectionPublishesCatalog
#[tokio::test]
async fn active_credentialless_connection_publishes_catalog() {
    let f = fixture();
    f.insert_conn("codex", "codex-plain", 1, r#"{"prefix":"cx"}"#);
    assert!(
        models(&f)
            .await
            .iter()
            .any(|entry| entry["id"].as_str().is_some_and(|id| id.starts_with("cx/")))
    );
}

// go: internal/handlers/chat/models_provider_test.go::TestHandleModels_ExcludesDisabledModels
#[tokio::test]
async fn disabled_codex_model_is_excluded() {
    let f = fixture();
    f.insert_conn(
        "codex",
        "codex-account",
        1,
        r#"{"prefix":"cx","apiKey":"token"}"#,
    );
    f.repo
        .set_kv("disabledModels", "cx", r#"["gpt-6-astra"]"#)
        .expect("disabled model");
    let list = models(&f).await;
    let ids = list
        .iter()
        .filter_map(|entry| entry["id"].as_str())
        .collect::<Vec<_>>();
    assert!(!ids.contains(&"cx/gpt-6-astra"));
    assert!(ids.contains(&"cx/gpt-5.6-sol"));
}

// go: internal/handlers/chat/models_list_custom_catalog_test.go::TestHandleModels_CustomGatewayPublishesCatalogLimits
#[tokio::test]
async fn custom_gateway_model_uses_feed_token_limits() {
    let f = fixture();
    let node = "openai-compatible-chat-kenari";
    f.exec("INSERT INTO providerNodes(id,type,name,data,createdAt,updatedAt) VALUES(?1,'openai-compatible','Kenari',?2,'2026-07-18T00:00:00Z','2026-07-18T00:00:00Z')", vec![node.into(), json!({"prefix":"kenari","apiType":"openai-compatible","baseUrl":"https://kenari.example.com/v1/chat/completions"}).to_string()]);
    f.insert_conn(node, "kenari-conn", 1, r#"{"apiKey":"sk-k"}"#);
    f.exec("INSERT INTO kv(scope,key,value) VALUES('customModels','kenari|glm-5-3-flash|llm',?1)", vec![json!({"providerAlias":"kenari","id":"glm-5-3-flash","type":"llm","name":"glm-5-3-flash"}).to_string()]);
    busbar_providers::live_limits::register_live_provider_token_limits(
        "kenari",
        std::collections::BTreeMap::from([("glm-5-3-flash".to_owned(), (1_000_000, 131_072))]),
    );
    let entries = models(&f).await;
    let entry = entries
        .iter()
        .find(|entry| entry["id"] == "kenari/glm-5-3-flash")
        .expect("custom model listed");
    assert_eq!(entry["context_length"], 1_000_000);
    assert_eq!(entry["max_completion_tokens"], 131_072);
}
