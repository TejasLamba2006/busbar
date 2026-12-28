use crate::dashboard_routes;
use crate::endpoint::TEST_ENDPOINTS;
use crate::flows::pkce_core::short_hash;
use crate::test_support::{assert_sealed, call, json_request, raw_data, test_state, with_vault};
use axum::{Router, http::StatusCode};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use busbar_api::ApiState;
use rsa::{Oaep, RsaPrivateKey, pkcs1::DecodeRsaPrivateKey, rand_core::OsRng};
use serde_json::{Value, json};
use sha2::Sha256;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

/// Serves `build(own_url)` on a loopback port, for mocks that must quote their own address.
async fn serve_with_url(build: impl FnOnce(String) -> Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let router = build(url.clone());
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    url
}

async fn exchange(
    state: &ApiState,
    endpoints: Vec<(&'static str, String)>,
    path: &str,
    body: Value,
) -> (StatusCode, Value) {
    TEST_ENDPOINTS
        .scope(
            endpoints,
            call(
                dashboard_routes(state.clone()),
                json_request("POST", path, &body.to_string()),
            ),
        )
        .await
}

fn stored(state: &ApiState, id: &str) -> busbar_db::repo::ProviderConnection {
    state
        .repo
        .get_provider_connection_by_id(id)
        .unwrap()
        .expect("connection row")
}

// go: internal/handlers/oauth/ide_seal_test.go::TestHandleWindsurfExchange_SealsCredentialsAcrossRelogin
#[tokio::test]
async fn windsurf_exchange_stays_sealed_across_relogin() {
    const API_KEY: &str = "sk-ws-vault-secret";
    const SEAT: &str = "/exa.seat_management_pb.SeatManagementService";
    let mock = serve_with_url(|own| {
        Router::new().fallback(move |uri: axum::http::Uri| {
            let own = own.clone();
            async move {
                match uri.path().strip_prefix(SEAT) {
                    Some("/RegisterUser") => axum::Json(json!({"apiKey": API_KEY, "apiServerUrl": own})),
                    Some("/GetOneTimeAuthToken") => axum::Json(json!({"authToken": "ws-one-time"})),
                    Some("/GetCurrentUser") => {
                        axum::Json(json!({"user": {"email": "ws@example.com", "name": "WS User"}}))
                    }
                    _ => axum::Json(Value::Null),
                }
            }
        })
    })
    .await;
    let endpoints = || vec![("https://register.windsurf.com", mock.clone())];
    let (state, _dir) = test_state();
    with_vault(&state);

    let (status, out) = exchange(
        &state,
        endpoints(),
        "/api/oauth/windsurf/exchange",
        json!({"code": "http://127.0.0.1:0/callback?access_token=ws-firebase-1", "name": "Initial Windsurf"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{out}");
    let id = format!("windsurf-{}", short_hash(API_KEY));
    assert!(
        !raw_data(&state, &id).contains(API_KEY),
        "windsurf apiKey/accessToken not redacted at rest after create"
    );
    assert_sealed(&state, &id, &[API_KEY]);

    let (status, out) = exchange(
        &state,
        endpoints(),
        "/api/oauth/windsurf/exchange",
        json!({"code": API_KEY, "name": "Relogin Windsurf"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_sealed(&state, &id, &[API_KEY]);
    assert_eq!(stored(&state, &id).name.as_deref(), Some("Relogin Windsurf"));
}

// go: internal/handlers/oauth/ide_seal_test.go::TestHandleTraeExchange_SealsTokensAndPreservesRefreshOnRelogin
#[tokio::test]
async fn trae_exchange_stays_sealed_and_keeps_the_refresh_token_on_relogin() {
    const ACCESS: &str = "trae-at-secret";
    const REFRESH: &str = "trae-rt-secret";
    let user_calls = Arc::new(AtomicUsize::new(0));
    let counter = user_calls.clone();
    let mock = serve_with_url(move |_| {
        Router::new().fallback(move |uri: axum::http::Uri| {
            let counter = counter.clone();
            async move {
                match uri.path() {
                    "/cloudide/api/v3/trae/oauth/ExchangeToken" => {
                        axum::Json(json!({"Result": {"AccessToken": ACCESS, "RefreshToken": REFRESH}}))
                    }
                    "/cloudide/api/v3/trae/GetUserInfo" => {
                        let email = if counter.fetch_add(1, Ordering::SeqCst) == 0 {
                            "trae@example.com"
                        } else {
                            "trae-relogin@example.com"
                        };
                        axum::Json(json!({"Result": {"Email": email, "ScreenName": "Trae User"}}))
                    }
                    _ => axum::Json(Value::Null),
                }
            }
        })
    })
    .await;
    let endpoints = || vec![("https://api.marscode.com", mock.clone())];
    let (state, _dir) = test_state();
    with_vault(&state);

    let (status, out) = exchange(
        &state,
        endpoints(),
        "/api/oauth/trae/exchange",
        json!({
            "code": format!("http://127.0.0.1:0/callback?refreshToken={REFRESH}&loginHost=trae.ai"),
            "name": "Initial Trae",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{out}");
    let id = format!("trae-{}", short_hash(ACCESS));
    assert_sealed(&state, &id, &[ACCESS, REFRESH]);

    // Relogin through paste-token mode, where the new request carries no refreshToken: the row
    // must stay sealed AND keep the refresh token stored before.
    let (status, out) = exchange(
        &state,
        endpoints(),
        "/api/oauth/trae/exchange",
        json!({"code": ACCESS, "name": "Relogin Trae"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_sealed(&state, &id, &[ACCESS, REFRESH]);
    assert_eq!(
        stored(&state, &id).name.as_deref(),
        Some("trae-relogin@example.com")
    );
}

// go: internal/handlers/oauth/ide_seal_test.go::TestHandleZedExchange_SealsCredentialsAcrossRelogin
#[tokio::test]
async fn zed_exchange_stays_sealed_across_relogin() {
    const ACCESS: &str = "zed-at-secret";
    let user_calls = Arc::new(AtomicUsize::new(0));
    let counter = user_calls.clone();
    let mock = serve_with_url(move |_| {
        Router::new().route(
            "/client/users/me",
            axum::routing::get(move || {
                let first = counter.fetch_add(1, Ordering::SeqCst) == 0;
                async move {
                    let email = if first { "zed@example.com" } else { "zed-relogin@example.com" };
                    axum::Json(json!({"email": email, "name": "Zed User", "default_organization_id": "org-1"}))
                }
            }),
        )
    })
    .await;
    let endpoints = || vec![("https://cloud.zed.dev", mock.clone())];
    let (state, _dir) = test_state();
    with_vault(&state);

    let (status, authorize) = call(
        dashboard_routes(state.clone()),
        json_request("GET", "/api/oauth/zed/authorize", ""),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{authorize}");
    let verifier = authorize["codeVerifier"].as_str().expect("verifier").to_owned();
    let pem = URL_SAFE_NO_PAD
        .decode(verifier.strip_prefix("zed-rsa-pkcs1:").expect("verifier prefix"))
        .unwrap();
    let private = RsaPrivateKey::from_pkcs1_pem(std::str::from_utf8(&pem).unwrap()).unwrap();
    let cipher = private
        .to_public_key()
        .encrypt(&mut OsRng, Oaep::new::<Sha256>(), ACCESS.as_bytes())
        .unwrap();
    let callback = format!(
        "http://127.0.0.1:58443/?user_id=u1&access_token={}",
        URL_SAFE_NO_PAD.encode(cipher)
    );

    let (status, out) = exchange(
        &state,
        endpoints(),
        "/api/oauth/zed/exchange",
        json!({"code": callback, "codeVerifier": verifier, "name": "Initial Zed"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{out}");
    let id = format!("zed-{}", short_hash(ACCESS));
    assert_sealed(&state, &id, &[ACCESS]);

    let (status, out) = exchange(
        &state,
        endpoints(),
        "/api/oauth/zed/exchange",
        json!({"code": callback, "codeVerifier": verifier, "name": "Relogin Zed"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_sealed(&state, &id, &[ACCESS]);
    assert_eq!(
        stored(&state, &id).name.as_deref(),
        Some("zed-relogin@example.com")
    );
}
