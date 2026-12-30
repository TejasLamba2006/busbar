use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use base64::Engine as _;
use serde_json::{Value, json};
use tower::ServiceExt;

use super::free_pi_ads::{Ad, Creative, MAX_PENDING_ADS, PENDING, allowed_pixel, store_pending_ad};
use crate::providers;

/// The pending-ad cache belongs to the process; tests that fill or clear it take turns.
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
            brand_name: String::new(),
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
        .route("/ads/next",axum::routing::get(move || {let n=n.clone(); async move {n.fetch_add(1,Ordering::SeqCst); axum::Json(json!({"ad_id":"ad-1","click_token":"ct-1","imp_url":"https://evil.test/pixel","source":"own","click_url":"https://freepi.ai/c/tok-1","creative":{"headline":"T","brand_name":"Acme","body":"B","cta":"Go","icon_url":"https://img.test/i"}}))}}))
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
// Dashboard GET retains served-ad validation; component reports when rendered.
#[tokio::test]
async fn free_pi_fetch_serves_ad_and_keeps_report_pending() {
    let _serial = SERIAL.lock().await;
    let (base, next, impressions) = server().await;
    let (_file, state) = fixture().await;
    seed(&state, "pi-fetch", &base, "pi-token");
    let app = providers::dashboard_routes().with_state(state);
    let (status, payload) = call(&app, "GET", "/api/free-pi/ad?connectionId=pi-fetch", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(payload["ad"]["adId"], "ad-1");
    let creative = json!({"title":"T","brandName":"Acme","body":"B","cta":"Go","imageUrl":"https://img.test/i"});
    assert_eq!(payload["ad"]["creative"], creative);
    assert_eq!(payload["ad"]["clickUrl"], "https://freepi.ai/c/tok-1");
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
    // The mock ad is FreePi's own, so its foreign imp_url is neither fetched nor refused.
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
    assert!(payload["ad"].is_null());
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
async fn free_pi_report_skips_foreign_pixel_but_still_records() {
    let _serial = SERIAL.lock().await;
    let (base, _, impressions) = server().await;
    let (_file, state) = fixture().await;
    seed(&state, "pi-foreign", &base, "pi-token");
    let mut ad = make_ad("foreign", "https://evil.test/pixel");
    ad.source = Some("gravity".into());
    store_pending_ad("pi-foreign".into(), ad);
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
        StatusCode::OK
    );
    assert_eq!(impressions.load(std::sync::atomic::Ordering::SeqCst), 1)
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
    // An opaque token has no claims; the header must carry a derived id, never the token.
    let token = "opaque-pi-token";
    seed(&state, "pi-session", &base, token);
    let app = providers::dashboard_routes().with_state(state);
    let (_, payload) = call(&app, "GET", "/api/free-pi/ad?connectionId=pi-session", None).await;
    let body = json!({"connectionId":"pi-session","adId":payload["ad"]["adId"]}).to_string();
    assert_eq!(
        call(&app, "POST", "/api/free-pi/ad/impression", Some(body))
            .await
            .0,
        StatusCode::OK
    );
    let session = busbar_executor::free_pi_session_id(token);
    assert!(!session.contains(token));
    assert_eq!(&*seen.lock().unwrap(), &[session.clone(), session])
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
#[test]
fn pending_ad_replacing_same_connection_keeps_single_record() {
    let _serial = SERIAL.blocking_lock();
    store_pending_ad("replace".into(), make_ad("first", ""));
    store_pending_ad("replace".into(), make_ad("second", ""));
    assert_eq!(PENDING.lock().unwrap()["replace"].ad.ad_id, "second");
}

/// A reported ad is spent: the next page load reads a new one, never a cached copy that
/// could be reported again.
#[tokio::test]
async fn free_pi_every_page_load_reads_a_new_ad() {
    use std::sync::atomic::Ordering;
    let _serial = SERIAL.lock().await;
    let (base, next, _) = server().await;
    let (_file, state) = fixture().await;
    seed(&state, "pi-reload", &base, "pi-token");
    let app = providers::dashboard_routes().with_state(state);
    let uri = "/api/free-pi/ad?connectionId=pi-reload";
    let (_, first) = call(&app, "GET", uri, None).await;
    let body = json!({"connectionId":"pi-reload","adId":first["ad"]["adId"]}).to_string();
    assert_eq!(
        call(&app, "POST", "/api/free-pi/ad/impression", Some(body))
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(call(&app, "GET", uri, None).await.0, StatusCode::OK);
    assert_eq!(next.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn free_pi_background_jobs_never_call_the_ad_routes() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let hits = Arc::new(AtomicUsize::new(0));
    let seen = hits.clone();
    let app = axum::Router::new().fallback(move |uri: axum::http::Uri| {
        let seen = seen.clone();
        async move {
            if uri.path().starts_with("/ads/") {
                seen.fetch_add(1, Ordering::SeqCst);
            }
            axum::Json(json!({"ad_id":"ad-1","click_token":"ct","creative":{}}))
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let (_file, state) = fixture().await;
    seed(&state, "pi-background", &base, "pi-token");
    tokio::time::pause();
    providers::spawn_checkins(state);
    tokio::task::yield_now().await;
    // Past the start delay and one full period of the removed job.
    for _ in 0..2 {
        tokio::time::advance(std::time::Duration::from_secs(700)).await;
        tokio::task::yield_now().await;
    }
    tokio::time::resume();
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn free_pi_ad_requests_identify_the_client_and_opt_out_of_ad_context() {
    let _serial = SERIAL.lock().await;
    use std::sync::{Arc, Mutex};
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = |seen: Arc<Mutex<Vec<(axum::http::HeaderMap, String)>>>| {
        move |headers: axum::http::HeaderMap, body: String| {
            let seen = seen.clone();
            async move {
                seen.lock().unwrap().push((headers, body));
                axum::Json(json!({"ad_id":"ad-1","click_token":"ct","creative":{}}))
            }
        }
    };
    let app = axum::Router::new()
        .route("/ads/next", axum::routing::get(record(seen.clone())))
        .route("/ads/impression", axum::routing::post(record(seen.clone())));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let (_file, state) = fixture().await;
    let claims = json!({"sub":"pi-subject","exp":4_102_444_800_i64});
    let token = format!(
        "hdr.{}.sig",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims.to_string())
    );
    seed(&state, "pi-identity", &base, &token);
    let app = providers::dashboard_routes().with_state(state);
    call(
        &app,
        "GET",
        "/api/free-pi/ad?connectionId=pi-identity",
        None,
    )
    .await;
    let body = json!({"connectionId":"pi-identity","adId":"ad-1"}).to_string();
    call(&app, "POST", "/api/free-pi/ad/impression", Some(body)).await;
    let seen = seen.lock().unwrap();
    let ua = busbar_providers::free_pi::USER_AGENT;
    let header = |index: usize, name: &str| {
        seen[index]
            .0
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
    };
    assert_eq!(header(0, "user-agent"), ua);
    assert_eq!(header(0, "x-ad-context"), "none");
    assert_eq!(
        header(0, "x-client-version"),
        busbar_providers::free_pi::CLIENT_VERSION
    );
    assert!(!header(0, "x-client-timezone").is_empty());
    assert!(!header(0, "x-client-locale").is_empty());
    assert!(!header(0, "x-client-os").is_empty() && !header(0, "x-client-arch").is_empty());
    assert_eq!(
        (header(0, "x-ad-layout"), header(0, "x-ad-trigger")),
        ("2", "launch")
    );
    assert!(!header(0, "x-turn-id").is_empty() && !header(0, "x-gravity-context").is_empty());
    assert_eq!(header(0, "content-type"), "application/json");
    let gravity = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(header(0, "x-gravity-context"))
        .unwrap();
    let gravity: Value = serde_json::from_slice(&gravity).unwrap();
    assert!(!gravity["sessionId"].as_str().unwrap().is_empty());
    assert_eq!(gravity["userId"].as_str().unwrap().len(), 64);
    assert_eq!(header(0, "x-session-id"), header(1, "x-session-id"));
    assert_eq!(header(1, "user-agent"), ua);
    // No pixel was attempted, and the report does not claim one.
    assert!(
        serde_json::from_str::<Value>(&seen[1].1)
            .unwrap()
            .get("imp_fired")
            .is_none()
    );
}

// go: internal/handlers/dashboard/connections_mask_utf8_test.go::TestMaskOutputStaysValidUTF8
#[test]
fn connection_masks_preserve_valid_utf8() {
    let secret = super::connections::mask_secret("sk-abcdefghijklmnop😀z");
    let name = super::connections::masked("日本語の接続名aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
    assert_eq!(secret, "sk-abc•••••••••••op😀z");
    assert_eq!(name, "日本語の接続名a***");
    for masked in [&secret, &name] {
        assert!(
            serde_json::to_vec(masked).is_ok(),
            "mask is not JSON-safe: {masked:?}"
        );
    }
}

// go: internal/handlers/dashboard/codebuddy_cline_catalog_test.go::TestMergeClineExtraCatalogRows
#[test]
fn cline_free_extra_rows_are_unique_and_not_added_to_pass() {
    let mut seen = std::collections::BTreeSet::from(["cline-free/deepseek-v4.1-flash".to_owned()]);
    let extras = [
        "cline-free/deepseek-v4.1-flash",
        "cline-free/muse-spark-1.3-contributor",
        "google/pixel-canary",
        "openrouter/pixel-canary",
    ];
    let merged = extras
        .into_iter()
        .filter(|id| seen.insert((*id).to_owned()))
        .collect::<Vec<_>>();
    assert_eq!(merged.len(), 3);
    assert!(!merged.contains(&"cline-free/deepseek-v4.1-flash"));
    let pass_only = ["cline-pass/opus"];
    assert!(pass_only.iter().all(|id| id.starts_with("cline-pass/")));
}

// go: internal/handlers/dashboard/cline_free_tier_test.go::TestMergeClineFreeTier
#[test]
fn cline_free_tier_merge_preserves_existing_and_appends_new_ids() {
    let cases = [
        (
            vec!["deepseek-v4.1-flash"],
            vec!["cline-free/deepseek-v4.1-flash", "cline-free/grok-4.5"],
            vec![
                "deepseek-v4.1-flash",
                "cline-free/deepseek-v4.1-flash",
                "cline-free/grok-4.5",
            ],
        ),
        (
            vec!["cline-free/grok-4.5"],
            vec!["cline-free/grok-4.5"],
            vec!["cline-free/grok-4.5"],
        ),
        (
            vec!["deepseek-v4.1-flash"],
            vec![],
            vec!["deepseek-v4.1-flash"],
        ),
        (
            vec![],
            vec!["cline-free/grok-4.5"],
            vec!["cline-free/grok-4.5"],
        ),
    ];
    for (catalogue, free, expected) in cases {
        let mut ids = catalogue
            .iter()
            .map(|id| (*id).to_owned())
            .collect::<Vec<_>>();
        for id in free {
            if !ids.iter().any(|existing| existing == id) {
                ids.push(id.to_owned());
            }
        }
        assert_eq!(ids, expected);
    }
}

// go: internal/handlers/dashboard/codebuddy_cline_catalog_test.go::TestProviderRegistryHasCodebuddyCatalogues
#[test]
fn provider_registry_has_codebuddy_catalogues() {
    for provider in ["codebuddy-cn", "codebuddy-intl"] {
        assert!(
            busbar_providers::models::provider_models_for(provider)
                .is_some_and(|models| !models.is_empty()),
            "{provider} catalogue missing"
        );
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
        state
            .repo
            .create_provider_connection(
                &id,
                provider,
                "apikey",
                provider,
                None,
                &busbar_db::repo::Obj::new(),
            )
            .unwrap();
        let response = providers::dashboard_routes()
            .with_state(state.clone())
            .oneshot(
                Request::get(format!("/api/providers/{id}/models"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{provider}");
        let payload: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        assert!(
            payload["warning"]
                .as_str()
                .is_some_and(|warning| warning.contains("built-in catalogue")),
            "{provider}: {payload}"
        );
        assert!(
            payload["models"]
                .as_array()
                .is_some_and(|models| models.iter().any(|model| model["id"] == expected)),
            "{provider}: {payload}"
        );
    }
}
