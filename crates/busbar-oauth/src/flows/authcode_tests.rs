//! Go `handlers/oauth/authcode_test.go`, `authcode_reconnect_test.go`, `authcode_seal_test.go`.

use super::authcode::{AuthcodeConfig, authcode_lookup, authorize, exchange};
use crate::test_support::{serve, test_state};
use axum::{
    Router,
    extract::{Query, State},
    http::{HeaderMap, StatusCode, Uri},
    response::Response,
};
use busbar_api::ApiState;
use serde_json::{Map, Value, json};
use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};
use tower::ServiceExt;

async fn parts(response: Response) -> (StatusCode, String) {
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .expect("body");
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

fn query(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect()
}

fn with_vault(state: &ApiState) {
    let vault = busbar_auth::vault::Vault::new(b"01234567890123456789012345678901").expect("vault");
    state
        .repo
        .set_vault(Some(Arc::new(busbar_auth::vault::RepoVault(vault))));
}

fn count_rows(state: &ApiState, provider: &str) -> i64 {
    let provider = provider.to_owned();
    state
        .db
        .with(move |conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM providerConnections WHERE provider = ?",
                [&provider],
                |row| row.get(0),
            )
            .map_err(|error| busbar_db::Error::Internal(error.to_string()))
        })
        .expect("count")
}

fn raw_data(state: &ApiState, id: &str) -> String {
    let id = id.to_owned();
    state
        .db
        .with(move |conn| {
            conn.query_row(
                "SELECT data FROM providerConnections WHERE id = ?",
                [&id],
                |row| row.get(0),
            )
            .map_err(|error| busbar_db::Error::Internal(error.to_string()))
        })
        .expect("raw data")
}

/// Token endpoint at `/token`, profile at `/userinfo`; counts calls to each.
struct Issuer {
    url: String,
    token_calls: Arc<AtomicUsize>,
    info_calls: Arc<AtomicUsize>,
}

async fn issuer(token: Value, info: Value, _on_info: impl Fn() + Send + Sync + 'static) -> Issuer {
    let token_calls = Arc::new(AtomicUsize::new(0));
    let info_calls = Arc::new(AtomicUsize::new(0));
    let (tokens, infos) = (Arc::clone(&token_calls), Arc::clone(&info_calls));
    let router = Router::new().fallback(move |uri: Uri| {
        let (token, info) = (token.clone(), info.clone());
        let (tokens, infos) = (Arc::clone(&tokens), Arc::clone(&infos));
        async move {
            let path = uri.path();
            if path.ends_with("/token") {
                tokens.fetch_add(1, Ordering::SeqCst);
                axum::Json(token)
            } else if path.ends_with("/userinfo") {
                infos.fetch_add(1, Ordering::SeqCst);
                axum::Json(info)
            } else {
                axum::Json(json!({"unexpected": path}))
            }
        }
    });
    Issuer {
        url: serve(router).await,
        token_calls,
        info_calls,
    }
}

fn gemini_config(issuer: &str) -> AuthcodeConfig {
    AuthcodeConfig {
        client_id: "cid".into(),
        secret: "sec".into(),
        authorize_url: format!("{issuer}/auth"),
        token_url: format!("{issuer}/token"),
        user_info_url: format!("{issuer}/userinfo"),
        conn_prefix: "gc-",
        display: "Gemini CLI",
        ..AuthcodeConfig::default()
    }
}

fn iflow_config(issuer: &str) -> AuthcodeConfig {
    AuthcodeConfig {
        use_basic: true,
        conn_prefix: "if-",
        display: "iFlow",
        ..gemini_config(issuer)
    }
}

fn only(
    provider: &'static str,
    config: AuthcodeConfig,
) -> impl Fn(&str) -> Option<AuthcodeConfig> + Sync {
    move |name| (name == provider).then(|| config.clone())
}

fn fresh_token(access: &str) -> Value {
    json!({"access_token": access, "refresh_token": "fresh-refresh", "expires_in": 3600, "id_token": "fresh-id"})
}

