use crate::OauthRefresher;
use axum::{Router, routing::post};
use busbar_auth::token_refresh::TokenRefresher;
use serde_json::{Map, json};

// go: internal/proxy/oauth/zz_google_ai_plan_gap_test.go::TestGoogleAiPlanHasARefresher
#[tokio::test]
async fn google_ai_plan_refresher_config_is_available() {
    // Without its own refresher a stored google-ai-plan connection would go through the generic
    // proof-less refresh, which the plan's endpoint refuses. The DPoP refresher is the one that
    // answers: a connection without a bound key is refused by it, before any token request.
    let refresher = OauthRefresher::new(reqwest::Client::new());
    let connection = Map::from_iter([("refreshToken".into(), json!("rt"))]);
    let error = refresher.refresh("google-ai-plan", &connection).await.unwrap_err();
    assert!(error.to_string().contains("no DPoP key"), "not handled by the DPoP-bound refresher: {error}");
}

async fn token() -> axum::Json<serde_json::Value> {
    axum::Json(
        json!({"access_token":"rotated-access","refresh_token":"rotated-refresh","expires_in":3600,"scope":"chat"}),
    )
}

#[tokio::test]
async fn google_oauth_flow_posts_form_and_returns_rotated_credentials() {
    let app = Router::new().route("/token", post(token));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let refresher = OauthRefresher::new(reqwest::Client::new())
        .with_endpoint("antigravity", format!("http://{address}/token"));
    let connection = Map::from_iter([("refreshToken".into(), json!("old-refresh"))]);
    let result = refresher.refresh("antigravity", &connection).await.unwrap();
    assert_eq!(result.access_token, "rotated-access");
    assert_eq!(result.refresh_token.as_deref(), Some("rotated-refresh"));
    assert!(result.expires_at.is_some());
    assert_eq!(result.extra.get("scope"), Some(&json!("chat")));
}

#[tokio::test]
async fn a_rotated_token_stays_leased_while_it_is_being_saved() {
    let app = Router::new().route("/token", post(token));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let dir = tempfile::tempdir().unwrap();
    let db = busbar_db::Db::open(dir.path().join("lease.sqlite")).unwrap();
    busbar_db::schema::ensure_core_schema(&db).unwrap();
    let refresher = OauthRefresher::new(reqwest::Client::new())
        .with_endpoint("antigravity", format!("http://{address}/token"))
        .with_db(db);
    let connection = Map::from_iter([("refreshToken".into(), json!("leased-refresh"))]);
    refresher.refresh_forced("antigravity", &connection).await.unwrap();
    // Another process still holding the old row must wait, not spend the token again.
    let second = refresher.refresh_forced("antigravity", &connection).await;
    assert!(matches!(second, Err(busbar_core::Error::Conflict(_))), "{second:?}");
}

