mod common;

use common::fixture;
use serde_json::Value;
use tower::ServiceExt;

async fn request(f: &common::Fixture, uri: &str) -> (axum::http::StatusCode, Value) {
    let response = f
        .app()
        .oneshot(
            axum::http::Request::builder()
                .uri(uri)
                .body(axum::body::Body::empty())
                .expect("request"),
        )
        .await
        .expect("route");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 32 << 20)
        .await
        .expect("body");
    (status, serde_json::from_slice(&bytes).expect("JSON"))
}

fn ids(data: &Value) -> Vec<&str> {
    data["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| entry["id"].as_str())
        .collect()
}

// go: internal/handlers/chat/models_lookup_scope_test.go::TestModelLookup_AgreesWithConnectedListing
#[tokio::test]
async fn model_lookup_matches_connected_listing() {
    let f = fixture();
    f.insert_conn(
        "codex",
        "codex-connected",
        1,
        r#"{"apiKey":"key","providerSpecificData":{"enabledModels":["gpt-6-astra"]}}"#,
    );
    let listed = request(&f, "/models?connected=1").await;
    assert!(ids(&listed.1).contains(&"cx/gpt-6-astra"));
    let (status, value) = request(&f, "/models/cx/gpt-6-astra").await;
    assert_eq!(status, axum::http::StatusCode::OK);
    assert_eq!(value["id"], "cx/gpt-6-astra");
}

// go: internal/handlers/chat/models_lookup_scope_test.go::TestModelLookup_FreshInstallStaysPermissive
#[tokio::test]
async fn model_lookup_remains_permissive_on_fresh_install() {
    let f = fixture();
    let (status, value) = request(&f, "/models/openai/gpt-4o").await;
    assert_eq!(status, axum::http::StatusCode::OK);
    assert_eq!(value["id"], "openai/gpt-4o");
}

// go: internal/handlers/chat/models_lookup_scope_test.go::TestModelLookup_ConnectedModelStillResolves
#[tokio::test]
async fn connected_model_resolves_by_published_id() {
    let f = fixture();
    f.insert_conn(
        "codex",
        "codex-connected",
        1,
        r#"{"apiKey":"key","providerSpecificData":{"enabledModels":["gpt-6-astra"]}}"#,
    );
    let (status, value) = request(&f, "/models/cx/gpt-6-astra").await;
    assert_eq!(status, axum::http::StatusCode::OK);
    assert_eq!(value["id"], "cx/gpt-6-astra");
}

// go: internal/handlers/chat/models_lookup_scope_test.go::TestModelLookup_UnknownModelStill404
#[tokio::test]
async fn unknown_model_lookup_stays_not_found() {
    let f = fixture();
    let (status, _) = request(&f, "/models/not-a-provider/not-a-model").await;
    assert_eq!(status, axum::http::StatusCode::NOT_FOUND);
}