async fn begin_reconnect(
    state: &ApiState,
    lookup: &(dyn Fn(&str) -> Option<AuthcodeConfig> + Sync),
    provider: &str,
    id: &str,
) -> String {
    let (status, body) = parts(authorize(
        state,
        lookup,
        &query(&[("provider", provider), ("reconnectConnectionId", id)]),
        &HeaderMap::new(),
    ))
    .await;
    assert_eq!(status, StatusCode::OK, "authorize: {body}");
    let state_value = serde_json::from_str::<Value>(&body).unwrap()["state"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    assert!(!state_value.is_empty(), "authorize returned empty state");
    state_value
}

fn seed_target(state: &ApiState, provider: &str, id: &str, email: &str) {
    let payload = json!({
        "apiKey": "old-access", "accessToken": "old-access", "refreshToken": "old-refresh", "email": email,
        "providerSpecificData": {"enabledModels": ["gc-1"]}, "proxyPoolId": "pool-9",
    });
    state
        .repo
        .create_provider_connection(
            id,
            provider,
            "oauth",
            "My Gemini row",
            Some(7),
            payload.as_object().unwrap(),
        )
        .expect("seed");
    state
        .repo
        .set_connection_active(id, false)
        .expect("disable");
}

fn decoded(raw: &str) -> Value {
    serde_json::from_str(raw).unwrap_or_else(|error| panic!("decode row data {raw:?}: {error}"))
}

async fn post(
    state: &ApiState,
    lookup: &(dyn Fn(&str) -> Option<AuthcodeConfig> + Sync),
    body: &str,
) -> (StatusCode, String) {
    parts(exchange(state, lookup, body.as_bytes(), &HeaderMap::new()).await).await
}

fn reconnect_body(provider: &str, state_value: &str, id: &str) -> String {
    json!({"provider": provider, "code": "c", "state": state_value, "reconnectConnectionId": id})
        .to_string()
}

fn authcode_test_routes(state: ApiState, config: AuthcodeConfig) -> Router {
    let authorize_config = config.clone();
    let exchange_config = config;
    Router::new()
        .route(
            "/api/oauth/authcode/authorize",
            axum::routing::get(move |State(state): State<ApiState>, Query(query): Query<HashMap<String, String>>, headers: HeaderMap| {
                let config = authorize_config.clone();
                async move { authorize(&state, &|provider| (provider == "gemini-cli").then(|| config.clone()), &query, &headers) }
            }),
        )
        .route(
            "/api/oauth/authcode/exchange",
            axum::routing::post(move |State(state): State<ApiState>, headers: HeaderMap, body: axum::body::Bytes| {
                let config = exchange_config.clone();
                async move { exchange(&state, &|provider| (provider == "gemini-cli").then(|| config.clone()), &body, &headers).await }
            }),
        )
        .with_state(state)
}

// A parked account reconnects through the production authcode HTTP routes.
#[tokio::test]
async fn authcode_relogin_clears_reauth_park() {
    let (state, _dir) = test_state();
    with_vault(&state);
    seed_target(&state, "gemini-cli", "gc-parked-row", "operator@example.com");
    let mut parked = decoded(&state.repo.get_provider_connection_by_id("gc-parked-row").unwrap().unwrap().data);
    parked["testStatus"] = json!("reauth_required");
    parked["oauthLockedUntil"] = json!("2099-01-01T00:00:00Z");
    state.repo.replace_provider_connection_payload("gc-parked-row", "My Gemini row", &parked.to_string()).unwrap();

    let upstream = issuer(
        fresh_token("fresh-access"),
        json!({"email":"operator@example.com", "name":"Fresh Name"}),
        || {},
    ).await;
    let app = authcode_test_routes(state.clone(), gemini_config(&upstream.url));
    let authorization = app.clone().oneshot(
        axum::http::Request::get("/api/oauth/authcode/authorize?provider=gemini-cli&reconnectConnectionId=gc-parked-row")
            .body(axum::body::Body::empty()).unwrap(),
    ).await.unwrap();
    let (status, body) = parts(authorization).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let flow_state = serde_json::from_str::<Value>(&body).unwrap()["state"].as_str().unwrap().to_owned();
    let response = app.oneshot(
        axum::http::Request::post("/api/oauth/authcode/exchange")
            .header("content-type", "application/json")
            .body(axum::body::Body::from(reconnect_body("gemini-cli", &flow_state, "gc-parked-row")))
            .unwrap(),
    ).await.unwrap();
    let (status, body) = parts(response).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let connection = state.repo.get_provider_connection_by_id("gc-parked-row").unwrap().unwrap();
    let data = decoded(&connection.data);
    assert_eq!(data["accessToken"], "fresh-access");
    assert_eq!(data["refreshToken"], "fresh-refresh");
    assert_ne!(data["testStatus"], "reauth_required");
    assert!(data["oauthLockedUntil"].is_null());
    assert_eq!(count_rows(&state, "gemini-cli"), 1);
    assert_eq!(upstream.token_calls.load(Ordering::SeqCst), 1);
}

// go: internal/handlers/oauth/authcode_test.go::TestHandleAuthCodeAuthorize_shapes
#[tokio::test]
async fn authorize_shapes() {
    let (state, _dir) = test_state();
    let cases: [(&str, &[&str]); 2] = [
        (
            "gemini-cli",
            &[
                "accounts.google.com/o/oauth2/v2/auth",
                "681255809395",
                "access_type=offline",
                "cloud-platform",
            ],
        ),
        (
            "iflow",
            &[
                "iflow.cn/oauth",
                "loginMethod=phone",
                "type=phone",
                "10009311001",
            ],
        ),
    ];
    for (provider, wants) in cases {
        let (status, body) = parts(authorize(
            &state,
            &authcode_lookup,
            &query(&[("provider", provider)]),
            &HeaderMap::new(),
        ))
        .await;
        assert_eq!(status, StatusCode::OK, "{provider}: {body}");
        for want in wants {
            assert!(
                body.contains(want),
                "{provider}: response missing {want:?}: {body}"
            );
        }
    }
}

// go: internal/handlers/oauth/authcode_test.go::TestHandleAuthCodeExchange_iflow
#[tokio::test]
async fn iflow_exchange_uses_basic_auth_and_the_profile_api_key() {
    let seen_basic = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&seen_basic);
    let router = Router::new().fallback(move |headers: HeaderMap, uri: Uri| {
        let seen = Arc::clone(&seen);
        async move {
            if uri.path().ends_with("/oauth/token") {
                let basic = headers
                    .get("authorization")
                    .and_then(|value| value.to_str().ok())
                    .is_some_and(|value| value.starts_with("Basic "));
                if basic {
                    seen.fetch_add(1, Ordering::SeqCst);
                }
                axum::Json(json!({"access_token": "ia", "refresh_token": "ir", "expires_in": 3600}))
            } else {
                seen.fetch_add(10, Ordering::SeqCst);
                axum::Json(json!({"success": true, "data": {"apiKey": "if-api-key", "email": "u@iflow.cn", "nickname": "U"}}))
            }
        }
    });
    let url = serve(router).await;
    let (state, _dir) = test_state();
    let config = AuthcodeConfig {
        client_id: "10009311001".into(),
        secret: "s".into(),
        token_url: format!("{url}/oauth/token"),
        user_info_url: format!("{url}/api/oauth/getUserInfo"),
        use_basic: true,
        conn_prefix: "if-",
        display: "iFlow",
        ..AuthcodeConfig::default()
    };
    let (status, body) = post(
        &state,
        &only("iflow", config),
        r#"{"provider":"iflow","code":"c"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        seen_basic.load(Ordering::SeqCst),
        11,
        "Basic auth on the token call, then the profile call"
    );
    assert!(body.contains(r#""status":"authorized""#), "{body}");
}

// go: internal/handlers/oauth/authcode_seal_test.go::TestHandleAuthCodeExchange_sealsTokensThroughVaultRepo
#[tokio::test]
async fn exchange_seals_tokens_through_the_vault_repo() {
    let (access, refresh) = ("at-handler-level-secret", "rt-handler-level-secret");
    let router = Router::new().fallback(move || async move {
        axum::Json(json!({"access_token": access, "refresh_token": refresh, "expires_in": 3600}))
    });
    let url = serve(router).await;
    let (state, _dir) = test_state();
    with_vault(&state);
    let config = AuthcodeConfig {
        client_id: "10009311001".into(),
        secret: "s".into(),
        token_url: format!("{url}/oauth/token"),
        use_basic: true,
        conn_prefix: "if-",
        display: "iFlow",
        ..AuthcodeConfig::default()
    };
    let (status, body) = post(
        &state,
        &only("iflow", config),
        r#"{"provider":"iflow","code":"c"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = format!("if-{}", super::pkce_core::short_hash(access));
    let raw = raw_data(&state, &id);
    assert!(
        !raw.contains(access),
        "access token is plaintext in the data column at rest: {raw}"
    );
    assert!(
        !raw.contains(refresh),
        "refresh token is plaintext in the data column at rest: {raw}"
    );
    let hydrated = state
        .repo
        .get_provider_connection_by_id(&id)
        .unwrap()
        .expect("connection");
    assert!(
        hydrated.data.contains(access),
        "reader did not hydrate the access token back: {}",
        hydrated.data
    );
}

// go: internal/handlers/oauth/authcode_reconnect_test.go::TestAuthCodeReconnect_SameAccountRenewsTheSelectedRowInPlace
#[tokio::test]
async fn same_account_renews_the_selected_row_in_place() {
    let upstream = issuer(
        fresh_token("fresh-access"),
        json!({"email": "operator@example.com", "name": "Fresh Name"}),
        || {},
    )
    .await;
    let lookup = only("gemini-cli", gemini_config(&upstream.url));
    let (state, _dir) = test_state();
    with_vault(&state);
    seed_target(
        &state,
        "gemini-cli",
        "gc-selected-row",
        "operator@example.com",
    );
    let flow = begin_reconnect(&state, &lookup, "gemini-cli", "gc-selected-row").await;
    let (status, body) = post(
        &state,
        &lookup,
        &reconnect_body("gemini-cli", &flow, "gc-selected-row"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        body.contains(r#""connectionId":"gc-selected-row""#),
        "response does not name the selected row: {body}"
    );
    let row = state
        .repo
        .get_provider_connection_by_id("gc-selected-row")
        .unwrap()
        .expect("row");
    assert_eq!(
        row.name.as_deref(),
        Some("My Gemini row"),
        "name not preserved"
    );
    assert_eq!(row.priority, Some(7), "priority not preserved");
    assert_eq!(row.is_active, 0, "enabled state not preserved");
    let data = decoded(&row.data);
    assert_eq!(data["accessToken"], "fresh-access");
    assert_eq!(data["refreshToken"], "fresh-refresh");
    assert_eq!(data["email"], "operator@example.com");
    assert!(
        data["providerSpecificData"]["enabledModels"].is_array(),
        "operator providerSpecificData not preserved"
    );
    assert_eq!(data["proxyPoolId"], "pool-9");
    assert_eq!(count_rows(&state, "gemini-cli"), 1, "rows after reconnect");
    let raw = raw_data(&state, "gc-selected-row");
    assert!(
        !raw.contains("fresh-access") && !raw.contains("fresh-refresh"),
        "credentials are plaintext at rest: {raw}"
    );
}

// go: internal/handlers/oauth/authcode_reconnect_test.go::TestAuthCodeReconnect_RejectsForeignAccountWithoutMutation
#[tokio::test]
async fn a_foreign_account_is_rejected_without_mutation() {
    let upstream = issuer(
        fresh_token("fresh-access"),
        json!({"email": "someone-else@example.com"}),
        || {},
    )
    .await;
    let lookup = only("gemini-cli", gemini_config(&upstream.url));
    let (state, _dir) = test_state();
    with_vault(&state);
    seed_target(
        &state,
        "gemini-cli",
        "gc-selected-row",
        "operator@example.com",
    );
    let before = state
        .repo
        .get_provider_connection_by_id("gc-selected-row")
        .unwrap()
        .expect("seed");
    let flow = begin_reconnect(&state, &lookup, "gemini-cli", "gc-selected-row").await;
    let (status, body) = post(
        &state,
        &lookup,
        &reconnect_body("gemini-cli", &flow, "gc-selected-row"),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let after = state
        .repo
        .get_provider_connection_by_id("gc-selected-row")
        .unwrap()
        .expect("row");
    assert_eq!(
        decoded(&before.data),
        decoded(&after.data),
        "row was mutated by the rejected reconnect"
    );
    assert_eq!(
        count_rows(&state, "gemini-cli"),
        1,
        "rejected reconnect added a row"
    );
}

// go: internal/handlers/oauth/authcode_reconnect_test.go::TestAuthCodeReconnect_RejectsUnusableTargetBeforeAnyUpstreamCall
#[tokio::test]
async fn an_unusable_target_is_rejected_before_any_upstream_call() {
    let upstream = issuer(
        fresh_token("fresh-access"),
        json!({"email": "operator@example.com"}),
        || {},
    )
    .await;
    let lookup = only("gemini-cli", gemini_config(&upstream.url));
    for (name, id) in [
        ("missing row", "gc-nope"),
        ("api-key row", "gc-apikey"),
        ("row of another provider", "cl-other"),
    ] {
        let (state, _dir) = test_state();
        with_vault(&state);
        match id {
            "gc-apikey" => {
                let data = json!({"apiKey": "sk-gc-apikey-value"});
                state
                    .repo
                    .create_provider_connection(
                        "gc-apikey",
                        "gemini-cli",
                        "apikey",
                        "Key row",
                        None,
                        data.as_object().unwrap(),
                    )
                    .unwrap();
            }
            "cl-other" => {
                let data = json!({"apiKey": "x", "email": "operator@example.com"});
                state
                    .repo
                    .create_provider_connection(
                        "cl-other",
                        "claude",
                        "oauth",
                        "Claude row",
                        Some(1),
                        data.as_object().unwrap(),
                    )
                    .unwrap();
            }
            _ => {}
        }
        let body =
            json!({"provider": "gemini-cli", "code": "c", "reconnectConnectionId": id}).to_string();
        let (status, text) = post(&state, &lookup, &body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{name}: {text}");
        assert_eq!(
            (
                upstream.token_calls.load(Ordering::SeqCst),
                upstream.info_calls.load(Ordering::SeqCst)
            ),
            (0, 0),
            "{name}: issuer was contacted for an unusable target"
        );
    }
}

// go: internal/handlers/oauth/authcode_reconnect_test.go::TestAuthCodeExchange_OrdinaryLoginUnchanged
#[tokio::test]
async fn an_ordinary_login_leaves_unselected_rows_alone() {
    let upstream = issuer(
        fresh_token("plain-login-access"),
        json!({"email": "operator@example.com"}),
        || {},
    )
    .await;
    let lookup = only("gemini-cli", gemini_config(&upstream.url));
    let (state, _dir) = test_state();
    with_vault(&state);
    seed_target(
        &state,
        "gemini-cli",
        "gc-selected-row",
        "operator@example.com",
    );
    let before = state
        .repo
        .get_provider_connection_by_id("gc-selected-row")
        .unwrap()
        .expect("seed");
    let (status, body) = post(&state, &lookup, r#"{"provider":"gemini-cli","code":"c"}"#).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        count_rows(&state, "gemini-cli"),
        2,
        "the ordinary login adds its own row"
    );
    let after = state
        .repo
        .get_provider_connection_by_id("gc-selected-row")
        .unwrap()
        .expect("row");
    assert_eq!(
        decoded(&before.data),
        decoded(&after.data),
        "an ordinary login mutated a row nobody selected"
    );
}

fn iflow_info(api_key: &str, phone: &str) -> Value {
    json!({"success": true, "data": {"apiKey": api_key, "email": "", "phone": phone, "nickname": "iflow user"}})
}

// go: internal/handlers/oauth/authcode_reconnect_test.go::TestAuthCodeReconnect_IflowSameAccountRenewsTheSelectedRowInPlace
#[tokio::test]
async fn iflow_same_account_renews_the_selected_row_in_place() {
    let upstream = issuer(
        fresh_token("fresh-access"),
        iflow_info("sk-iflow-fresh", "+8613800000000"),
        || {},
    )
    .await;
    let lookup = only("iflow", iflow_config(&upstream.url));
    let (state, _dir) = test_state();
    with_vault(&state);
    seed_target(&state, "iflow", "if-selected-row", "+8613800000000");
    let flow = begin_reconnect(&state, &lookup, "iflow", "if-selected-row").await;
    let (status, body) = post(
        &state,
        &lookup,
        &reconnect_body("iflow", &flow, "if-selected-row"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        body.contains(r#""connectionId":"if-selected-row""#),
        "{body}"
    );
    let row = state
        .repo
        .get_provider_connection_by_id("if-selected-row")
        .unwrap()
        .expect("row");
    assert_eq!(
        (row.name.as_deref(), row.priority, row.is_active),
        (Some("My Gemini row"), Some(7), 0)
    );
    let data = decoded(&row.data);
    assert_eq!(
        data["apiKey"], "sk-iflow-fresh",
        "apiKey not renewed from userinfo"
    );
    assert_eq!(data["accessToken"], "fresh-access");
    assert_eq!(data["email"], "+8613800000000", "account identity lost");
    assert_eq!(data["proxyPoolId"], "pool-9");
    assert_eq!(count_rows(&state, "iflow"), 1);
}

// go: internal/handlers/oauth/authcode_reconnect_test.go::TestAuthCodeReconnect_IflowForeignAccountRejected
#[tokio::test]
async fn iflow_foreign_account_is_rejected() {
    let upstream = issuer(
        fresh_token("fresh-access"),
        iflow_info("sk-iflow-fresh", "+8613999999999"),
        || {},
    )
    .await;
    let lookup = only("iflow", iflow_config(&upstream.url));
    let (state, _dir) = test_state();
    with_vault(&state);
    seed_target(&state, "iflow", "if-selected-row", "+8613800000000");
    let before = state
        .repo
        .get_provider_connection_by_id("if-selected-row")
        .unwrap()
        .expect("seed");
    let flow = begin_reconnect(&state, &lookup, "iflow", "if-selected-row").await;
    let (status, body) = post(
        &state,
        &lookup,
        &reconnect_body("iflow", &flow, "if-selected-row"),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let after = state
        .repo
        .get_provider_connection_by_id("if-selected-row")
        .unwrap()
        .expect("row");
    assert_eq!(
        decoded(&before.data),
        decoded(&after.data),
        "iflow row was mutated by the rejected reconnect"
    );
    assert_eq!(count_rows(&state, "iflow"), 1);
}

// go: internal/handlers/oauth/authcode_reconnect_test.go::TestAuthCodeReconnect_OperatorEditDuringFlowSurvives
#[tokio::test]
async fn an_operator_edit_during_the_flow_survives() {
    let (state, _dir) = test_state();
    with_vault(&state);
    seed_target(
        &state,
        "gemini-cli",
        "gc-selected-row",
        "operator@example.com",
    );
    let repo = Arc::clone(&state.repo);
    let router = Router::new().fallback(move |uri: Uri| {
        let repo = Arc::clone(&repo);
        async move {
            if uri.path().ends_with("/token") {
                return axum::Json(fresh_token("fresh-access"));
            }
            let edited = json!({
                "apiKey": "old-access", "accessToken": "old-access", "refreshToken": "old-refresh",
                "email": "operator@example.com", "providerSpecificData": {"enabledModels": ["gc-1"]},
                "proxyPoolId": "pool-10", "testStatus": "probing",
            });
            repo.replace_provider_connection_payload("gc-selected-row", "My Gemini row", &edited.to_string())
                .expect("operator edit");
            axum::Json(json!({"email": "operator@example.com", "name": "Fresh Name"}))
        }
    });
    let url = serve(router).await;
    let lookup = only("gemini-cli", gemini_config(&url));
    let flow = begin_reconnect(&state, &lookup, "gemini-cli", "gc-selected-row").await;
    let (status, body) = post(
        &state,
        &lookup,
        &reconnect_body("gemini-cli", &flow, "gc-selected-row"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let data = decoded(
        &state
            .repo
            .get_provider_connection_by_id("gc-selected-row")
            .unwrap()
            .expect("row")
            .data,
    );
    assert_eq!(
        data["proxyPoolId"], "pool-10",
        "the operator's mid-flow edit was clobbered"
    );
    assert_eq!(
        data["testStatus"], "probing",
        "the operator's mid-flow edit was clobbered"
    );
    assert_eq!(data["accessToken"], "fresh-access");
    assert_eq!(data["refreshToken"], "fresh-refresh");
    assert_eq!(count_rows(&state, "gemini-cli"), 1);
}

// go: internal/handlers/oauth/authcode_reconnect_test.go::TestAuthCodeReconnect_MissingStateFailsClosed
#[tokio::test]
async fn a_missing_state_fails_closed() {
    let upstream = issuer(
        fresh_token("fresh-access"),
        json!({"email": "operator@example.com"}),
        || {},
    )
    .await;
    let lookup = only("gemini-cli", gemini_config(&upstream.url));
    let (state, _dir) = test_state();
    with_vault(&state);
    seed_target(
        &state,
        "gemini-cli",
        "gc-selected-row",
        "operator@example.com",
    );
    let before = state
        .repo
        .get_provider_connection_by_id("gc-selected-row")
        .unwrap()
        .expect("seed");
    let (status, body) = post(
        &state,
        &lookup,
        &reconnect_body("gemini-cli", "", "gc-selected-row"),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(
        (
            upstream.token_calls.load(Ordering::SeqCst),
            upstream.info_calls.load(Ordering::SeqCst)
        ),
        (0, 0)
    );
    let after = state
        .repo
        .get_provider_connection_by_id("gc-selected-row")
        .unwrap()
        .expect("row");
    assert_eq!(decoded(&before.data), decoded(&after.data), "row mutated");
}

// go: internal/handlers/oauth/authcode_reconnect_test.go::TestAuthCodeReconnect_ForgedStateFailsClosed
#[tokio::test]
async fn a_forged_state_fails_closed() {
    let upstream = issuer(
        fresh_token("fresh-access"),
        json!({"email": "operator@example.com"}),
        || {},
    )
    .await;
    let lookup = only("gemini-cli", gemini_config(&upstream.url));
    let (state, _dir) = test_state();
    with_vault(&state);
    seed_target(
        &state,
        "gemini-cli",
        "gc-selected-row",
        "operator@example.com",
    );
    let (status, body) = post(
        &state,
        &lookup,
        &reconnect_body("gemini-cli", "forged-state", "gc-selected-row"),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}

// go: internal/handlers/oauth/authcode_reconnect_test.go::TestAuthCodeReconnect_StateBoundToOtherRowFailsClosed
#[tokio::test]
async fn a_state_bound_to_another_row_fails_closed() {
    let upstream = issuer(
        fresh_token("fresh-access"),
        json!({"email": "operator@example.com"}),
        || {},
    )
    .await;
    let lookup = only("gemini-cli", gemini_config(&upstream.url));
    let (state, _dir) = test_state();
    with_vault(&state);
    seed_target(&state, "gemini-cli", "gc-row-a", "operator@example.com");
    seed_target(&state, "gemini-cli", "gc-row-b", "operator@example.com");
    let state_a = begin_reconnect(&state, &lookup, "gemini-cli", "gc-row-a").await;
    let (status, body) = post(
        &state,
        &lookup,
        &reconnect_body("gemini-cli", &state_a, "gc-row-b"),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}

// go: internal/handlers/oauth/authcode_reconnect_test.go::TestAuthCodeReconnect_ReplayedStateFailsClosed
#[tokio::test]
async fn a_replayed_state_fails_closed() {
    let upstream = issuer(
        fresh_token("fresh-access"),
        json!({"email": "operator@example.com"}),
        || {},
    )
    .await;
    let lookup = only("gemini-cli", gemini_config(&upstream.url));
    let (state, _dir) = test_state();
    with_vault(&state);
    seed_target(
        &state,
        "gemini-cli",
        "gc-selected-row",
        "operator@example.com",
    );
    let flow = begin_reconnect(&state, &lookup, "gemini-cli", "gc-selected-row").await;
    let body = reconnect_body("gemini-cli", &flow, "gc-selected-row");
    let (first, text) = post(&state, &lookup, &body).await;
    assert_eq!(first, StatusCode::OK, "first exchange: {text}");
    let (replay, text) = post(&state, &lookup, &body).await;
    assert_eq!(replay, StatusCode::BAD_REQUEST, "replay: {text}");
}

// go: internal/handlers/oauth/authcode_reconnect_test.go::TestAuthCodeReconnect_ClientSuppliedStateIgnored
#[tokio::test]
async fn a_client_supplied_state_is_ignored_on_reconnect() {
    let (state, _dir) = test_state();
    with_vault(&state);
    seed_target(
        &state,
        "gemini-cli",
        "gc-selected-row",
        "operator@example.com",
    );
    let (status, body) = parts(authorize(
        &state,
        &authcode_lookup,
        &query(&[
            ("provider", "gemini-cli"),
            ("state", "attacker"),
            ("reconnectConnectionId", "gc-selected-row"),
        ]),
        &HeaderMap::new(),
    ))
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let issued = serde_json::from_str::<Value>(&body).unwrap()["state"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    assert!(
        issued != "attacker" && issued.len() == 32,
        "state not server-issued: {issued:?}"
    );
    let (status, body) = post(
        &state,
        &authcode_lookup,
        &reconnect_body("gemini-cli", "attacker", "gc-selected-row"),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "attacker state accepted: {body}"
    );
}

// go: internal/handlers/oauth/authcode_reconnect_test.go::TestAuthCodeReconnect_AuthorizeRejectsUnusableTarget
#[tokio::test]
async fn authorize_rejects_an_unusable_target() {
    let (state, _dir) = test_state();
    with_vault(&state);
    let key_data = json!({"apiKey": "sk-gc-apikey-value"});
    state
        .repo
        .create_provider_connection(
            "gc-apikey",
            "gemini-cli",
            "apikey",
            "Key row",
            None,
            key_data.as_object().unwrap(),
        )
        .unwrap();
    let other = json!({"apiKey": "x", "email": "operator@example.com"});
    state
        .repo
        .create_provider_connection(
            "cl-other",
            "claude",
            "oauth",
            "Claude row",
            Some(1),
            &other.as_object().cloned().unwrap_or_else(Map::new),
        )
        .unwrap();
    for (name, id) in [
        ("missing", "gc-nope"),
        ("apikey", "gc-apikey"),
        ("wrong provider", "cl-other"),
    ] {
        let (status, body) = parts(authorize(
            &state,
            &authcode_lookup,
            &query(&[("provider", "gemini-cli"), ("reconnectConnectionId", id)]),
            &HeaderMap::new(),
        ))
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{name}: {body}");
    }
}
