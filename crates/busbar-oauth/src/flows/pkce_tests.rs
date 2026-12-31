use super::super::{
    pkce_core::{self, *},
    redirect::{CHATGPT_REDIRECT_URI, CODEX_REDIRECT_URI},
};
use crate::test_support::{make_id_token, serve, test_state};
use axum::{
    Router,
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
};
use busbar_auth::client_routes::{ClientSession, Principal};
use base64::{Engine, engine::general_purpose::URL_SAFE, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use tower::ServiceExt;

pub(super) async fn body_of(response: axum::response::Response) -> (StatusCode, String) {
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .expect("body");
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

fn host_headers(host: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert("host", host.parse().expect("host header"));
    headers
}

fn claude_config(token_url: &str) -> PkceConfig {
    PkceConfig {
        client_id: "cid".into(),
        token_url: token_url.into(),
        scope: "s".into(),
        exchange_json: true,
        include_state: true,
        conn_prefix: "claude-",
        display: "Claude",
        ..PkceConfig::default()
    }
}

fn authorize_query(provider: &str) -> HashMap<String, String> {
    HashMap::from([("provider".to_owned(), provider.to_owned())])
}

// go: internal/handlers/oauth/pkce_test.go::TestHandlePKCEAuthorize_shapes
#[tokio::test]
async fn pkce_authorize_shapes() {
    let cases: [(&str, &[&str]); 4] = [
        (
            "claude",
            &[
                "claude.ai/oauth/authorize",
                "code_challenge=",
                "code_challenge_method=S256",
                "code=true",
                "9d1c250a",
            ],
        ),
        (
            "codex",
            &[
                "auth.openai.com/oauth/authorize",
                "code_challenge=",
                "originator=codex_cli_rs",
                "app_EMoamEEZ73f0CkXaXp7hrann",
            ],
        ),
        (
            "xai",
            &[
                "auth.x.ai",
                "code_challenge=",
                "plan=generic",
                "referrer=cli-proxy-api",
            ],
        ),
        (
            "gitlab",
            &["gitlab.com/oauth/authorize", "code_challenge=", "scope=api"],
        ),
    ];
    for (provider, wants) in cases {
        let (state, _dir) = test_state();
        let response = pkce_core::authorize(
            &state,
            &pkce_lookup,
            &authorize_query(provider),
            &HeaderMap::new(),
        )
        .await;
        let (status, body) = body_of(response).await;
        assert_eq!(status, StatusCode::OK, "{provider}: {body}");
        for want in wants {
            assert!(
                body.contains(want),
                "{provider}: response missing {want:?}: {body}"
            );
        }
    }
}

// go: internal/handlers/oauth/pkce_test.go::TestHandlePKCEAuthorize_badProvider
#[tokio::test]
async fn pkce_authorize_bad_provider() {
    let (state, _dir) = test_state();
    let response = pkce_core::authorize(
        &state,
        &pkce_lookup,
        &authorize_query("google"),
        &HeaderMap::new(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

// go: internal/handlers/oauth/pkce_test.go::TestHandlePKCEExchange_variants
#[tokio::test]
async fn pkce_exchange_variants() {
    let seen: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
    let record = |tag: &'static str, seen: Arc<Mutex<Vec<(String, String)>>>| {
        move |headers: HeaderMap| {
            let seen = Arc::clone(&seen);
            async move {
                let content_type = headers
                    .get("content-type")
                    .and_then(|value| value.to_str().ok())
                    .unwrap_or_default()
                    .to_owned();
                seen.lock().unwrap().push((tag.to_owned(), content_type));
                if tag == "claude" {
                    r#"{"access_token":"ca","refresh_token":"cr","expires_in":3600,"scope":"s"}"#
                        .to_owned()
                } else {
                    let id_token = make_id_token(&json!({
                        "email": "dev@example.com",
                        CODEX_AUTH_CLAIM_KEY: {"chatgpt_account_id": "acct-1"},
                    }));
                    format!(
                        r#"{{"access_token":"xa","refresh_token":"xr","expires_in":3600,"id_token":"{id_token}"}}"#
                    )
                }
            }
        }
    };
    let claude_url = serve(Router::new().route(
        "/",
        axum::routing::post(record("claude", Arc::clone(&seen))),
    ))
    .await;
    let codex_url =
        serve(Router::new().route("/", axum::routing::post(record("codex", Arc::clone(&seen)))))
            .await;
    let lookup = move |provider: &str| match provider {
        "claude" => Some(claude_config(&claude_url)),
        "codex" => Some(PkceConfig {
            client_id: "cid".into(),
            token_url: codex_url.clone(),
            scope: "s".into(),
            conn_prefix: "cx-",
            display: "Codex",
            email_from_id_token: true,
            ..PkceConfig::default()
        }),
        _ => None,
    };
    for (provider, payload) in [
        (
            "claude",
            r#"{"provider":"claude","code":"c","codeVerifier":"v","state":"s"}"#,
        ),
        (
            "codex",
            r#"{"provider":"codex","code":"c","codeVerifier":"v"}"#,
        ),
    ] {
        let (state, _dir) = test_state();
        let response =
            pkce_core::exchange(&state, &lookup, payload.as_bytes(), &HeaderMap::new(), Principal::Master).await;
        let (status, body) = body_of(response).await;
        assert_eq!(status, StatusCode::OK, "{provider}: {body}");
        assert!(
            body.contains(r#""status":"authorized""#),
            "{provider}: {body}"
        );
    }
    let seen = seen.lock().unwrap();
    assert!(
        seen.contains(&("claude".into(), "application/json".into())),
        "{seen:?}"
    );
    assert!(
        seen.contains(&("codex".into(), "application/x-www-form-urlencoded".into())),
        "{seen:?}"
    );
}

// go: internal/handlers/oauth/pkce_exchange_error_test.go::TestHandlePKCEExchange_TokenErrorSurfacing
#[tokio::test]
async fn pkce_exchange_token_error_surfacing() {
    let proxy_page = format!(
        "<!DOCTYPE html> <!--[if lt IE 7]> <html class=\"no-js ie6 oldie\" lang=\"en-US\"> <![endif]--> <head><title>pestit.eu | 502: Bad gateway</title></head><body><div id=\"cf-wrapper\"><h1><span>Bad gateway</span> <span class=\"code-label\">Error code 502</span></h1>{}</div></body></html>",
        "<div>cloudflare error details padding</div>".repeat(200)
    );
    let cases = [
        (
            StatusCode::BAD_GATEWAY,
            proxy_page,
            "non-JSON body from 127.0.0.1:",
            "<html",
        ),
        (
            StatusCode::BAD_REQUEST,
            r#"{"error":"invalid_grant","error_description":"Authorization code has expired"}"#
                .to_owned(),
            "Authorization code has expired (invalid_grant",
            "",
        ),
        (
            StatusCode::BAD_REQUEST,
            r#"{"error":"invalid_client"}"#.to_owned(),
            "invalid_client",
            "",
        ),
    ];
    for (status, body, want, not_want) in cases {
        let base = serve(Router::new().route(
            "/",
            axum::routing::post(move || {
                let body = body.clone();
                async move { (status, body).into_response() }
            }),
        ))
        .await;
        let lookup = move |provider: &str| (provider == "claude").then(|| claude_config(&base));
        let (state, _dir) = test_state();
        let response = pkce_core::exchange(
            &state,
            &lookup,
            br#"{"provider":"claude","code":"c","codeVerifier":"v","state":"s"}"#,
            &HeaderMap::new(),
            Principal::Master,
        )
        .await;
        let (status, text) = body_of(response).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY, "{text}");
        assert!(text.contains(want), "body missing {want:?}: {text}");
        if !not_want.is_empty() {
            assert!(
                !text.contains(not_want),
                "leaked the raw page: {} bytes",
                text.len()
            );
        }
        assert!(
            text.len() <= 1200,
            "error body is {} bytes, want a bounded message",
            text.len()
        );
    }
}

// go: internal/handlers/oauth/pkce_exchange_error_test.go::TestRequestToken_TransportErrorNamesEndpoint
#[tokio::test]
async fn request_token_transport_error_names_endpoint() {
    let mut exchange =
        PkceExchange::new(claude_config("http://127.0.0.1:1/v1/oauth/token"), "claude");
    exchange.code = "c".into();
    exchange.code_verifier = "v".into();
    exchange.state = "s".into();
    let fail = exchange
        .request_token(&reqwest::Client::new())
        .await
        .expect_err("expected a failure");
    assert!(fail.message.contains("127.0.0.1:1"), "{}", fail.message);
    assert_eq!(fail.status, StatusCode::BAD_GATEWAY);
}

// go: internal/handlers/oauth/chatgpt_test.go::TestHandlePKCEAuthorize_chatgpt
#[tokio::test]
async fn pkce_authorize_chatgpt() {
    let (state, _dir) = test_state();
    let response = pkce_core::authorize(
        &state,
        &pkce_lookup,
        &authorize_query("chatgpt"),
        &HeaderMap::new(),
    )
    .await;
    let (status, body) = body_of(response).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    for want in [
        "auth.openai.com/api/accounts/authorize",
        "redirect_uri=http%3A%2F%2F127.0.0.1%3A1456%2Fauth%2Fcallback",
        "resource=https%3A%2F%2Fapi.openai.com%2Fv1",
        "agent_name_hint=ChatGPT",
        "code_challenge_method=S256",
        "dynamic_agent_client",
        "nonce=",
        "chatgpt.tokens.use.direct",
    ] {
        assert!(
            body.contains(want),
            "authorize response missing {want:?}: {body}"
        );
    }
}

// go: internal/handlers/oauth/chatgpt_test.go::TestChatGptAuthorizeURL_issuedClientID
#[test]
fn chatgpt_authorize_url_issued_client_id() {
    let authorize = format!("{CHATGPT_ISSUER}/api/accounts/authorize");
    let scope = format!("openid {CHATGPT_PLAN_SCOPE}");
    let fresh = chatgpt_authorize_url(
        &authorize,
        "",
        CHATGPT_REDIRECT_URI,
        "state-1",
        "challenge-1",
        "nonce-1",
        &scope,
        "https://api.openai.com/v1",
    );
    assert!(fresh.contains("agent_name_hint=ChatGPT"), "{fresh}");
    assert!(fresh.contains("client_id=dynamic_agent_client"), "{fresh}");
    let issued = chatgpt_authorize_url(
        &authorize,
        "oaiapp_abc123",
        CHATGPT_REDIRECT_URI,
        "state-1",
        "challenge-1",
        "nonce-1",
        &scope,
        "https://api.openai.com/v1",
    );
    assert!(issued.contains("client_id=oaiapp_abc123"), "{issued}");
    assert!(!issued.contains("agent_name_hint"), "{issued}");
}

// go: internal/handlers/oauth/chatgpt_test.go::TestChatGptIssuedClientID_validation
#[test]
fn chatgpt_issued_client_id_validation() {
    for valid in ["oaiapp_abc123", "oaiapp_A-b_C9"] {
        assert_eq!(chatgpt_issued_client_id(valid), valid);
    }
    for invalid in [
        "",
        "app_EMoamEEZ73f0CkXaXp7hrann",
        "oaiapp_",
        "oaiapp_bad$char",
        "eyJhbGciOi",
    ] {
        assert_eq!(chatgpt_issued_client_id(invalid), "", "{invalid:?}");
    }
}

// go: internal/handlers/oauth/chatgpt_test.go::TestResolvePKCEExchange_chatgptRequiresIssuedClientID
#[tokio::test]
async fn resolve_pkce_exchange_chatgpt_requires_issued_client_id() {
    let http = reqwest::Client::new();
    let mut body = PkceExchangeBody {
        provider: "chatgpt".into(),
        code: "code-1".into(),
        code_verifier: "verifier-1".into(),
        redirect_uri: CHATGPT_REDIRECT_URI.into(),
        ..PkceExchangeBody::default()
    };
    let fail = resolve_pkce_exchange(&http, &pkce_lookup, &body, &HeaderMap::new())
        .await
        .err()
        .expect("exchange without an issued client id must fail");
    assert!(
        fail.message.contains("issued client id"),
        "{}",
        fail.message
    );

    body.client_id = "oaiapp_abc123".into();
    body.nonce = "nonce-1".into();
    let exchange = resolve_pkce_exchange(&http, &pkce_lookup, &body, &HeaderMap::new())
        .await
        .expect("resolve");
    assert_eq!(exchange.client_id, "oaiapp_abc123");
    assert_eq!(exchange.nonce, "nonce-1");
}

// go: internal/handlers/oauth/chatgpt_test.go::TestChatGptVerifyIdentity
#[test]
fn chatgpt_verify_identity_checks_claims() {
    let token = |claims: &Value| make_id_token(claims);
    let base = json!({
        "iss": CHATGPT_ISSUER, "aud": "oaiapp_abc123", "sub": "user-1",
        "email": "dev@example.com", "exp": 4102444800_i64, "nonce": "nonce-1",
    });
    let (subject, email) =
        chatgpt_verify_identity(&token(&base), "oaiapp_abc123", "nonce-1").expect("identity");
    assert_eq!(
        (subject.as_str(), email.as_str()),
        ("user-1", "dev@example.com")
    );
    for (key, value) in [
        ("nonce", json!("other")),
        ("iss", json!("https://evil.example")),
        ("aud", json!("someone-else")),
        ("exp", json!(1000)),
    ] {
        let mut claims = base.clone();
        claims[key] = value;
        assert!(
            chatgpt_verify_identity(&token(&claims), "oaiapp_abc123", "nonce-1").is_err(),
            "{key} must fail validation"
        );
    }
    assert!(chatgpt_verify_identity("not-a-jwt", "oaiapp_abc123", "nonce-1").is_err());
}

// go: internal/handlers/oauth/codex_proxy_test.go::TestCallbackRedirectURIFor
#[test]
fn callback_redirect_uri_for_follows_dashboard_except_fixed_providers() {
    let headers = host_headers("localhost:20130");
    let dashboard = "http://localhost:20130/callback";
    let override_uri = Some(dashboard);
    let codex = pkce_lookup("codex");
    let claude = pkce_lookup("claude");
    let gitlab = pkce_lookup("gitlab");
    assert_eq!(
        callback_redirect_uri_for(codex.as_ref(), override_uri, &headers),
        CODEX_REDIRECT_URI
    );
    assert_eq!(
        callback_redirect_uri_for(codex.as_ref(), None, &headers),
        CODEX_REDIRECT_URI
    );
    assert_eq!(
        callback_redirect_uri_for(claude.as_ref(), override_uri, &headers),
        dashboard
    );
    assert_eq!(
        callback_redirect_uri_for(gitlab.as_ref(), None, &headers),
        dashboard
    );
    assert_eq!(callback_redirect_uri_for(None, None, &headers), dashboard);
}

// go: internal/handlers/oauth/codex_proxy_test.go::TestExchangeRedirectURIFor_matchesAuthorizeLeg
#[test]
fn exchange_redirect_uri_for_matches_authorize_leg() {
    let headers = host_headers("localhost:20130");
    let codex = pkce_lookup("codex");
    let exchange = exchange_redirect_uri_for(
        codex.as_ref(),
        &headers,
        "http://localhost:20130/callback",
        "",
    );
    assert_eq!(exchange, CODEX_REDIRECT_URI);
    assert_eq!(
        exchange,
        callback_redirect_uri_for(codex.as_ref(), None, &headers)
    );
    let claude = pkce_lookup("claude");
    assert_eq!(
        exchange_redirect_uri_for(
            claude.as_ref(),
            &headers,
            "http://localhost:20131/callback",
            ""
        ),
        "http://localhost:20131/callback"
    );
}

// go: internal/handlers/oauth/codex_proxy_test.go::TestCodexAccountInfo
#[test]
fn codex_account_info_reads_namespaced_then_root_claims() {
    let claims = |value: Value| codex_account_info(&make_id_token(&value));
    let info = claims(
        json!({"email":"dev@example.com", CODEX_AUTH_CLAIM_KEY:{"chatgpt_account_id":"acct-primary","chatgpt_plan_type":"pro"}}),
    );
    assert_eq!(
        (
            info.email.as_str(),
            info.account_id.as_str(),
            info.plan_type.as_str()
        ),
        ("dev@example.com", "acct-primary", "pro")
    );
    let info =
        claims(json!({"email":"legacy@example.com","account_id":"acct-legacy","plan_type":"plus"}));
    assert_eq!(
        (
            info.email.as_str(),
            info.account_id.as_str(),
            info.plan_type.as_str()
        ),
        ("legacy@example.com", "acct-legacy", "plus")
    );
    let info = claims(
        json!({CODEX_AUTH_CLAIM_KEY:{"chatgpt_account_id":"acct-ns"},"account_id":"acct-root"}),
    );
    assert_eq!(info.account_id, "acct-ns");
    let info = claims(json!({CODEX_AUTH_CLAIM_KEY:{"chatgpt_account_id":42}}));
    assert_eq!(info, CodexAccountClaims::default());
    for raw in [
        String::new(),
        "opaque-token".to_owned(),
        "a.!!!!.c".to_owned(),
        format!("a.{}.c", URL_SAFE_NO_PAD.encode("not json")),
    ] {
        assert_eq!(
            codex_account_info(&raw),
            CodexAccountClaims::default(),
            "{raw:?}"
        );
    }
}

// go: internal/handlers/oauth/codex_proxy_test.go::TestDecodeJWTClaims_acceptsPaddedPayload
#[test]
fn decode_jwt_claims_accepts_padded_payload() {
    let payload = URL_SAFE.encode(br#"{"email":"padded@example.com"}"#);
    let claims = decode_jwt_claims(&format!("h.{payload}.s")).expect("padded payload decodes");
    assert_eq!(claims["email"], "padded@example.com");
}

// go: internal/handlers/oauth/codex_proxy_test.go::TestBuildConnectionData_storesCodexAccountClaims
#[tokio::test]
async fn build_connection_data_stores_codex_account_claims() {
    let exchange = PkceExchange::new(pkce_lookup("codex").expect("codex"), "codex");
    let tokens = PkceTokens {
        access_token: "at-1".into(),
        refresh_token: "rt-1".into(),
        id_token: make_id_token(
            &json!({"email":"dev@example.com", CODEX_AUTH_CLAIM_KEY:{"chatgpt_account_id":"acct-1","chatgpt_plan_type":"pro"}}),
        ),
        ..PkceTokens::default()
    };
    let (data, email) = exchange
        .build_connection_data(&reqwest::Client::new(), &tokens)
        .await
        .expect("build");
    assert_eq!(email, "dev@example.com");
    assert_eq!(
        (&data["accessToken"], &data["refreshToken"]),
        (&json!("at-1"), &json!("rt-1"))
    );
    assert!(
        data.contains_key("idToken"),
        "idToken must be kept so the executor can re-derive the account id"
    );
    assert_eq!(data["providerSpecificData"]["chatgptAccountId"], "acct-1");
    assert_eq!(data["providerSpecificData"]["chatgptPlanType"], "pro");
}

// go: internal/handlers/oauth/codex_proxy_test.go::TestBuildConnectionData_omitsEmptyProviderSpecificData
#[tokio::test]
async fn build_connection_data_omits_empty_provider_specific_data() {
    let exchange = PkceExchange::new(pkce_lookup("codex").expect("codex"), "codex");
    let tokens = PkceTokens {
        access_token: "at-1".into(),
        id_token: make_id_token(&json!({"email":"bare@example.com"})),
        ..PkceTokens::default()
    };
    let (data, _) = exchange
        .build_connection_data(&reqwest::Client::new(), &tokens)
        .await
        .expect("build");
    assert!(!data.contains_key("providerSpecificData"), "{data:?}");
}

// The production PKCE HTTP route must serialize its write against an in-flight refresh.
#[tokio::test]
async fn relogin_write_wins_over_in_flight_refresh_and_clears_park() {
    use busbar_auth::token_refresh::{RefreshedToken, TokenRefresher};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::Notify;

    struct GatedRefresh {
        started: Notify,
        finish: Notify,
        calls: AtomicUsize,
    }
    #[async_trait::async_trait]
    impl TokenRefresher for GatedRefresh {
        async fn refresh(
            &self,
            _provider: &str,
            _connection: &serde_json::Map<String, Value>,
        ) -> Result<RefreshedToken, busbar_core::Error> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.started.notify_one();
            self.finish.notified().await;
            Ok(RefreshedToken {
                access_token: "stale-refresh-access".into(),
                refresh_token: Some("stale-refresh-token".into()),
                expires_at: Some(chrono::Utc::now().timestamp() + 3600),
                ..Default::default()
            })
        }
    }

    let (state, _dir) = test_state();
    let (token_calls, profile_calls) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let token_started = Arc::new(tokio::sync::Notify::new());
    let (tokens, profiles, started) = (Arc::clone(&token_calls), Arc::clone(&profile_calls), Arc::clone(&token_started));
    let issuer = Router::new().fallback(move |uri: axum::http::Uri| {
        let (tokens, profiles, started) = (Arc::clone(&tokens), Arc::clone(&profiles), Arc::clone(&started));
        async move {
            if uri.path().ends_with("/oauth/token") {
                tokens.fetch_add(1, Ordering::SeqCst);
                started.notify_one();
                axum::Json(json!({"access_token":"initial-access","refresh_token":"relogin-refresh","expires_in":3600}))
            } else if uri.path().ends_with("/api/v4/user") {
                profiles.fetch_add(1, Ordering::SeqCst);
                axum::Json(json!({"email":"relogin@example.com"}))
            } else {
                axum::Json(json!({"unexpected":uri.path()}))
            }
        }
    });
    let issuer_url = serve(issuer).await;
    let id = format!("gl-{}", pkce_core::short_hash("initial-access"));
    let initial = serde_json::Map::from_iter([
        ("accessToken".into(), json!("initial-access")),
        ("refreshToken".into(), json!("initial-refresh")),
        ("testStatus".into(), json!("reauth_required")),
        ("oauthLockedUntil".into(), json!("2099-01-01T00:00:00Z")),
        ("expiresAt".into(), json!((chrono::Utc::now() - chrono::Duration::minutes(1)).to_rfc3339())),
    ]);
    state.repo.create_provider_connection(&id, "gitlab", "oauth", "old", None, &initial).unwrap();

    let refresher = Arc::new(GatedRefresh {
        started: Notify::new(),
        finish: Notify::new(),
        calls: AtomicUsize::new(0),
    });
    let chat = state.chat.clone().with_token_refresher(refresher.clone());
    let refresh_id = id.clone();
    let refresh_task = tokio::spawn(async move {
        busbar_chat::service::refresh_oauth_connection(
            &chat,
            &refresh_id,
            busbar_chat::service::RefreshMode::Expired { lead_seconds: 30 * 60 },
        ).await
    });
    refresher.started.notified().await;

    let app = super::super::pkce::routes(state.clone());
    let response_task = tokio::spawn(async move {
        app.oneshot(
            axum::http::Request::post("/api/oauth/pkce/exchange")
                .header("content-type", "application/json")
                .body(axum::body::Body::from(json!({
                    "provider":"gitlab", "code":"auth-code", "codeVerifier":"verifier",
                    "baseUrl":issuer_url,
                }).to_string()))
                .unwrap(),
        ).await.unwrap()
    });
    token_started.notified().await;
    assert_eq!(
        refresher.calls.load(Ordering::SeqCst),
        1,
        "refresh must hold lock while re-login token request is in flight"
    );
    refresher.finish.notify_one();

    let refreshed = refresh_task.await.unwrap().unwrap().unwrap();
    assert_eq!(serde_json::from_str::<Value>(&refreshed.data).unwrap()["accessToken"], "stale-refresh-access");
    let response = response_task.await.unwrap();
    let (status, body) = body_of(response).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let stored = state.repo.get_provider_connection_by_id(&id).unwrap().expect("row");
    let stored: Value = serde_json::from_str(&stored.data).unwrap();
    assert_eq!(stored["accessToken"], "initial-access");
    assert_eq!(stored["refreshToken"], "relogin-refresh");
    assert_ne!(stored["testStatus"], "reauth_required");
    assert_eq!(refresher.calls.load(Ordering::SeqCst), 1);
    assert_eq!(token_calls.load(Ordering::SeqCst), 1);
    assert_eq!(profile_calls.load(Ordering::SeqCst), 1);
}
// go: internal/handlers/oauth/codex_proxy_test.go::TestValidateCodexConnectionData
#[test]
fn validate_codex_connection_data_requires_account_id() {
    let good = json!({"providerSpecificData":{"chatgptAccountId":"acct-1"}});
    assert!(validate_codex_connection_data("codex", good.as_object().unwrap()).is_ok());
    let fail = validate_codex_connection_data("codex", &serde_json::Map::new())
        .expect_err("codex login without an account id must fail fast");
    assert_eq!(fail.status, StatusCode::BAD_GATEWAY);
    assert!(validate_codex_connection_data("claude", &serde_json::Map::new()).is_ok());
}

#[tokio::test]
async fn a_client_sign_in_is_stored_as_its_own_and_off_for_the_operator() {
    let url = serve(Router::new().route(
        "/",
        axum::routing::post(|| async { r#"{"access_token":"ca","refresh_token":"cr","expires_in":3600}"# }),
    ))
    .await;
    let lookup = move |_: &str| Some(claude_config(&url));
    let (state, _dir) = test_state();
    let session = ClientSession { key_id: "k1".into(), email: "a@acme.test".into() };
    let sign_in = |provider: &'static str| {
        let (state, lookup, session) = (&state, &lookup, session.clone());
        async move {
            let body = json!({"provider": provider, "code": "c", "codeVerifier": "v", "state": "s"}).to_string();
            body_of(pkce_core::exchange(state, lookup, body.as_bytes(), &HeaderMap::new(), Principal::Client(session)).await).await
        }
    };
    for _ in 0..2 {
        let (status, body) = sign_in("claude").await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    let rows = state.repo.get_provider_connections("", false).unwrap();
    assert_eq!(rows.len(), 1, "a second sign-in renews the first");
    assert_eq!((rows[0].provider.as_str(), rows[0].auth_type.as_str(), rows[0].is_active), ("claude", "oauth", 0));
    let data: Value = serde_json::from_str(&rows[0].data).unwrap();
    assert_eq!(data["refreshToken"], "cr");
    assert_eq!(data["providerSpecificData"]["ownerKeyId"], "k1");
    assert_eq!(sign_in("gitlab").await.0, StatusCode::BAD_REQUEST);
}
