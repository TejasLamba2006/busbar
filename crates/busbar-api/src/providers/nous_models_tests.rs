use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::tests::test_state;

use crate::providers;

/// Serves `payload` on every path and returns its base URL.
async fn feed(payload: Value) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = axum::Router::new().fallback(axum::routing::any(move || {
        let payload = payload.clone();
        async move { axum::Json(payload) }
    }));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{address}/v1/models")
}

async fn live_models(provider: &str, payload: Value) -> Value {
    let (_file, state) = test_state();
    let data = busbar_db::repo::Obj::from_iter([
        ("apiKey".into(), json!("key")),
        (
            "providerSpecificData".into(),
            json!({"modelsUrl": feed(payload).await}),
        ),
    ]);
    state
        .repo
        // The live catalogue cache is keyed by connection id, so each provider gets its own.
        .create_provider_connection(provider, provider, "apikey", "live", None, &data)
        .unwrap();
    let response = providers::dashboard_routes()
        .with_state(state)
        .oneshot(
            Request::builder()
                .uri(format!("/api/providers/{provider}/models"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap()
}

#[tokio::test]
async fn nous_live_catalog_is_normalised_and_routed() {
    let payload = json!({"data": [
        {"id": "vendor/text", "name": "Vendor", "context_length": 131072,
         "top_provider": {"max_completion_tokens": 8192}},
        {"id": "vendor/image", "architecture": {"output_modalities": ["image"]}},
        {"id": "nousresearch/hermes", "description": "first party",
         "architecture": {"output_modalities": ["text"]}}
    ]});
    let out = live_models("nous", payload.clone()).await;
    assert_eq!(
        out["models"],
        json!([
            {"id": "nous/nousresearch/hermes", "name": "nousresearch/hermes",
             "description": "first party", "upstreamModelId": "nousresearch/hermes"},
            {"id": "nous/vendor/text", "name": "Vendor", "contextLength": 131072,
             "maxOutputTokens": 8192, "upstreamModelId": "vendor/text"}
        ])
    );

    // Another provider's feed keeps the generic listing.
    let other = live_models("openrouter", payload).await;
    let ids: Vec<&str> = other["models"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["id"].as_str())
        .collect();
    assert_eq!(ids, ["vendor/text", "vendor/image", "nousresearch/hermes"]);
}