// The vendors refuse a refresh without the client id the login used, so the account dies when its
// first access token expires.
#[tokio::test]
async fn refresh_sends_the_client_id_the_login_used() {
    use crate::go_tests::{Reply, connection, mock};
    for (provider, client_id) in [
        ("claude", "9d1c250a-e61b-44d9-88ed-5944d1962f5e"),
        ("grok-cli", "b1a00492-073a-47ea-816f-4c329264a828"),
        ("xai", "b1a00492-073a-47ea-816f-4c329264a828"),
        ("kimi", "17e5f671-d194-4dfb-9706-5516cb48c098"),
    ] {
        let upstream = mock(move |seen, _| {
            let sent = if provider == "claude" {
                seen.json()["client_id"].as_str().unwrap_or_default().to_owned()
            } else {
                seen.form_value("client_id")
            };
            if sent == client_id {
                Reply::new(200, r#"{"access_token":"new","refresh_token":"rotated","expires_in":28800}"#)
            } else {
                Reply::new(400, r#"{"error":{"type":"invalid_request_error","message":"Invalid request format"}}"#)
            }
        })
        .await;
        let token = OauthRefresher::new(reqwest::Client::new())
            .with_endpoint(provider, format!("{}/token", upstream.base))
            .refresh(provider, &connection(json!({"refreshToken": format!("client-id-{provider}")})))
            .await
            .unwrap_or_else(|error| panic!("{provider}: {error}"));
        assert_eq!(token.refresh_token.as_deref(), Some("rotated"), "{provider}");
    }
}

#[tokio::test]
async fn cline_uses_extension_json_contract() {
    use axum::extract::State;
    use std::sync::{Arc, Mutex};

    async fn cline(
        State(seen): State<Arc<Mutex<Option<serde_json::Value>>>>,
        body: axum::body::Bytes,
    ) -> axum::Json<serde_json::Value> {
        *seen.lock().unwrap() = serde_json::from_slice(&body).ok();
        axum::Json(
            json!({"success":true,"data":{"accessToken":"cline-access","refreshToken":"cline-rotated","expiresIn":1800}}),
        )
    }
    let seen = Arc::new(Mutex::new(None));
    let app = Router::new()
        .route("/refresh", post(cline))
        .with_state(seen.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let refresher = OauthRefresher::new(reqwest::Client::new())
        .with_endpoint("cline", format!("http://{address}/refresh"));
    let connection = Map::from_iter([("refreshToken".into(), json!("old"))]);
    let result = refresher.refresh("cline", &connection).await.unwrap();
    assert_eq!(result.access_token, "cline-access");
    assert_eq!(
        *seen.lock().unwrap(),
        Some(json!({"refreshToken":"old","grantType":"refresh_token","clientType":"extension"}))
    );
}

#[tokio::test]
async fn chatgpt_requires_issued_oauth_client_id_before_network() {
    let refresher = OauthRefresher::new(reqwest::Client::new());
    let connection = Map::from_iter([("refreshToken".into(), json!("spent"))]);
    let error = refresher.refresh("chatgpt", &connection).await.unwrap_err();
    assert!(matches!(error, busbar_core::Error::Unauthorized(_)));
}

#[tokio::test]
async fn rejected_refresh_preserves_status_and_redacts_credentials() {
    use axum::{http::StatusCode, response::IntoResponse};
    use busbar_core::Error;

    async fn reject() -> impl IntoResponse {
        (StatusCode::BAD_REQUEST, r#"{"error":"invalid_grant","echo":"rotating-secret"}"#)
    }
    let app = Router::new().route("/token", post(reject));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
    let refresher = OauthRefresher::new(reqwest::Client::new())
        .with_endpoint("antigravity", format!("http://{address}/token"));
    let connection = Map::from_iter([("refreshToken".into(), json!("rotating-secret"))]);
    let error = refresher.refresh("antigravity", &connection).await.unwrap_err();
    assert!(matches!(error, Error::Upstream { status: 400, ref body } if body.contains("invalid_grant") && !body.contains("rotating-secret")));
}

#[tokio::test]
async fn oversized_multibyte_refresh_error_is_truncated_on_character_boundary() {
    use axum::{http::StatusCode, response::IntoResponse};
    use busbar_core::Error;

    async fn reject() -> impl IntoResponse {
        (StatusCode::BAD_REQUEST, "é".repeat(400))
    }
    let app = Router::new().route("/token", post(reject));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
    let refresher = OauthRefresher::new(reqwest::Client::new())
        .with_endpoint("antigravity", format!("http://{address}/token"));
    let connection = Map::from_iter([("refreshToken".into(), json!("old"))]);
    let error = refresher.refresh("antigravity", &connection).await.unwrap_err();
    match error {
        Error::Upstream { status: 400, body } => {
            assert!(body.len() <= 200);
            assert!(body.is_char_boundary(body.len()));
            assert!(body.len() >= 198);
        }
        other => panic!("unexpected refresh error: {other}"),
    }
}
#[tokio::test]
async fn unknown_provider_does_not_send_request() {
    let refresher = OauthRefresher::new(reqwest::Client::new());
    let connection = Map::from_iter([("refreshToken".into(), json!("old-refresh"))]);
    let error = refresher
        .refresh("unknown-provider", &connection)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("no OAuth refresher"));
}
