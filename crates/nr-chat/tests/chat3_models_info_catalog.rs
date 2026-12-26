mod common;

use common::fixture;
use serde_json::{Value, json};
use tower::ServiceExt;

async fn get(f: &common::Fixture, path: &str) -> (axum::http::StatusCode, Value) {
    let response = f.app().oneshot(axum::http::Request::builder().uri(path).body(axum::body::Body::empty()).expect("request")).await.expect("route");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 32 << 20).await.expect("body");
    (status, serde_json::from_slice(&bytes).expect("JSON"))
}

// go: internal/handlers/chat/models_list_custom_catalog_test.go::TestHandleModelInfo_CustomGatewayPublishesCatalogLimits
#[tokio::test]
async fn custom_gateway_model_info_has_declared_catalog_limits() {
    let f = fixture();
    f.exec("INSERT INTO providerNodes(id,type,name,data,createdAt,updatedAt) VALUES('openai-compatible-chat-kenari','openai-compatible','Kenari','{\"prefix\":\"kenari\",\"apiType\":\"openai-compatible\",\"baseUrl\":\"https://kenari.example.com/v1/chat/completions\"}','2026-07-18T00:00:00Z','2026-07-18T00:00:00Z')", vec![]);
    f.insert_conn("openai-compatible-chat-kenari", "kenari-conn", 1, r#"{"apiKey":"key"}"#);
    f.exec("INSERT INTO kv(scope,key,value) VALUES('customModels','kenari|glm-5-3-flash|llm',?1)", vec![json!({"providerAlias":"kenari","id":"glm-5-3-flash","type":"llm","name":"glm-5-3-flash","contextWindow":1_000_000,"maxOutput":131_072}).to_string()]);
    let (status, info) = get(&f, "/models/info?id=kenari/glm-5-3-flash").await;
    assert_eq!(status, axum::http::StatusCode::OK);
    assert_eq!(info["context_length"], 1_000_000);
    assert_eq!(info["max_completion_tokens"], 131_072);
}

// go: internal/handlers/chat/models_list_custom_catalog_test.go::TestHandleModelInfo_CodexImageModelAdvertisesImageEndpoint
#[tokio::test]
async fn codex_image_model_info_advertises_image_endpoint() {
    let f = fixture();
    for (model, endpoint) in [("cx/gpt-image-2.6-flare", "/v1/images/generations"), ("cx/gpt-5.6-sol", "/v1/chat/completions")] {
        let path = format!("/models/info?id={model}");
        let (status, info) = get(&f, &path).await;
        assert_eq!(status, axum::http::StatusCode::OK);
        assert_eq!(info["endpoint"], endpoint);
    }
}
