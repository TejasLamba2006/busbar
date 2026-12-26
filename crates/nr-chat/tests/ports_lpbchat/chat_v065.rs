use serde_json::{Value, json};
use tower::ServiceExt;

use crate::common::{Fixture, fixture};

async fn get(f: &Fixture, uri: &str) -> (axum::http::StatusCode, Value) {
    let response = f.app().oneshot(
        axum::http::Request::builder().uri(uri).body(axum::body::Body::empty()).expect("request")
    ).await.expect("route");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 32 << 20).await.expect("response");
    (status, serde_json::from_slice(&bytes).expect("json"))
}

// go: internal/handlers/chat/chat_v065_test.go::TestHandleModelLookup_Kind
#[tokio::test]
async fn model_kind_lookup_returns_list() {
    let f = fixture();
    let (status, value) = get(&f, "/models/image").await;
    assert_eq!(status, axum::http::StatusCode::OK);
    assert_eq!(value["object"], "list");
}

// go: internal/handlers/chat/chat_v065_test.go::TestHandleModelLookup_ProviderModel
#[tokio::test]
async fn provider_alias_model_lookup_resolves_published_model() {
    let f = fixture();
    f.insert_conn("claude", "v065-claude", 1, r#"{"apiKey":"sk-claude"}"#);
    f.exec("INSERT INTO kv(scope,key,value) VALUES('modelAliases','cc/claude-sonnet-4-6','\"cc/claude-sonnet-4-6\"')", vec![]);
    let (status, value) = get(&f, "/models/cc/claude-sonnet-4-6").await;
    assert_eq!(status, axum::http::StatusCode::OK, "{value}");
    assert_eq!(value["id"], "cc/claude-sonnet-4-6");
    // The slash may arrive percent-encoded.
    let (status, encoded) = get(&f, "/models/cc%2Fclaude-sonnet-4-6").await;
    assert_eq!(status, axum::http::StatusCode::OK, "{encoded}");
    assert_eq!(encoded["id"], "cc/claude-sonnet-4-6");
}

// go: internal/handlers/chat/chat_v065_test.go::TestHandleModelLookup_NotFound
#[tokio::test]
async fn absent_model_lookup_returns_typed_not_found() {
    let f = fixture();
    let (status, value) = get(&f, "/models/cc/missing-model-xyz").await;
    assert_eq!(status, axum::http::StatusCode::NOT_FOUND);
    assert_eq!(value["error"]["code"], "model_not_found");
}

// go: internal/handlers/chat/chat_v065_test.go::TestHandleModels_CustomModels
#[tokio::test]
async fn connected_custom_model_is_published_with_capabilities() {
    let f = fixture();
    f.insert_conn("claude", "v065-custom-claude", 1, r#"{"apiKey":"sk-claude"}"#);
    f.exec(
        "INSERT INTO kv(scope,key,value) VALUES('customModels','cc/my-custom-vision/llm',?1)",
        vec![json!({"providerAlias":"cc","id":"my-custom-vision","type":"llm","name":"my-custom-vision","caps":{"vision":true,"reasoning":true}}).to_string()],
    );
    let (status, value) = get(&f, "/models").await;
    assert_eq!(status, axum::http::StatusCode::OK);
    let entries = value["data"].as_array().expect("model list");
    let entry = entries.iter().find(|entry| entry["id"] == "cc/my-custom-vision").expect("custom model");
    assert_eq!(entry["capabilities"]["vision"], true);
    assert_eq!(entry["capabilities"]["reasoning"], true);
}

// go: internal/handlers/chat/chat_v065_test.go::TestHandleModels_MapsProviderNodeRowIDToPrefix
#[tokio::test]
async fn provider_node_row_id_publishes_under_connection_prefix() {
    let f = fixture();
    let node = "openai-compatible-chat-0489217b";
    f.exec("INSERT INTO providerNodes(id,type,name,data,createdAt,updatedAt) VALUES(?1,'openai-compatible','Nara AI',?2,'2026-07-18T00:00:00Z','2026-07-18T00:00:00Z')", vec![node.into(), json!({"prefix":"nara","apiType":"openai-compatible","baseUrl":"https://nara.example.com/v1"}).to_string()]);
    f.insert_conn(node, "v065-node-conn", 1, r#"{"apiKey":"sk-nara","providerSpecificData":{"prefix":"nara"}}"#);
    f.exec("INSERT INTO kv(scope,key,value) VALUES('customModels',?1,?2)", vec![format!("{node}|glm-5.3|chat"), json!({"providerAlias":node,"id":"glm-5.3","type":"chat","name":"GLM 5.3","caps":{"vision":true}}).to_string()]);
    let (status, listed) = get(&f, "/models").await;
    assert_eq!(status, axum::http::StatusCode::OK);
    let entries = listed["data"].as_array().expect("list");
    let model = entries.iter().find(|entry| entry["id"] == "nara/glm-5.3").expect("mapped model");
    assert_eq!(model["owned_by"], "nara");
    assert!(!entries.iter().any(|entry| entry["id"].as_str().is_some_and(|id| id.starts_with(node))));
    let (status, found) = get(&f, "/models/nara/glm-5.3").await;
    assert_eq!(status, axum::http::StatusCode::OK, "{found}");
    assert_eq!(found["id"], "nara/glm-5.3");
}
