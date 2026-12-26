use std::sync::atomic::{AtomicUsize, Ordering};

use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::freebuff_ads::{Ad, Creative, MAX_PENDING_ADS, PENDING, store_pending_ad};
use crate::providers;

/// The ad caches belong to the process; tests that fill or clear them take turns.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn state_and_connection(state: &crate::ApiState, id: &str, base: &str) {
    let data = json!({"authToken":"fb-secret-token","baseUrl":base});
    state
        .repo
        .create_provider_connection(
            id,
            "freebuff",
            "oauth",
            "Freebuff",
            None,
            data.as_object().unwrap(),
        )
        .unwrap();
}
fn reset_pending() {
    PENDING.lock().unwrap().clear();
}

// go: internal/handlers/dashboard/freebuff_ads_test.go::TestFreebuffAd_FetchAndImpressionCycle
#[tokio::test]
async fn freebuff_ad_fetch_and_impression_cycle() {
    let _serial = SERIAL.lock().await;
    reset_pending();
    let impressions = std::sync::Arc::new(AtomicUsize::new(0));
    let count = impressions.clone();
    let server = axum::Router::new()
        .route("/api/v1/ads", axum::routing::post(|| async { axum::Json(json!({"ads":[{"title":"Build with Buffy","adText":"Free AI coding for everyone","cta":"Learn More","clickUrl":"https://freebuff.com/start","impUrl":"https://codebuff.com/imp/test-token-123","favicon":"https://freebuff.com/favicon.ico","sponsorName":"Codebuff Inc","brandColor":"#10b981"}]}) ) }))
        .route("/api/v1/ads/impression", axum::routing::post(move |axum::Json(body): axum::Json<Value>| {
            let count = count.clone();
            async move {
                assert_eq!(body["impUrl"], "https://codebuff.com/imp/test-token-123");
                assert_eq!(body["mode"], "LITE");
                assert_eq!(body["surface"], "cli_chat");
                count.fetch_add(1, Ordering::SeqCst);
                axum::Json(json!({"recorded":true}))
            }
        }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(listener, server).await.unwrap();
    });
    let (_file, state) = super::tests::test_state();
    state_and_connection(&state, "fb-cycle", &base);
    let app = providers::dashboard_routes().with_state(state);
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/freebuff/ad?connectionId=fb-cycle")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let payload: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
    let ad_id = payload["ad"]["adId"].as_str().unwrap();
    assert_eq!(payload["ad"]["creative"]["title"], "Build with Buffy");
    let body = json!({"connectionId":"fb-cycle","adId":ad_id}).to_string();
    for expected in [StatusCode::OK, StatusCode::CONFLICT] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/freebuff/ad/impression")
                    .header("content-type", "application/json")
                    .body(Body::from(body.clone()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), expected);
    }
    assert_eq!(impressions.load(Ordering::SeqCst), 1);
}

// go: internal/handlers/dashboard/freebuff_ads_test.go::TestFreebuffAd_NoFillReturnsNull
#[tokio::test]
async fn freebuff_no_fill_returns_null_ad() {
    let _serial = SERIAL.lock().await;
    reset_pending();
    let server = axum::Router::new().route(
        "/api/v1/ads",
        axum::routing::post(|| async { (StatusCode::NO_CONTENT, "") }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(listener, server).await.unwrap();
    });
    let (_file, state) = super::tests::test_state();
    state_and_connection(&state, "fb-empty", &base);
    let response = providers::dashboard_routes()
        .with_state(state)
        .oneshot(
            Request::builder()
                .uri("/api/freebuff/ad?connectionId=fb-empty")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let payload: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert!(payload["ad"].is_null());
}

// go: internal/handlers/dashboard/freebuff_ads_test.go::TestFreebuffAd_UnknownConnectionIs404
#[tokio::test]
async fn freebuff_unknown_connection_is_not_found() {
    let _serial = SERIAL.lock().await;
    reset_pending();
    let (_file, state) = super::tests::test_state();
    let response = providers::dashboard_routes()
        .with_state(state)
        .oneshot(
            Request::builder()
                .uri("/api/freebuff/ad?connectionId=unknown")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

// go: internal/handlers/dashboard/freebuff_ads_test.go::TestFreebuffAd_EvictsOldestWhenFull
#[test]
fn freebuff_pending_entries_evict_at_capacity() {
    let _serial = SERIAL.blocking_lock();
    reset_pending();
    for i in 0..(MAX_PENDING_ADS * 2) {
        store_pending_ad(
            format!("conn-{i}"),
            Ad {
                ad_id: format!("ad-{i}"),
                click_url: None,
                creative: Creative {
                    title: None,
                    body: None,
                    cta: None,
                    image_url: None,
                    sponsor_name: None,
                    brand_color: None,
                },
                imp_url: String::new(),
            },
        );
    }
    assert_eq!(PENDING.lock().unwrap().len(), MAX_PENDING_ADS);
}
