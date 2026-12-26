mod common;

use common::{Fixture, fixture};
use serde_json::{Value, json};
use tower::ServiceExt;

async fn list(f: &Fixture) -> Vec<Value> {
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
    serde_json::from_slice::<Value>(&bytes).expect("models JSON")["data"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

// go: internal/handlers/chat/models_limits_test.go::TestHandleModels_IncludesTokenLimits
#[tokio::test]
async fn models_include_positive_token_limits_for_alias_target() {
    let f = fixture();
    f.insert_conn("anthropic", "anthropic-limits", 1, r#"{"apiKey":"key"}"#);
    f.exec(
        "INSERT INTO kv(scope,key,value) VALUES('modelAliases','claude-sonnet-4-6',?1)",
        vec![json!("anthropic/claude-sonnet-4-6").to_string()],
    );
    let entries = list(&f).await;
    let entry = entries
        .iter()
        .find(|entry| {
            entry["id"]
                .as_str()
                .is_some_and(|id| id.ends_with("/claude-sonnet-4-6"))
        })
        .expect("alias target listed");
    assert!(
        entry["context_length"]
            .as_u64()
            .is_some_and(|value| value > 0)
    );
    assert!(
        entry["max_completion_tokens"]
            .as_u64()
            .is_some_and(|value| value > 0)
    );
    assert!(
        entry
            .pointer("/capabilities/contextWindow")
            .and_then(Value::as_u64)
            .is_some_and(|value| value > 0)
    );
}

// go: internal/handlers/chat/models_list_blank_prefix_test.go::TestHandleModels_BlankNodePrefixPublishesUnderNodeID
#[tokio::test]
async fn blank_compatible_node_prefix_falls_back_to_node_id() {
    let f = fixture();
    let node = "openai-compatible-chat-npblank";
    f.exec("INSERT INTO providerNodes(id,type,name,data,createdAt,updatedAt) VALUES(?1,'openai-compatible','No Prefix',?2,'2026-07-18T00:00:00Z','2026-07-18T00:00:00Z')", vec![node.into(), r#"{"prefix":"","apiType":"chat","baseUrl":"https://blank.example.com/v1"}"#.into()]);
    f.exec(
        "INSERT INTO kv(scope,key,value) VALUES('customModels',?1,?2)",
        vec![
            format!("{node}|gp-blank|chat"),
            json!({"providerAlias":node,"id":"gp-blank","type":"chat","name":"Blank GP"})
                .to_string(),
        ],
    );
    f.exec("INSERT INTO providerConnections(id,provider,authType,name,priority,isActive,data,createdAt,updatedAt) VALUES('conn-npblank',?1,'apikey','Blank ID',1,1,?2,'2026-07-18T00:00:00Z','2026-07-18T00:00:00Z')", vec![node.into(), r#"{"apiKey":"sk-x","providerSpecificData":{"prefix":""}}"#.into()]);
    let entries = list(&f).await;
    let id = format!("{node}/gp-blank");
    let entry = entries
        .iter()
        .find(|entry| entry["id"] == id)
        .expect("prefixed custom model published");
    assert_eq!(entry["owned_by"], node);
    assert!(!entries.iter().any(|entry| entry["id"] == "/gp-blank"));
}
