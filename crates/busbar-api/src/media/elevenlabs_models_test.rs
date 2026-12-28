use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, SystemTime},
};

use axum::{Router, extract::State, http::HeaderMap, http::StatusCode, routing::get};
use serde_json::{Value, json};

use super::{CACHE, fetch_models, handler};
use crate::media::test_support::{serve, state};

const CATALOG: &str = r#"{"models":[{"model_id":"eleven_v3","name":"Eleven v3","can_do_text_to_speech":true},{"model_id":"eleven_turbo_v2_5","name":"Turbo v2.5","description":"fast","can_do_text_to_speech":true},{"model_id":"scribe_v1","name":"Scribe","can_do_text_to_speech":false},{"model_id":"eleven_alpha","name":"Alpha","can_do_text_to_speech":true,"requires_alpha_access":true},{"model_id":"","name":"skipped"}]}"#;

async fn upstream(calls: Arc<AtomicUsize>) -> String {
    let address = serve(
        Router::new()
            .route(
                "/",
                get(
                    |State(calls): State<Arc<AtomicUsize>>, headers: HeaderMap| async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        if headers.get("xi-api-key").map(|v| v.as_bytes()) != Some(b"test-key") {
                            return (StatusCode::UNAUTHORIZED, String::new());
                        }
                        (StatusCode::OK, CATALOG.to_owned())
                    },
                ),
            )
            .with_state(calls),
    )
    .await;
    format!("http://{address}/")
}

// go: internal/handlers/media/elevenlabs_models_test.go::TestFetchElevenLabsModels_LiveCatalogAndCache
#[tokio::test]
async fn live_catalog_filters_and_caches() {
    let calls = Arc::new(AtomicUsize::new(0));
    let url = upstream(calls.clone()).await;
    let client = reqwest::Client::new();
    let models = fetch_models(&client, &url, "test-key").await.unwrap();
    assert_eq!(
        models.len(),
        2,
        "non-TTS, alpha-gated and empty ids skipped: {models:?}"
    );
    assert_eq!(models[0]["id"], "eleven_v3");
    assert_eq!(models[0]["name"], "Eleven v3");
    assert_eq!(models[0]["kind"], "tts");
    assert_eq!(models[1]["description"], "fast");
    fetch_models(&client, &url, "test-key").await.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1, "24h cache");
    // A different key is a different cache entry: the stub rejects it.
    assert!(fetch_models(&client, &url, "other-key").await.is_err());
}

// go: internal/handlers/media/elevenlabs_models_test.go::TestFetchElevenLabsModels_NoKey
#[tokio::test]
async fn missing_key_is_an_error() {
    assert!(
        fetch_models(&reqwest::Client::new(), "http://127.0.0.1:1/", "")
            .await
            .is_err()
    );
}

// go: internal/handlers/media/elevenlabs_models_test.go::TestFetchElevenLabsModels_CacheExpiry
#[tokio::test]
async fn expired_cache_entry_refetches() {
    CACHE.lock().unwrap().insert(
        "stale-key".into(),
        (
            SystemTime::now() - Duration::from_secs(25 * 60 * 60),
            vec![json!({"id": "old"})],
        ),
    );
    // A dead URL proves the stale entry was not served.
    assert!(
        fetch_models(
            &reqwest::Client::new(),
            "http://127.0.0.1:1/unreachable",
            "stale-key"
        )
        .await
        .is_err()
    );
}

// go: internal/handlers/media/elevenlabs_models_test.go::TestHandleElevenLabsTTSModels_StaticFallback
#[tokio::test]
async fn route_serves_static_catalog_without_a_key() {
    let (_dir, state) = state();
    let response = axum::response::IntoResponse::into_response(
        handler(
            axum::extract::State(state),
            axum::extract::Query(serde_json::from_value(json!({})).unwrap()),
        )
        .await,
    );
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(body["source"], "static");
    let models = body["models"].as_array().unwrap();
    assert!(!models.is_empty());
    assert!(models.iter().all(|model| model["kind"] == "tts"));
}
