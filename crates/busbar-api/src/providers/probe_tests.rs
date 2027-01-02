use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::tests::test_state;

use crate::providers;

use std::{sync::atomic::{AtomicUsize, Ordering}, sync::Arc};

#[tokio::test]
async fn compatible_probe_reads_node_url_and_persists_status() {
    let (_file, state) = test_state();
    let node = busbar_db::repo::Obj::from_iter([
        ("baseUrl".into(), json!("http://127.0.0.1:9/v1")),
        ("prefix".into(), json!("node")),
    ]);
    state
        .repo
        .create_provider_node(
            "openai-compatible-chat-probe",
            Some("openai-compatible"),
            Some("probe"),
            &node,
        )
        .unwrap();
    let connection = busbar_db::repo::Obj::from_iter([("apiKey".into(), json!("key"))]);
    state
        .repo
        .create_provider_connection(
            "probe-connection",
            "openai-compatible-chat-probe",
            "apikey",
            "probe",
            None,
            &connection,
        )
        .unwrap();
    let response = providers::dashboard_routes()
        .with_state(state.clone())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/connections/probe-connection/test")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let payload: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(payload["valid"], false);
    let stored = state
        .repo
        .get_provider_connection_by_id("probe-connection")
        .unwrap()
        .unwrap();
    let data: Value = serde_json::from_str(&stored.data).unwrap();
    assert_eq!(data["testStatus"], "error");
    assert!(data["lastError"].as_str().is_some());
}

#[tokio::test]
async fn api_key_probe_uses_configured_endpoint_and_persists_success() {
    let (_file, state) = test_state();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = axum::Router::new().fallback(axum::routing::any(|| async { (StatusCode::OK, "{}") }));
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let data = busbar_db::repo::Obj::from_iter([
        ("apiKey".into(), json!("local-test-key")),
        (
            "providerSpecificData".into(),
            json!({"baseUrl":format!("http://{address}/v1/chat/completions")}),
        ),
    ]);
    state
        .repo
        .create_provider_connection("live-probe", "openai", "apikey", "probe", None, &data)
        .unwrap();
    let response = providers::dashboard_routes()
        .with_state(state.clone())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/providers/live-probe/test")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let payload: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(payload["valid"], true);
    let stored = state
        .repo
        .get_provider_connection_by_id("live-probe")
        .unwrap()
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&stored.data).unwrap()["testStatus"],
        "active"
    );
}

// go: internal/handlers/dashboard/connection_probe_test.go::TestTestConnection_OAuthRefreshesExpiredToken
#[tokio::test]
async fn oauth_probe_refreshes_and_persists_new_credentials() {
    let (_file, state) = test_state();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            axum::Router::new().fallback(|| async { StatusCode::OK }),
        )
        .await
        .unwrap();
    });
    let payload = busbar_db::repo::Obj::from_iter([
        ("accessToken".into(), json!("expired")),
        ("refreshToken".into(), json!("refresh")),
        ("expiresAt".into(), json!("2020-01-01T00:00:00Z")),
        (
            "providerSpecificData".into(),
            json!({"probeUrl":format!("http://{address}/user")}),
        ),
    ]);
    state
        .repo
        .create_provider_connection(
            "oauth-probe",
            "opencode-go",
            "oauth",
            "probe",
            None,
            &payload,
        )
        .unwrap();
    let token_refresher = std::sync::Arc::new(ProbeRefresher);
    let mut state = state;
    state.token_refresher = token_refresher.clone();
    // Refresh goes through the chat state's refresher, as in the server.
    state.chat = state.chat.clone().with_token_refresher(token_refresher);
    let response = providers::dashboard_routes()
        .with_state(state.clone())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/connections/oauth-probe/test")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let payload: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(payload["valid"], true);
    assert_eq!(payload["refreshed"], true);
    let stored = state
        .repo
        .get_provider_connection_by_id("oauth-probe")
        .unwrap()
        .unwrap();
    let data: Value = serde_json::from_str(&stored.data).unwrap();
    assert_eq!(data["accessToken"], "fresh-token");
    assert_eq!(data["refreshToken"], "fresh-refresh");
    assert_ne!(data["expiresAt"], "2020-01-01T00:00:00Z");
    server.abort();
}

