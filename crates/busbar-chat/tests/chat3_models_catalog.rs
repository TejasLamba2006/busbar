mod common;

use common::{Fixture, fixture};
use serde_json::{Value, json};
use tower::ServiceExt;

async fn models(f: &Fixture) -> Vec<Value> {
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

fn prepare(f: &Fixture) {
    f.exec("DELETE FROM providerConnections", vec![]);
    for scope in ["disabledModels", "customModels", "modelAliases"] {
        f.exec("DELETE FROM kv WHERE scope=?1", vec![scope.into()]);
    }
}

fn seed_nvidia(f: &Fixture, data: &str) {
    f.insert_conn("nvidia", "nvidia-feed", 1, data);
}

// go: internal/handlers/chat/models_list_catalog_verbatim_test.go::TestHandleModels_PublishesFeedIDsVerbatim
#[tokio::test]
async fn catalog_ids_keep_provider_qualified_feed_spelling() {
    let upstream = common::spawn_mock(|_, _| common::Reply::json(200, r#"{"data":[{"id":"nvidia/nemotron-3.5-super-vl-120b-a12b","context_length":128000,"max_completion_tokens":4096},{"id":"stepfun-ai/step-5-preview"}]}"#)).await;
    let f = fixture();
    prepare(&f);
    seed_nvidia(
        &f,
        &json!({"apiKey":"test","baseUrl":format!("{}/v1", upstream.url)}).to_string(),
    );
    let list = models(&f).await;
    let ids = list
        .iter()
        .filter_map(|entry| entry["id"].as_str())
        .map(str::to_owned)
        .collect::<Vec<_>>();
    assert!(ids.contains(&"nvidia/nvidia/nemotron-3.5-super-vl-120b-a12b".into()));
    assert!(ids.contains(&"nvidia/stepfun-ai/step-5-preview".into()));
    assert!(!ids.contains(&"nvidia/nemotron-3.5-super-vl-120b-a12b".into()));
    assert!(!ids.contains(&"nvidia/nemotron-3-ultra-550b-a55b".into()));
}

// go: internal/handlers/chat/models_list_inactive_test.go::TestHandleModels_DefaultModeIgnoresOnlyInactiveConnections
#[tokio::test]
async fn default_listing_ignores_inactive_connections_but_keeps_noauth_catalog() {
    let f = fixture();
    f.insert_conn("kiro", "kiro-on", 1, r#"{"apiKey":"token"}"#);
    let active = models(&f).await;
    assert!(!active.is_empty());
    f.exec("UPDATE providerConnections SET isActive=0", vec![]);
    let default = models(&f).await;
    let connected = {
        let response = f
            .app()
            .oneshot(
                axum::http::Request::builder()
                    .uri("/models?connected=1")
                    .body(axum::body::Body::empty())
                    .expect("request"),
            )
            .await
            .expect("route");
        let bytes = axum::body::to_bytes(response.into_body(), 32 << 20)
            .await
            .expect("body");
        serde_json::from_slice::<Value>(&bytes).expect("JSON")["data"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    };
    let catalog = {
        let response = f
            .app()
            .oneshot(
                axum::http::Request::builder()
                    .uri("/models?all=1")
                    .body(axum::body::Body::empty())
                    .expect("request"),
            )
            .await
            .expect("route");
        let bytes = axum::body::to_bytes(response.into_body(), 32 << 20)
            .await
            .expect("body");
        serde_json::from_slice::<Value>(&bytes).expect("JSON")["data"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    };
    assert!(!default.is_empty());
    assert_eq!(default.len(), connected.len());
    assert!(catalog.len() > connected.len());
    assert!(
        !default
            .iter()
            .any(|entry| entry["id"].as_str().is_some_and(|id| id.starts_with("kr/")))
    );
}

// go: internal/handlers/chat/models_list_catalog_verbatim_test.go::TestHandleModels_StripsQualifierFromOperatorPins
#[tokio::test]
async fn pinned_catalog_qualifier_is_not_doubled() {
    let f = fixture();
    prepare(&f);
    seed_nvidia(
        &f,
        r#"{"apiKey":"test","enabledModels":["nvidia/nvidia/nemotron-3-ultra-550b-a55b"]}"#,
    );
    let list = models(&f).await;
    let ids = list
        .iter()
        .filter_map(|entry| entry["id"].as_str())
        .collect::<Vec<_>>();
    assert!(ids.contains(&"nvidia/nvidia/nemotron-3-ultra-550b-a55b"));
    assert!(!ids.iter().any(|id| id.starts_with("nvidia/nvidia/nvidia/")));
}
