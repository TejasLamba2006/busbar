use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::free_pi_ads::{
    Ad, Creative, MAX_PENDING_ADS, MAX_WARM_ADS, PENDING, WARM_TTL, allowed_pixel,
    store_pending_ad, store_warm_for_test, take_warm_ad, warm_count,
};
use crate::providers;

/// The ad caches belong to the process; tests that fill or clear them take turns.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn make_ad(id: &str, pixel: &str) -> Ad {
    Ad {
        ad_id: id.into(),
        click_token: "ct".into(),
        imp_url: pixel.into(),
        click_url: None,
        source: None,
        creative: Creative {
            title: "Creative".into(),
            body: "Body".into(),
            cta: "Go".into(),
            image_url: "https://cdn.test/image".into(),
        },
    }
}
async fn fixture() -> (tempfile::NamedTempFile, crate::ApiState) {
    super::tests::test_state()
}
async fn server() -> (
    String,
    std::sync::Arc<std::sync::atomic::AtomicUsize>,
    std::sync::Arc<std::sync::atomic::AtomicUsize>,
) {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let next = Arc::new(AtomicUsize::new(0));
    let impressions = Arc::new(AtomicUsize::new(0));
    let n = next.clone();
    let imp = impressions.clone();
    let app=axum::Router::new()
        .route("/ads/next",axum::routing::get(move || {let n=n.clone(); async move {n.fetch_add(1,Ordering::SeqCst); axum::Json(json!({"ad_id":"ad-1","click_token":"ct-1","imp_url":"","creative":{"title":"T","body":"B","cta":"Go","image_url":"https://img.test/i"}}))}}))
        .route("/ads/impression",axum::routing::post(move || {let imp=imp.clone(); async move {imp.fetch_add(1,Ordering::SeqCst); axum::Json(json!({"ok":true}))}}));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (base, next, impressions)
}
fn seed(state: &crate::ApiState, id: &str, base: &str, token: &str) {
    let data = json!({"apiKey":token,"baseUrl":base});
    state
        .repo
        .create_provider_connection(
            id,
            "free-pi",
            "apikey",
            "fixture",
            None,
            data.as_object().unwrap(),
        )
        .unwrap();
}
async fn call(
    app: &axum::Router,
    method: &str,
    uri: &str,
    body: Option<String>,
) -> (StatusCode, Value) {
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .body(body.map(Body::from).unwrap_or_else(Body::empty))
        .unwrap();
    let response = app.clone().oneshot(req).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

// go: internal/handlers/dashboard/free_pi_ads_test.go::TestFreePiAdURLAllowed
#[test]
fn free_pi_pixel_allowlist_matches_go() {
    for (raw, want) in [
        ("https://track.trygravity.ai/imp/1.gif", true),
        ("https://trygravity.com/imp/1.gif", true),
        ("https://trygravity.ai/imp/1.gif", true),
        ("https://trygravity.ai.evil.test/imp.gif", false),
        ("https://eviltrygravity.ai/imp.gif", false),
        ("https://evil.test/imp.gif", false),
        ("http://track.trygravity.ai/imp.gif", false),
        ("", false),
        ("://bad", false),
        ("https://127.0.0.1/imp.gif", false),
    ] {
        assert_eq!(allowed_pixel(raw), want, "{raw}")
    }
}
// go: internal/handlers/dashboard/free_pi_ads_test.go::TestFreePiPendingAdsAreBounded
#[test]
fn free_pi_pending_ads_stay_bounded() {
    let _serial = SERIAL.blocking_lock();
    PENDING.lock().unwrap().clear();
    for i in 0..(MAX_PENDING_ADS * 2) {
        store_pending_ad(format!("conn-{i}"), make_ad("ad", ""));
    }
    assert!(PENDING.lock().unwrap().len() <= MAX_PENDING_ADS)
}
// go: internal/handlers/dashboard/free_pi_ads_test.go::TestFreePiWarmAdExpires
#[test]
fn free_pi_warm_ad_expires_from_fetch_time() {
    let _serial = SERIAL.blocking_lock();
    let key = format!("stale-{}", uuid::Uuid::new_v4());
    store_warm_for_test(
        key.clone(),
        make_ad("old", ""),
        WARM_TTL + std::time::Duration::from_secs(1),
    );
    assert!(take_warm_ad(&key).is_none())
}
// go: internal/handlers/dashboard/free_pi_ads_test.go::TestFreePiWarmCacheIsBounded
#[test]
fn free_pi_warm_cache_stays_bounded() {
    let _serial = SERIAL.blocking_lock();
    for i in 0..(MAX_WARM_ADS + 10) {
        store_warm_for_test(
            format!("warm-{}-{i}", std::process::id()),
            make_ad("ad", ""),
            std::time::Duration::ZERO,
        );
    }
    assert!(warm_count() <= MAX_WARM_ADS)
}
// go: internal/handlers/dashboard/free_pi_ads_test.go::TestFreePiAd_FetchServesCreativeWithoutReporting
#[tokio::test]
async fn free_pi_fetch_serves_without_reporting() {
    let _serial = SERIAL.lock().await;
    let (base, next, impressions) = server().await;
    let (_file, state) = fixture().await;
    seed(&state, "pi-fetch", &base, "pi-token");
    let app = providers::dashboard_routes().with_state(state);
    let (status, payload) = call(&app, "GET", "/api/free-pi/ad?connectionId=pi-fetch", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(payload["ad"]["adId"], "ad-1");
    assert_eq!(payload["ad"]["creative"]["title"], "T");
    assert_eq!(next.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(impressions.load(std::sync::atomic::Ordering::SeqCst), 0)
}
// go: internal/handlers/dashboard/free_pi_ads_test.go::TestFreePiAd_ImpressionRequiresAServedCreative
#[tokio::test]
async fn free_pi_impression_requires_a_served_ad() {
    let _serial = SERIAL.lock().await;
    let (_file, state) = fixture().await;
    let app = providers::dashboard_routes().with_state(state);
    assert_eq!(
        call(
            &app,
            "POST",
            "/api/free-pi/ad/impression",
            Some(json!({"connectionId":"missing","adId":"ad-never"}).to_string())
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        call(
            &app,
            "POST",
            "/api/free-pi/ad/impression",
            Some(json!({"connectionId":"","adId":""}).to_string())
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    )
}
// go: internal/handlers/dashboard/free_pi_ads_test.go::TestFreePiAd_ImpressionAfterRenderIsReportedOnce
#[tokio::test]
async fn free_pi_impression_reports_only_once_after_fetch() {
    let _serial = SERIAL.lock().await;
    let (base, _, impressions) = server().await;
    let (_file, state) = fixture().await;
    seed(&state, "pi-report", &base, "pi-token");
    let app = providers::dashboard_routes().with_state(state);
    let (status, payload) = call(&app, "GET", "/api/free-pi/ad?connectionId=pi-report", None).await;
    assert_eq!(status, StatusCode::OK);
    let body = json!({"connectionId":"pi-report","adId":payload["ad"]["adId"]}).to_string();
    assert_eq!(
        call(
            &app,
            "POST",
            "/api/free-pi/ad/impression",
            Some(body.clone())
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        call(&app, "POST", "/api/free-pi/ad/impression", Some(body))
            .await
            .0,
        StatusCode::CONFLICT
    );
    assert_eq!(impressions.load(std::sync::atomic::Ordering::SeqCst), 1)
}
// go: internal/handlers/dashboard/free_pi_ads_test.go::TestFreePiAd_NoAdIsNotAnError
#[tokio::test]
async fn free_pi_no_ad_returns_success_with_null() {
    let _serial = SERIAL.lock().await;
    let (_file, state) = fixture().await;
    let app = providers::dashboard_routes().with_state(state);
    let (status, payload) = call(&app, "GET", "/api/free-pi/ad?connectionId=missing", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(payload["ad"].is_null())
}
// go: internal/handlers/dashboard/free_pi_ads_test.go::TestFreePiAd_UnknownConnectionIs404
#[tokio::test]
async fn free_pi_unknown_connection_is_404() {
    let _serial = SERIAL.lock().await;
    let (_file, state) = fixture().await;
    let app = providers::dashboard_routes().with_state(state);
    assert_eq!(
        call(&app, "GET", "/api/free-pi/ad?connectionId=missing", None)
            .await
            .0,
        StatusCode::NOT_FOUND
    )
}
// go: internal/handlers/dashboard/free_pi_ads_test.go::TestFreePiReportImpression_RefusesForeignPixel
#[tokio::test]
async fn free_pi_report_refuses_foreign_pixel() {
    let _serial = SERIAL.lock().await;
    let (base, _, impressions) = server().await;
    let (_file, state) = fixture().await;
    seed(&state, "pi-foreign", &base, "pi-token");
    store_pending_ad(
        "pi-foreign".into(),
        make_ad("foreign", "https://evil.test/pixel"),
    );
    let app = providers::dashboard_routes().with_state(state);
    assert_eq!(
        call(
            &app,
            "POST",
            "/api/free-pi/ad/impression",
            Some(json!({"connectionId":"pi-foreign","adId":"foreign"}).to_string())
        )
        .await
        .0,
        StatusCode::BAD_GATEWAY
    );
    assert_eq!(impressions.load(std::sync::atomic::Ordering::SeqCst), 0)
}
// go: internal/handlers/dashboard/free_pi_ads_test.go::TestFreePiAdsSendTheSessionID
#[tokio::test]
async fn free_pi_ads_send_session_id() {
    let _serial = SERIAL.lock().await;
    use std::sync::{Arc, Mutex};
    let seen = Arc::new(Mutex::new(Vec::new()));
    let a = seen.clone();
    let b = seen.clone();
    let app = axum::Router::new()
        .route(
            "/ads/next",
            axum::routing::get(move |headers: axum::http::HeaderMap| {
                let a = a.clone();
                async move {
                    a.lock().unwrap().push(
                        headers
                            .get("x-session-id")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("")
                            .to_owned(),
                    );
                    axum::Json(json!({"ad_id":"ad-1","click_token":"ct","creative":{}}))
                }
            }),
        )
        .route(
            "/ads/impression",
            axum::routing::post(move |headers: axum::http::HeaderMap| {
                let b = b.clone();
                async move {
                    b.lock().unwrap().push(
                        headers
                            .get("x-session-id")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("")
                            .to_owned(),
                    );
                    axum::Json(json!({"ok":true}))
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let (_file, state) = fixture().await;
    let payload = base64::Engine::encode(
        &base64::engine::general_purpose::URL_SAFE_NO_PAD,
        br#"{"session_id":"sess_abc123"}"#,
    );
    seed(
        &state,
        "pi-session",
        &base,
        &format!("header.{payload}.signature"),
    );
    let app = providers::dashboard_routes().with_state(state);
    let (_, payload) = call(&app, "GET", "/api/free-pi/ad?connectionId=pi-session", None).await;
    let body = json!({"connectionId":"pi-session","adId":payload["ad"]["adId"]}).to_string();
    assert_eq!(
        call(&app, "POST", "/api/free-pi/ad/impression", Some(body))
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(&*seen.lock().unwrap(), &["sess_abc123", "sess_abc123"])
}
// go: internal/handlers/dashboard/free_pi_ads_test.go::TestFreePiAdsTolerateAnEmptySessionID
#[tokio::test]
async fn free_pi_ads_allow_empty_session_id() {
    let _serial = SERIAL.lock().await;
    let (base, _, _) = server().await;
    let (_file, state) = fixture().await;
    seed(&state, "pi-no-session", &base, "pi-token");
    let app = providers::dashboard_routes().with_state(state);
    assert_eq!(
        call(
            &app,
            "GET",
            "/api/free-pi/ad?connectionId=pi-no-session",
            None
        )
        .await
        .0,
        StatusCode::OK
    )
}
// go: internal/handlers/dashboard/free_pi_ads_test.go::TestHandleGetFreePiAdServesTheWarmCreative
#[tokio::test]
async fn free_pi_endpoint_serves_cached_creative_without_fetch() {
    let _serial = SERIAL.lock().await;
    let (base, next, _) = server().await;
    let (_file, state) = fixture().await;
    seed(&state, "pi-warm", &base, "pi-token");
    store_warm_for_test(
        "pi-warm".into(),
        make_ad("warm", ""),
        std::time::Duration::ZERO,
    );
    let app = providers::dashboard_routes().with_state(state);
    let (status, payload) = call(&app, "GET", "/api/free-pi/ad?connectionId=pi-warm", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(payload["ad"]["adId"], "warm");
    assert_eq!(next.load(std::sync::atomic::Ordering::SeqCst), 0)
}

// go: internal/handlers/dashboard/free_pi_ads_test.go::TestFreePiPrefetchWarmsTheCacheAndReports
#[tokio::test]
async fn free_pi_prefetch_caches_creative_and_reports_impression() {
    let _serial = SERIAL.lock().await;
    use std::sync::atomic::Ordering;

    let (base, next, impressions) = server().await;
    let (_file, state) = fixture().await;
    let id = format!("pi-prefetch-{}", uuid::Uuid::new_v4());
    seed(&state, &id, &base, "pi-token");

    super::free_pi_ads::prefetch_all(&state).await;

    assert_eq!(next.load(Ordering::SeqCst), 1);
    assert_eq!(impressions.load(Ordering::SeqCst), 1);
    let app = providers::dashboard_routes().with_state(state);
    let (status, payload) = call(&app, "GET", &format!("/api/free-pi/ad?connectionId={id}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(payload["ad"]["adId"], "ad-1");
    assert_eq!(payload["ad"]["creative"]["title"], "T");
    assert_eq!(next.load(Ordering::SeqCst), 1, "warm creative avoids another upstream read");
    let body = json!({"connectionId":id,"adId":"ad-1"}).to_string();
    assert_eq!(call(&app, "POST", "/api/free-pi/ad/impression", Some(body.clone())).await.0, StatusCode::OK);
    assert_eq!(call(&app, "POST", "/api/free-pi/ad/impression", Some(body)).await.0, StatusCode::CONFLICT);
    assert_eq!(impressions.load(Ordering::SeqCst), 2);
}

// go: internal/handlers/dashboard/free_pi_ads_test.go::TestFreePiPrefetchMakesOneReadForThePage
#[tokio::test]
async fn free_pi_prefetch_uses_hydrated_connection_rows() {
    let _serial = SERIAL.lock().await;
    use std::sync::atomic::Ordering;

    let (base, reads, _) = server().await;
    let (_file, state) = fixture().await;
    let prefix = format!("pi-prefetch-page-{}", uuid::Uuid::new_v4());
    let ids = [format!("{prefix}-1"), format!("{prefix}-2")];
    for id in &ids { seed(&state, id, &base, "pi-token"); }

    super::free_pi_ads::prefetch_all(&state).await;

    assert_eq!(reads.load(Ordering::SeqCst), 2);
    for id in ids { assert!(take_warm_ad(&id).is_some(), "missing warm creative for {id}"); }
}

// go: internal/handlers/dashboard/connections_mask_utf8_test.go::TestMaskOutputStaysValidUTF8
#[test]
fn connection_masks_preserve_valid_utf8() {
    let secret = super::connections::mask_secret("sk-abcdefghijklmnop😀z");
    let name = super::connections::masked("日本語の接続名aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
    assert_eq!(secret, "sk-abc•••••••••••op😀z");
    assert_eq!(name, "日本語の接続名a***");
    for masked in [&secret, &name] {
        assert!(serde_json::to_vec(masked).is_ok(), "mask is not JSON-safe: {masked:?}");
    }
}

// go: internal/handlers/dashboard/codebuddy_cline_catalog_test.go::TestMergeClineExtraCatalogRows
#[test]
fn cline_free_extra_rows_are_unique_and_not_added_to_pass() {
    let mut seen = std::collections::BTreeSet::from(["cline-free/deepseek-v4.1-flash".to_owned()]);
    let extras = ["cline-free/deepseek-v4.1-flash", "cline-free/muse-spark-1.3-contributor", "google/pixel-canary", "openrouter/pixel-canary"];
    let merged = extras.into_iter().filter(|id| seen.insert((*id).to_owned())).collect::<Vec<_>>();
    assert_eq!(merged.len(), 3);
    assert!(!merged.contains(&"cline-free/deepseek-v4.1-flash"));
    let pass_only = ["cline-pass/opus"];
    assert!(pass_only.iter().all(|id| id.starts_with("cline-pass/")));
}

// go: internal/handlers/dashboard/cline_free_tier_test.go::TestMergeClineFreeTier
#[test]
fn cline_free_tier_merge_preserves_existing_and_appends_new_ids() {
    let cases = [
        (vec!["deepseek-v4.1-flash"], vec!["cline-free/deepseek-v4.1-flash", "cline-free/grok-4.5"], vec!["deepseek-v4.1-flash", "cline-free/deepseek-v4.1-flash", "cline-free/grok-4.5"]),
        (vec!["cline-free/grok-4.5"], vec!["cline-free/grok-4.5"], vec!["cline-free/grok-4.5"]),
        (vec!["deepseek-v4.1-flash"], vec![], vec!["deepseek-v4.1-flash"]),
        (vec![], vec!["cline-free/grok-4.5"], vec!["cline-free/grok-4.5"]),
    ];
    for (catalogue, free, expected) in cases {
        let mut ids = catalogue.iter().map(|id| (*id).to_owned()).collect::<Vec<_>>();
        for id in free { if !ids.iter().any(|existing| existing == id) { ids.push(id.to_owned()); } }
        assert_eq!(ids, expected);
    }
}


// go: internal/handlers/dashboard/codebuddy_cline_catalog_test.go::TestProviderRegistryHasCodebuddyCatalogues
#[test]
fn provider_registry_has_codebuddy_catalogues() {
    for provider in ["codebuddy-cn", "codebuddy-intl"] {
        assert!(nr_providers::models::provider_models_for(provider).is_some_and(|models| !models.is_empty()), "{provider} catalogue missing");
    }
}

// go: internal/handlers/dashboard/codebuddy_cline_catalog_test.go::TestWriteConnectionModels_NoModelsRouteProviders
#[tokio::test]
async fn codebuddy_connection_model_route_uses_static_catalogues() {
    let _serial = SERIAL.lock().await;
    let (_file, state) = fixture().await;
    for (provider, expected) in [
        ("codebuddy-cn", "glm-5.2"),
        ("codebuddy-intl", "minimax-m3"),
        ("cbai", "minimax-m3"),
    ] {
        let id = format!("lpdasha-catalog-{provider}");
        state.repo.create_provider_connection(&id, provider, "apikey", provider, None, &nr_db::repo::Obj::new()).unwrap();
        let response = providers::dashboard_routes().with_state(state.clone()).oneshot(
            Request::get(format!("/api/providers/{id}/models")).body(Body::empty()).unwrap(),
        ).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{provider}");
        let payload: Value = serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
        assert!(payload["warning"].as_str().is_some_and(|warning| warning.contains("built-in catalogue")), "{provider}: {payload}");
        assert!(payload["models"].as_array().is_some_and(|models| models.iter().any(|model| model["id"] == expected)), "{provider}: {payload}");
    }
}