// go: internal/handlers/dashboard/connection_probe_test.go::TestConnectionTokenExpired
#[test]
fn connection_token_expiry_uses_provider_refresh_lead() {
    use chrono::{Duration, Utc};

    let now = Utc::now();
    let cases = [
        ("missing expiresAt is not expired", "xai", None, false),
        ("unparsable expiresAt is not expired", "xai", Some("not-a-date"), false),
        ("past", "xai", Some("past"), true),
        ("inside the refresh lead", "xai", Some("inside"), true),
        ("far future", "xai", Some("far"), false),
        ("codex refreshes earlier than the default lead", "codex", Some("codex"), true),
        ("another provider keeps the default lead", "xai", Some("codex"), false),
        ("claude refreshes four hours out", "claude", Some("claude"), true),
    ];
    for (name, provider, value, expected) in cases {
        let raw_expiry = match value {
            None => None,
            Some("not-a-date") => Some("not-a-date".to_owned()),
            Some("past") => Some((now - Duration::hours(1)).to_rfc3339()),
            Some("inside") => Some((now + Duration::minutes(1)).to_rfc3339()),
            Some("far") => Some((now + Duration::hours(1)).to_rfc3339()),
            Some("codex") => Some((now + Duration::minutes(7)).to_rfc3339()),
            Some("claude") => Some((now + Duration::hours(3)).to_rfc3339()),
            _ => unreachable!(),
        };
        let got = super::probe::connection_token_expired(provider, raw_expiry.as_deref(), now);
        assert_eq!(got, expected, "{name}");
    }
}

struct ProbeRefresher;

#[async_trait::async_trait]
impl busbar_auth::token_refresh::TokenRefresher for ProbeRefresher {
    async fn refresh(
        &self,
        _provider: &str,
        _connection: &serde_json::Map<String, Value>,
    ) -> Result<busbar_auth::token_refresh::RefreshedToken, busbar_core::Error> {
        Ok(busbar_auth::token_refresh::RefreshedToken {
            access_token: "fresh-token".into(),
            refresh_token: Some("fresh-refresh".into()),
            expires_at: Some(chrono::Utc::now().timestamp() + 3600),
            extra: serde_json::Map::new(),
        })
    }
}

// go: internal/handlers/dashboard/connection_probe_opencode_test.go::TestOpencodeConsoleProbeConfig
#[test]
fn opencode_console_probe_config_uses_console_and_refreshes() {
    for provider in ["opencode-go", "opencode-zen"] {
        assert_eq!(super::probe::oauth_probe_url(provider, &serde_json::Map::new()), Some("https://opencode.ai/console/api/user"));
        assert!(super::probe::oauth_refreshable(provider));
    }
}

// go: internal/handlers/dashboard/connection_probe_opencode_test.go::TestTestConnection_OpencodeConsoleProbesMemberEndpoint
#[tokio::test]
async fn opencode_console_probe_checks_both_member_endpoints() {
    for provider in ["opencode-go", "opencode-zen"] {
        let (_file, state) = test_state();
        let seen = Arc::new(std::sync::Mutex::new(Vec::<(String, String, String, String)>::new()));
        let captured = seen.clone();
        let app = axum::Router::new().fallback(move |request: axum::extract::Request| {
            let captured = captured.clone();
            async move {
                captured.lock().unwrap().push((request.method().to_string(), request.uri().path().to_owned(), request.headers().get("authorization").and_then(|v| v.to_str().ok()).unwrap_or_default().to_owned(), request.headers().get("user-agent").and_then(|v| v.to_str().ok()).unwrap_or_default().to_owned()));
                (StatusCode::OK, r#"{"id":"user-1","email":"dev@example.com"}"#)
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
        let data = busbar_db::repo::Obj::from_iter([
            ("accessToken".into(), json!("console-access-token")),
            ("providerSpecificData".into(), json!({"probeUrl":format!("http://{address}/user")})),
        ]);
        state.repo.create_provider_connection(provider, provider, "oauth", "Console", None, &data).unwrap();
        let response = providers::dashboard_routes().with_state(state).oneshot(Request::builder().method("POST").uri(format!("/api/providers/{provider}/test")).body(Body::empty()).unwrap()).await.unwrap();
        let body: Value = serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
        assert_eq!(body["valid"], true, "{provider}: {body}");
        let seen = seen.lock().unwrap();
        assert_eq!(seen.as_slice(), [("GET".into(), "/user".into(), "Bearer console-access-token".into(), "opencode/1.18.31".into())]);
        assert_eq!(super::probe::oauth_probe_url(provider, &serde_json::Map::new()), Some("https://opencode.ai/console/api/user"));
        assert!(super::probe::oauth_refreshable(provider));
    }
}

// go: internal/handlers/dashboard/connection_probe_opencode_test.go::TestTestConnection_OpencodeConsoleRefreshesExpiredToken
#[tokio::test]
async fn opencode_console_probe_refreshes_expired_token() {
    let (_file, state) = test_state();
    let seen = Arc::new(std::sync::Mutex::new(String::new()));
    let captured = seen.clone();
    let app = axum::Router::new().fallback(move |request: axum::extract::Request| {
        let captured = captured.clone();
        async move {
            *captured.lock().unwrap() = request.headers().get("authorization").and_then(|v| v.to_str().ok()).unwrap_or_default().to_owned();
            (StatusCode::OK, r#"{"id":"user-1"}"#)
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
    let data = busbar_db::repo::Obj::from_iter([
        ("accessToken".into(), json!("stale")), ("refreshToken".into(), json!("refresh")),
        ("expiresAt".into(), json!("2020-01-01T00:00:00Z")),
        ("providerSpecificData".into(), json!({"probeUrl":format!("http://{address}/user")})),
    ]);
    state.repo.create_provider_connection("opencode-expired", "opencode-go", "oauth", "Console", None, &data).unwrap();
    let refresher = Arc::new(ProbeRefresher);
    let mut state = state;
    state.chat = state.chat.clone().with_token_refresher(refresher);
    let response = providers::dashboard_routes().with_state(state.clone()).oneshot(Request::builder().method("POST").uri("/api/connections/opencode-expired/test").body(Body::empty()).unwrap()).await.unwrap();
    let body: Value = serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(body["valid"], true, "{body}");
    assert_eq!(body["refreshed"], true);
    assert_eq!(*seen.lock().unwrap(), "Bearer fresh-token");
    let stored: Value = serde_json::from_str(&state.repo.get_provider_connection_by_id("opencode-expired").unwrap().unwrap().data).unwrap();
    assert_eq!(stored["accessToken"], "fresh-token");
    assert_ne!(stored["expiresAt"], "2020-01-01T00:00:00Z");
}

// go: internal/handlers/dashboard/connection_probe_test.go::TestTestConnection_GrokCLISoftFailKeepsConnectionActive
#[tokio::test]
async fn grok_cli_payment_required_keeps_connection_active() {
    let (_file, state) = test_state();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, axum::Router::new().fallback(|| async { StatusCode::PAYMENT_REQUIRED })).await.unwrap();
    });
    state.repo.create_provider_connection("grok-soft-fail", "grok-cli", "oauth", "Grok", None, &busbar_db::repo::Obj::from_iter([
        ("accessToken".into(), json!("token")),
        ("providerSpecificData".into(), json!({"probeUrl":format!("http://{address}/user")})),
    ])).unwrap();
    let (status, body) = super::go_probe_tests::post_test(&state, "grok-soft-fail", "").await;
    server.abort();
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["valid"], true);
    assert_eq!(body["error"], "Connected, but Grok Build credits are exhausted (spending limit). Add credits or upgrade SuperGrok.");
    let stored: Value = serde_json::from_str(&state.repo.get_provider_connection_by_id("grok-soft-fail").unwrap().unwrap().data).unwrap();
    assert_eq!(stored["testStatus"], "active");
    assert_eq!(stored["lastError"], body["error"]);
}

// go: internal/handlers/dashboard/connection_probe_test.go::TestTestConnection_OAuthRefreshRetryOn401
#[tokio::test]
async fn oauth_probe_refreshes_and_retries_after_unauthorized() {
    let (_file, state) = test_state();
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let app = axum::Router::new().fallback(move |request: axum::extract::Request| {
        let count = count.clone();
        async move {
            count.fetch_add(1, Ordering::SeqCst);
            if request.headers().get("authorization").and_then(|v| v.to_str().ok()) == Some("Bearer fresh-token") { StatusCode::OK } else { StatusCode::UNAUTHORIZED }
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
    let data = busbar_db::repo::Obj::from_iter([
        ("accessToken".into(), json!("dead")), ("refreshToken".into(), json!("refresh")),
        ("providerSpecificData".into(), json!({"probeUrl":format!("http://{address}/user")})),
    ]);
    state.repo.create_provider_connection("oauth-401-retry", "opencode-go", "oauth", "Console", None, &data).unwrap();
    let refresher = Arc::new(ProbeRefresher);
    let mut state = state;
    state.chat = state.chat.clone().with_token_refresher(refresher);
    let (status, body) = super::go_probe_tests::post_test(&state, "oauth-401-retry", "").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["valid"], true, "{body}");
    assert_eq!(body["refreshed"], true);
    assert!(calls.load(Ordering::SeqCst) >= 2);
    let stored: Value = serde_json::from_str(&state.repo.get_provider_connection_by_id("oauth-401-retry").unwrap().unwrap().data).unwrap();
    assert_eq!(stored["accessToken"], "fresh-token");
}

// go: internal/handlers/dashboard/connection_probe_test.go::TestTestConnection_CodexProbeSendsAccountIDHeader
#[tokio::test]
async fn codex_probe_sends_account_id_header() {
    let (_file, state) = test_state();
    let seen = Arc::new(std::sync::Mutex::new(None::<(String, String, String)>));
    let captured = seen.clone();
    let app = axum::Router::new().fallback(move |request: axum::extract::Request| {
        let captured = captured.clone();
        async move {
            let account_id = request.headers().get("chatgpt-account-id").and_then(|v| v.to_str().ok()).unwrap_or_default().to_owned();
            let method = request.method().to_string();
            let body = to_bytes(request.into_body(), usize::MAX).await.unwrap();
            *captured.lock().unwrap() = Some((method, account_id, String::from_utf8(body.to_vec()).unwrap()));
            StatusCode::BAD_REQUEST
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
    let data = busbar_db::repo::Obj::from_iter([
        ("accessToken".into(), json!("tok")),
        ("expiresAt".into(), json!("2099-01-01T00:00:00Z")),
        ("providerSpecificData".into(), json!({"chatgptAccountId":"acct-123","probeUrl":format!("http://{address}/codex")})),
    ]);
    state.repo.create_provider_connection("codex-account-header", "codex", "oauth", "Codex", None, &data).unwrap();
    let (status, body) = super::go_probe_tests::post_test(&state, "codex-account-header", "").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["valid"], true, "{body}");
    let seen = seen.lock().unwrap();
    let (method, account_id, body) = seen.as_ref().unwrap();
    assert_eq!(method, "POST");
    assert_eq!(account_id, "acct-123");
    let body: Value = serde_json::from_str(body).unwrap();
    assert_eq!(body["model"], "gpt-5.3-codex");
}

// go: internal/handlers/dashboard/connection_probe_test.go::TestTestConnection_NousOAuthUsesMintedAPIKey
#[tokio::test]
async fn nous_oauth_probe_uses_minted_api_key() {
    let (_file, state) = test_state();
    let seen = Arc::new(std::sync::Mutex::new(None::<(String, String, Value)>));
    let captured = seen.clone();
    let app = axum::Router::new().fallback(move |request: axum::extract::Request| {
        let captured = captured.clone();
        async move {
            let method = request.method().to_string();
            let auth = request.headers().get("authorization").and_then(|v| v.to_str().ok()).unwrap_or_default().to_owned();
            let body = to_bytes(request.into_body(), usize::MAX).await.unwrap();
            *captured.lock().unwrap() = Some((method, auth, serde_json::from_slice(&body).unwrap()));
            StatusCode::OK
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
    let data = busbar_db::repo::Obj::from_iter([
        ("accessToken".into(), json!("oauth-access-token")),
        ("apiKey".into(), json!("sk-nous-agent-minted")),
        ("expiresAt".into(), json!("2099-01-01T00:00:00Z")),
        ("providerSpecificData".into(), json!({"probeUrl":format!("http://{address}/chat")})),
    ]);
    state.repo.create_provider_connection("nous-minted-key", "nous", "oauth", "Nous OAuth", None, &data).unwrap();
    let (status, body) = super::go_probe_tests::post_test(&state, "nous-minted-key", "").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["valid"], true, "{body}");
    let seen = seen.lock().unwrap();
    let (method, auth, body) = seen.as_ref().unwrap();
    assert_eq!(method, "POST");
    assert_eq!(auth, "Bearer sk-nous-agent-minted");
    assert_eq!(body["model"], "poolside/laguna-xs-2.1:free");
}

// go: internal/handlers/dashboard/connection_probe_test.go::TestClassifyOAuthProbe
#[test]
fn oauth_probe_classification_matches_status_table() {
    for (status, accepted, soft, expected_valid, expected_message) in [
        (200, false, false, true, ""),
        (401, false, false, false, "Token invalid or revoked"),
        (403, false, false, false, "Access denied"),
        (500, false, false, false, "API returned 500"),
        (400, true, false, true, ""),
        (402, true, true, true, "credits exhausted"),
    ] {
        let result = super::probe::classify_oauth_status(status, if accepted { &[400, 402] } else { &[402] }, soft.then_some("credits exhausted"));
        assert_eq!(result.valid, expected_valid, "status {status}");
        assert_eq!(result.status, status, "status {status}");
        assert_eq!(result.message.as_deref().unwrap_or_default(), expected_message, "status {status}");
    }
}

// go: internal/handlers/dashboard/connection_probe_zed_test.go::TestProbeZedWalksBothAuthLayers
#[tokio::test]
async fn zed_probe_walks_identity_token_exchange_and_catalogue() {
    let (_file, state) = test_state();
    let auth_headers = Arc::new(std::sync::Mutex::new(Vec::<(String, String, String, String)>::new()));
    let captured = auth_headers.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = axum::Router::new()
        .route("/client/users/me", axum::routing::get({ let captured = captured.clone(); move |request: axum::extract::Request| { let captured = captured.clone(); async move { captured.lock().unwrap().push((request.method().to_string(), request.uri().path().to_owned(), request.headers().get("authorization").and_then(|v| v.to_str().ok()).unwrap_or_default().to_owned(), request.headers().get("x-zed-system-id").and_then(|v| v.to_str().ok()).unwrap_or_default().to_owned())); StatusCode::OK } } }))
        .route("/client/llm_tokens", axum::routing::post({ let captured = captured.clone(); move |request: axum::extract::Request| { let captured = captured.clone(); async move { captured.lock().unwrap().push((request.method().to_string(), request.uri().path().to_owned(), request.headers().get("authorization").and_then(|v| v.to_str().ok()).unwrap_or_default().to_owned(), request.headers().get("x-zed-system-id").and_then(|v| v.to_str().ok()).unwrap_or_default().to_owned())); axum::Json(json!({"token":"zed-llm-token"})) } } }))
        .route("/models", axum::routing::get(move |request: axum::extract::Request| { let captured = captured.clone(); async move { captured.lock().unwrap().push((request.method().to_string(), request.uri().path().to_owned(), request.headers().get("authorization").and_then(|v| v.to_str().ok()).unwrap_or_default().to_owned(), request.headers().get("x-zed-system-id").and_then(|v| v.to_str().ok()).unwrap_or_default().to_owned())); axum::Json(json!({"models":[{"id":"claude-haiku","is_disabled":false}]})) } }));
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let data = busbar_db::repo::Obj::from_iter([
        ("accessToken".into(), json!("account-token")),
        (
            "providerSpecificData".into(),
            json!({"userId":"zed-user","organizationId":"zed-org","systemId":"zed-system","zedBaseUrl":format!("http://{address}")}),
        ),
    ]);
    state
        .repo
        .create_provider_connection("zed-probe", "zed", "oauth", "zed", None, &data)
        .unwrap();
    let response = providers::dashboard_routes()
        .with_state(state.clone())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/connections/zed-probe/test")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let payload: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(payload["valid"], true);
    assert_eq!(payload["error"], Value::Null);
    assert_eq!(auth_headers.lock().unwrap().as_slice(), [("GET".into(), "/client/users/me".into(), "zed-user account-token".into(), "zed-system".into()), ("POST".into(), "/client/llm_tokens".into(), "zed-user account-token".into(), "zed-system".into()), ("GET".into(), "/models".into(), "Bearer zed-llm-token".into(), "zed-system".into())]);
}

// go: internal/handlers/dashboard/connection_probe_zed_test.go::TestProbeZedRejectsRevokedToken
#[tokio::test]
async fn zed_probe_rejects_revoked_token() {
    let (_file, state) = test_state();
    let app = axum::Router::new().fallback(|| async { StatusCode::UNAUTHORIZED });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
    let data = busbar_db::repo::Obj::from_iter([
        ("accessToken".into(), json!("account-token")),
        ("providerSpecificData".into(), json!({"userId":"zed-user","zedBaseUrl":format!("http://{address}")})),
    ]);
    state.repo.create_provider_connection("zed-revoked", "zed", "oauth", "zed", None, &data).unwrap();
    let response = providers::dashboard_routes().with_state(state).oneshot(Request::builder().method("POST").uri("/api/connections/zed-revoked/test").body(Body::empty()).unwrap()).await.unwrap();
    let body: Value = serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(body["valid"], false);
    assert!(body["error"].as_str().unwrap().contains("revoked"));
}

// go: internal/handlers/dashboard/connection_probe_zed_test.go::TestProbeZedReportsFailedTokenExchange
#[tokio::test]
async fn zed_probe_reports_failed_token_exchange() {
    let (_file, state) = test_state();
    let app = axum::Router::new().route("/client/users/me", axum::routing::get(|| async { StatusCode::OK })).route("/client/llm_tokens", axum::routing::post(|| async { StatusCode::FORBIDDEN }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
    let data = busbar_db::repo::Obj::from_iter([
        ("accessToken".into(), json!("account-token")),
        ("providerSpecificData".into(), json!({"userId":"zed-user","zedBaseUrl":format!("http://{address}")})),
    ]);
    state.repo.create_provider_connection("zed-exchange", "zed", "oauth", "zed", None, &data).unwrap();
    let response = providers::dashboard_routes().with_state(state).oneshot(Request::builder().method("POST").uri("/api/connections/zed-exchange/test").body(Body::empty()).unwrap()).await.unwrap();
    let body: Value = serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(body["valid"], false);
    assert!(body["error"].as_str().unwrap().contains("token exchange"));
}

// go: internal/handlers/dashboard/connection_probe_zed_test.go::TestProbeZedRejectsEmptyCatalogue
#[tokio::test]
async fn zed_probe_rejects_empty_catalogue() {
    let (_file, state) = test_state();
    let app = axum::Router::new()
        .route("/client/users/me", axum::routing::get(|| async { StatusCode::OK }))
        .route("/client/llm_tokens", axum::routing::post(|| async { axum::Json(json!({"token":"llm-token"})) }))
        .route("/models", axum::routing::get(|| async { axum::Json(json!({"models":[]})) }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
    let data = busbar_db::repo::Obj::from_iter([
        ("accessToken".into(), json!("account-token")),
        ("providerSpecificData".into(), json!({"userId":"zed-user","zedBaseUrl":format!("http://{address}")})),
    ]);
    state.repo.create_provider_connection("zed-empty", "zed", "oauth", "zed", None, &data).unwrap();
    let response = providers::dashboard_routes().with_state(state).oneshot(Request::builder().method("POST").uri("/api/connections/zed-empty/test").body(Body::empty()).unwrap()).await.unwrap();
    let body: Value = serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(body["valid"], false);
    assert!(body["error"].as_str().unwrap().contains("subscription"));
}

// go: internal/handlers/dashboard/connection_probe_zed_test.go::TestProbeZedRequiresUserID
#[tokio::test]
async fn zed_probe_requires_user_id() {
    let (_file, state) = test_state();
    let data = busbar_db::repo::Obj::from_iter([("accessToken".into(), json!("account-token")), ("providerSpecificData".into(), json!({"userId":""}))]);
    state.repo.create_provider_connection("zed-no-user", "zed", "oauth", "zed", None, &data).unwrap();
    let response = providers::dashboard_routes().with_state(state).oneshot(Request::builder().method("POST").uri("/api/connections/zed-no-user/test").body(Body::empty()).unwrap()).await.unwrap();
    let body: Value = serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(body["valid"], false);
    assert!(body["error"].as_str().unwrap().contains("user id"));
}

#[tokio::test]
async fn custom_json_validate_only_does_not_send_request() {
    let (_file, state) = test_state();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = axum::Router::new().fallback(axum::routing::any(|| async {
        (StatusCode::INTERNAL_SERVER_ERROR, "should not be called")
    }));
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let node = busbar_db::repo::Obj::from_iter([
        ("prefix".into(), json!("custom-node")),
        ("apiType".into(), json!("custom-json")),
        ("baseUrl".into(), json!(format!("http://{address}/chat"))),
        (
            "customJson".into(),
            json!({"requestTemplate":{"prompt":"{{prompt}}"},"responsePath":"reply"}),
        ),
    ]);
    state
        .repo
        .create_provider_node(
            "openai-compatible-chat-node",
            Some("openai-compatible"),
            Some("node"),
            &node,
        )
        .unwrap();
    let response = providers::dashboard_routes().with_state(state).oneshot(
        Request::builder().method("POST").uri("/api/providers/validate")
            .header("content-type", "application/json")
            .body(Body::from(json!({"provider":"openai-compatible-chat-node","apiKey":"key","validateOnly":true}).to_string())).unwrap(),
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let payload: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(payload["valid"], true);
}

#[tokio::test]
async fn probe_rejects_malformed_body_without_changing_connection() {
    let (_file, state) = test_state();
    let connection = busbar_db::repo::Obj::from_iter([("apiKey".into(), json!("secret"))]);
    state
        .repo
        .create_provider_connection(
            "malformed-probe",
            "openai",
            "apikey",
            "probe",
            None,
            &connection,
        )
        .unwrap();
    let response = providers::dashboard_routes()
        .with_state(state.clone())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/providers/malformed-probe/test")
                .header("content-type", "application/json")
                .body(Body::from("{"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let stored = state
        .repo
        .get_provider_connection_by_id("malformed-probe")
        .unwrap()
        .unwrap();
    let data: Value = serde_json::from_str(&stored.data).unwrap();
    assert!(data.get("testStatus").is_none());
}

struct DeadRefresher;
#[async_trait::async_trait]
impl busbar_auth::token_refresh::TokenRefresher for DeadRefresher {
    async fn refresh(
        &self,
        _provider: &str,
        _connection: &serde_json::Map<String, Value>,
    ) -> Result<busbar_auth::token_refresh::RefreshedToken, busbar_core::Error> {
        Err(busbar_core::Error::Unauthorized("revoked".into()))
    }
}

/// Tests a Claude account inside its four hour refresh lead; returns the answer and the row.
async fn probe_claude_in_lead(
    // Refresh locks and failures are process-wide by connection id.
    id: &str,
    refresher: Arc<dyn busbar_auth::token_refresh::TokenRefresher>,
) -> (Value, Value) {
    let (_file, mut state) = test_state();
    state.chat = state.chat.clone().with_token_refresher(refresher);
    let data = busbar_db::repo::Obj::from_iter([
        ("accessToken".into(), json!("old-token")),
        ("refreshToken".into(), json!("old-refresh")),
        ("expiresAt".into(), json!((chrono::Utc::now() + chrono::Duration::hours(2)).to_rfc3339())),
    ]);
    state
        .repo
        .create_provider_connection(id, "claude", "oauth", "Claude", None, &data)
        .unwrap();
    let (_, body) = super::go_probe_tests::post_test(&state, id, "").await;
    let row = state.repo.get_provider_connection_by_id(id).unwrap().unwrap();
    (body, serde_json::from_str(&row.data).unwrap())
}

#[tokio::test]
async fn a_probe_that_refreshes_passes_and_keeps_the_rotated_token() {
    let (body, stored) = probe_claude_in_lead("claude-lead-ok", Arc::new(ProbeRefresher)).await;
    assert_eq!(body["valid"], true, "{body}");
    assert_eq!(body["refreshed"], true);
    assert_eq!(stored["refreshToken"], "fresh-refresh");
    assert_eq!(stored["testStatus"], "active");
}

#[tokio::test]
async fn a_refused_probe_refresh_keeps_the_reauth_mark() {
    let (body, stored) = probe_claude_in_lead("claude-lead-dead", Arc::new(DeadRefresher)).await;
    assert_eq!(body["valid"], false, "{body}");
    assert_eq!(stored["testStatus"], "reauth_required");
}
