use super::{
    DeviceTokens, device_glm, device_opendesign::OpenDesignEndpoints, device_poll,
    device_poll::QoderEndpoints, device_start, device_start::TEST_ENDPOINTS, device_zcode,
    refresh_qoder_catalog_after_device_login, routes_with_qoder_endpoints, save_connection,
    zcode_existing_identity,
};
use crate::test_support::{call, json_request, serve, test_state};
use axum::{
    Router,
    http::{HeaderMap, StatusCode, Uri},
    routing::{get, post},
};
use base64::Engine as _;
use busbar_api::ApiState;
use serde_json::{Map, Value, json};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

type Form = axum::Form<HashMap<String, String>>;

async fn start(state: &ApiState, provider: &str) -> Result<Map<String, Value>, String> {
    device_start::start(state, provider, "", "", "", &OpenDesignEndpoints::default()).await
}

async fn poll(
    state: &ApiState,
    provider: &str,
    code: &str,
    session: &Map<String, Value>,
) -> Result<DeviceTokens, String> {
    device_poll::poll(
        state,
        provider,
        code,
        session,
        &QoderEndpoints::default(),
        &OpenDesignEndpoints::default(),
    )
    .await
}

fn extra(tokens: &DeviceTokens, key: &str) -> Value {
    tokens.extra.get(key).cloned().unwrap_or(Value::Null)
}

// go: internal/handlers/oauth/nous_test.go::TestNousDeviceCodeStart
#[tokio::test]
async fn nous_start_posts_client_and_scope_and_maps_the_grant() {
    let posted = Arc::new(Mutex::new(HashMap::new()));
    let seen = posted.clone();
    let base = serve(Router::new().route(
        "/api/oauth/device/code",
        post(move |axum::Form(form): Form| async move {
            *seen.lock().unwrap() = form;
            axum::Json(json!({
                "device_code": "dev_123",
                "user_code": "NOUS-1234",
                "verification_uri": "https://portal.nousresearch.com/device",
                "verification_uri_complete": "https://portal.nousresearch.com/device?user_code=NOUS-1234",
                "expires_in": 900,
                "interval": 5,
            }))
        }),
    ))
    .await;
    let (state, _dir) = test_state();
    let res = TEST_ENDPOINTS
        .scope(vec![("https://portal.nousresearch.com", base)], start(&state, "nous"))
        .await
        .expect("nous start failed");
    let form = posted.lock().unwrap().clone();
    assert_eq!(form["client_id"], "hermes-cli");
    assert_eq!(form["scope"], "inference:invoke inference:mint_agent_key");
    assert_eq!(res["device_code"], "dev_123");
    assert_eq!(res["user_code"], "NOUS-1234");
    assert_eq!(res["verification_uri"], "https://portal.nousresearch.com/device");
}

// go: internal/handlers/oauth/nous_test.go::TestNousDeviceCodePoll
#[tokio::test]
async fn nous_poll_exchanges_the_code_and_mints_an_agent_key() {
    let token_form = Arc::new(Mutex::new(HashMap::new()));
    let agent_auth = Arc::new(Mutex::new(String::new()));
    let agent_body = Arc::new(Mutex::new(Value::Null));
    let (form_seen, auth_seen, body_seen) = (token_form.clone(), agent_auth.clone(), agent_body.clone());
    let base = serve(
        Router::new()
            .route(
                "/api/oauth/token",
                post(move |axum::Form(form): Form| async move {
                    *form_seen.lock().unwrap() = form;
                    axum::Json(json!({
                        "access_token": "at_raw_123",
                        "refresh_token": "rt_raw_456",
                        "expires_in": 3600,
                    }))
                }),
            )
            .route(
                "/api/oauth/agent-key",
                post(move |headers: HeaderMap, axum::Json(body): axum::Json<Value>| async move {
                    *auth_seen.lock().unwrap() = headers["authorization"].to_str().unwrap().to_owned();
                    *body_seen.lock().unwrap() = body;
                    axum::Json(json!({
                        "api_key": "sk-nous-agent-minted",
                        "key_id": "key_abc",
                        "expires_at": "2026-10-15T00:00:00Z",
                    }))
                }),
            ),
    )
    .await;
    let (state, _dir) = test_state();
    let tokens = TEST_ENDPOINTS
        .scope(
            vec![("https://portal.nousresearch.com", base)],
            poll(&state, "nous", "dev_123", &Map::new()),
        )
        .await
        .expect("nous poll failed");
    let form = token_form.lock().unwrap().clone();
    assert_eq!(form["grant_type"], "urn:ietf:params:oauth:grant-type:device_code");
    assert_eq!(form["client_id"], "hermes-cli");
    assert_eq!(form["device_code"], "dev_123");
    assert_eq!(*agent_auth.lock().unwrap(), "Bearer at_raw_123");
    assert_eq!(agent_body.lock().unwrap()["min_ttl_seconds"], 7200);
    assert_eq!(tokens.access, "at_raw_123");
    assert_eq!(tokens.refresh, "rt_raw_456");
    assert_eq!(tokens.expires_in, 3600);
    assert_eq!(extra(&tokens, "apiKey"), "sk-nous-agent-minted");
    assert_eq!(extra(&tokens, "agentKeyId"), "key_abc");
}

// go: internal/handlers/oauth/workbuddy_test.go::TestWorkBuddyDeviceFlow
#[tokio::test]
async fn workbuddy_start_and_poll_against_a_fake_gateway() {
    #[derive(Default)]
    struct Seen {
        platform: String,
        ide: String,
        token_state: String,
    }
    let seen = Arc::new(Mutex::new(Seen::default()));
    let (on_state, on_token) = (seen.clone(), seen.clone());
    let base = serve(
        Router::new()
            .route(
                "/v2/plugin/auth/state",
                post(move |axum::extract::Query(query): axum::extract::Query<HashMap<String, String>>, headers: HeaderMap| async move {
                    let mut seen = on_state.lock().unwrap();
                    seen.platform = query.get("platform").cloned().unwrap_or_default();
                    seen.ide = headers["x-ide-type"].to_str().unwrap().to_owned();
                    axum::Json(json!({"code":0,"data":{"state":"st-1","authUrl":"https://www.workbuddy.ai/auth/xyz"}}))
                }),
            )
            .route(
                "/v2/plugin/auth/token",
                get(move |axum::extract::Query(query): axum::extract::Query<HashMap<String, String>>| async move {
                    let state = query.get("state").cloned().unwrap_or_default();
                    on_token.lock().unwrap().token_state = state.clone();
                    if state == "st-pending" {
                        return axum::Json(json!({"code":11217,"msg":"pending"}));
                    }
                    axum::Json(json!({"code":0,"data":{"accessToken":format!("header.{}.sig", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(r#"{"sub":"workbuddy-user-7"}"#)),"refreshToken":"rt-1"}}))
                }),
            ),
    )
    .await;
    let (state, _dir) = test_state();
    TEST_ENDPOINTS
        .scope(vec![("https://www.workbuddy.ai", base)], async {
            let out = start(&state, "workbuddy").await.expect("workbuddy start");
            assert_eq!(out["device_code"], "st-1");
            assert_eq!(out["verification_uri"], "https://www.workbuddy.ai/auth/xyz");
            {
                let seen = seen.lock().unwrap();
                assert_eq!(seen.platform, "CLI");
                assert_eq!(seen.ide, "WorkBuddy");
            }
            let tokens = poll(&state, "workbuddy", "st-1", &Map::new())
                .await
                .expect("workbuddy poll");
            assert_eq!(tokens.refresh, "rt-1");
            assert_eq!(
                super::super::pkce_core::decode_jwt_claims(&tokens.access)
                    .unwrap()["sub"],
                "workbuddy-user-7"
            );
            assert_eq!(tokens.extra["userId"], "workbuddy-user-7");
            assert_eq!(seen.lock().unwrap().token_state, "st-1");
            // The endpoint omits expiresIn: the long-lived default applies rather than a short
            // window that would force a refresh loop.
            assert_eq!(tokens.expires_in, device_poll::WORKBUDDY_DEFAULT_EXPIRES_IN);
            let pending = poll(&state, "workbuddy", "st-pending", &Map::new()).await;
            assert!(
                pending.as_ref().is_err_and(|error| error.contains("authorization_pending")),
                "pending poll error = {:?}",
                pending.err()
            );
        })
        .await;
}

// go: internal/handlers/oauth/glm_test.go::TestGLMDeviceFlow_StartAndPoll
#[tokio::test]
async fn glm_device_flow_derives_the_coding_plan_key() {
    const ZCODE_JWT: &str = "zcode-jwt";
    const BUSINESS_JWT: &str = "zai-business-jwt";
    const ZAI_ACCESS: &str = "zai-oauth-token";
    const ZAI_REFRESH: &str = "zai-refresh-token";
    let pending = Arc::new(AtomicBool::new(false));
    let flag = pending.clone();
    let hex64 = |token: &str| token.len() == 64 && token.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    let base = serve(Router::new().fallback(move |method: axum::http::Method, uri: Uri, headers: HeaderMap, body: axum::body::Bytes| {
        let flag = flag.clone();
        async move {
            let auth = headers.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or_default().to_owned();
            let path = uri.path().to_owned();
            let reply = |status: u16, body: Value| (StatusCode::from_u16(status).unwrap(), axum::Json(body));
            if path == "/api/v1/oauth/cli/init" {
                let ok = auth.strip_prefix("Bearer ").is_some_and(|token| token.len() == 64 && token.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
                if !ok {
                    return reply(400, json!({"code":3004,"msg":"invalid_flow"}));
                }
                return reply(200, json!({"code":0,"data":{
                    "authorize_url":"https://chat.z.ai/api/oauth/authorize?x=1",
                    "flow_id":"flow-123","poll_interval_sec":2,
                    "expires_at": chrono::Utc::now().timestamp() + 300,
                }}));
            }
            if path.starts_with("/api/v1/oauth/cli/poll/") {
                if !auth.starts_with("Bearer ") {
                    return reply(401, json!({"code":401,"msg":"missing poll token"}));
                }
                if flag.load(Ordering::SeqCst) {
                    return reply(200, json!({"code":0,"data":{"status":"pending"}}));
                }
                return reply(200, json!({"code":0,"data":{
                    "status":"ready","token":ZCODE_JWT,"providerId":"zai",
                    "user":{"user_id":"u-1","name":"Feavy","email":"feavy@example.com"},
                    "zai":{"access_token":ZAI_ACCESS,"refresh_token":ZAI_REFRESH},
                }}));
            }
            if path == "/api/auth/z/login" {
                let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                if body["token"] != ZAI_ACCESS {
                    return reply(400, json!({"code":400,"msg":"wrong token"}));
                }
                return reply(200, json!({"code":200,"data":{"access_token":BUSINESS_JWT}}));
            }
            if path == "/api/biz/customer/getCustomerInfo" {
                if auth != format!("Bearer {BUSINESS_JWT}") {
                    return reply(401, json!({"code":401,"msg":"unauthorized"}));
                }
                return reply(200, json!({"code":200,"data":{"organizations":[{
                    "organizationId":"org-1","organizationName":"默认机构",
                    "projects":[{"projectId":"p-1","projectName":"默认项目","projectType":"1"}],
                }]}}));
            }
            if path.ends_with("/api_keys") && method == axum::http::Method::GET {
                return reply(200, json!({"code":200,"data":[]}));
            }
            if path.ends_with("/api_keys") && method == axum::http::Method::POST {
                return reply(200, json!({"code":200,"data":{"apiKey":"key123","name":"zcode-api-key"}}));
            }
            if path.ends_with("/copy/key123") {
                return reply(200, json!({"code":200,"data":{"secretKey":"secret456"}}));
            }
            reply(500, json!({"code":500,"msg":"unexpected endpoint"}))
        }
    })).await;
    let (state, _dir) = test_state();
    let endpoints = vec![("https://zcode.z.ai", base.clone()), ("https://api.z.ai", base)];
    TEST_ENDPOINTS
        .scope(endpoints, async {
            // StartReturnsAuthorizeURLAndSession
            let res = device_glm::start(&state).await.expect("glm start");
            assert_eq!(res["device_code"], "flow-123");
            assert_eq!(res["verification_uri"], "https://chat.z.ai/api/oauth/authorize?x=1");
            // PollTokenIsHexLikeTheCLI
            let token = res["session"]["zcodePollToken"].as_str().unwrap_or_default();
            assert!(hex64(token), "zcodePollToken = {token:?}, want 64 lowercase hex chars");

            // PendingPollReturnsAuthorizationPending
            pending.store(true, Ordering::SeqCst);
            let session = json!({"zcodePollToken":"dummy"}).as_object().cloned().unwrap();
            let waiting = device_glm::poll(&state, &session, "flow-123").await;
            assert!(
                waiting.as_ref().is_err_and(|error| error.contains("authorization_pending")),
                "expected authorization_pending, got {:?}",
                waiting.err()
            );

            // ReadyDerivesCodingPlanKeyAndPsd
            pending.store(false, Ordering::SeqCst);
            let tokens = device_glm::poll(&state, &session, "flow-123").await.expect("glm poll");
            assert_eq!(tokens.access, "key123.secret456");
            assert_eq!(tokens.refresh, "", "no refresh grant upstream");
            assert_eq!(tokens.email, "feavy@example.com");
            assert_eq!(tokens.name, "Feavy");
            assert_eq!(extra(&tokens, "authMethod"), "cli_poll");
            assert_eq!(extra(&tokens, "zcodeJwtToken"), ZCODE_JWT);
            assert_eq!(extra(&tokens, "zaiBusinessToken"), BUSINESS_JWT);
            assert_eq!(extra(&tokens, "zaiRefreshToken"), ZAI_REFRESH);

            // MissingPollTokenFailsCleanly
            let missing = device_glm::poll(&state, &Map::new(), "flow-123").await;
            assert!(
                missing.as_ref().is_err_and(|error| error.contains("access_denied")),
                "expected access_denied, got {:?}",
                missing.err()
            );
        })
        .await;
}

// go: internal/handlers/oauth/device_test.go::TestKimiHeaders_deviceId
#[test]
fn kimi_headers_carry_the_device_id() {
    let headers = device_start::kimi_headers("dev-1");
    assert_eq!(headers["X-Msh-Device-Id"], "dev-1");
    assert_eq!(headers["X-Msh-Platform"], "9router");
}

// go: internal/handlers/oauth/device_test.go::TestHandleDevicePoll_SlowDownInterval
#[tokio::test]
async fn slow_down_reply_keeps_the_servers_interval() {
    let base = serve(Router::new().fallback(|| async {
        axum::Json(json!({"error":"slow_down","interval":15}))
    }))
    .await;
    let (state, _dir) = test_state();
    let app = super::routes(state);
    let (status, body) = TEST_ENDPOINTS
        .scope(
            vec![("https://github.com", base)],
            call(
                app,
                json_request(
                    "POST",
                    "/api/oauth/device/poll",
                    r#"{"provider":"github","device_code":"test-code"}"#,
                ),
            ),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "pending");
    assert_eq!(body["interval"], 15);
}

// go: internal/handlers/oauth/zcode_login_headers_test.go::TestZcodeLoginHeadersMirrorShippedClient
#[test]
fn zcode_login_headers_mirror_the_shipped_client() {
    let headers = device_zcode::login_headers(&device_zcode::origin());
    for (name, want) in [
        ("User-Agent", "ZCode/4.2.1"),
        ("X-ZCode-App-Version", "4.2.1"),
        ("X-Title", "Z Code@electron"),
        ("HTTP-Referer", "https://zcode.z.ai"),
        ("X-Release-Channel", "production"),
    ] {
        assert_eq!(headers[name], want, "header {name:?}");
    }
    let platform = headers["X-Platform"].to_str().unwrap();
    assert!(platform.contains('-'), "X-Platform = {platform:?}, want <platform>-<arch>");
    let category = headers["X-Os-Category"].to_str().unwrap();
    assert!(
        ["linux", "windows", "macos"].contains(&category),
        "X-Os-Category = {category:?}, want a client OS category"
    );
}

fn zcode_tokens(access: &str, email: &str, identity: Option<(&str, &str, &str)>) -> DeviceTokens {
    let mut tokens = DeviceTokens {
        access: access.into(),
        email: email.into(),
        ..Default::default()
    };
    if let Some((device, seed, account)) = identity {
        tokens.extra.insert("deviceId".into(), json!(device));
        tokens.extra.insert("sessionSeed".into(), json!(seed));
        tokens.extra.insert("accountUUID".into(), json!(account));
    }
    tokens
}

fn row_data(state: &ApiState, id: &str) -> Value {
    let row = state.repo.get_provider_connection_by_id(id).unwrap().unwrap();
    serde_json::from_str(&row.data).unwrap()
}

// go: internal/handlers/oauth/zcode_device_test.go::TestSaveDeviceConnectionZcode_reusesAccountRowAndIdentity
#[tokio::test]
async fn zcode_relogin_reuses_the_account_row_and_identity() {
    let (state, _dir) = test_state();
    let (first, _, _) = save_connection(
        &state,
        "zcode",
        zcode_tokens("plan-jwt-one", "user@example.com", Some(("dev-1", "seed-1", "acct-1"))),
    )
    .await;
    assert!(!first.is_empty(), "first login inserted no connection");
    let (second, _, _) = save_connection(
        &state,
        "zcode",
        zcode_tokens("plan-jwt-two", "user@example.com", Some(("dev-2", "seed-2", "acct-1"))),
    )
    .await;
    assert_eq!(second, first, "re-login created a second row");
    assert_eq!(
        state.repo.get_provider_connections("zcode", false).unwrap().len(),
        1,
        "expected one zcode row after re-login"
    );
    let data = row_data(&state, &first);
    assert_eq!(data["apiKey"], "plan-jwt-two", "expected the newest plan JWT");
    assert_eq!(data["providerSpecificData"]["deviceId"], "dev-1", "device identity was replaced");
    assert_eq!(data["providerSpecificData"]["sessionSeed"], "seed-1", "session seed was replaced");
}

#[tokio::test]
async fn zcode_relogin_replaces_the_refresh_token() {
    let (state, _dir) = test_state();
    let mut id = String::new();
    for (access, refresh, want) in [
        ("jwt-1", "rt-1", "rt-1"),
        ("jwt-2", "rt-2", "rt-2"),
        // A login that returns none keeps the stored one.
        ("jwt-3", "", "rt-2"),
    ] {
        let mut tokens = zcode_tokens(access, "user@example.com", None);
        tokens.refresh = refresh.into();
        let (saved, _, _) = save_connection(&state, "zcode", tokens).await;
        assert!(id.is_empty() || saved == id, "re-login created a second row");
        id = saved;
        assert_eq!(row_data(&state, &id)["refreshToken"], want, "{access}");
    }
}

// go: internal/handlers/oauth/zcode_device_test.go::TestSaveDeviceConnectionZcode_separateAccountsStaySeparate
#[tokio::test]
async fn zcode_accounts_stay_independent() {
    let (state, _dir) = test_state();
    let (a, _, _) = save_connection(&state, "zcode", zcode_tokens("jwt-a", "a@example.com", None)).await;
    let (b, _, _) = save_connection(&state, "zcode", zcode_tokens("jwt-b", "b@example.com", None)).await;
    assert!(!a.is_empty() && !b.is_empty() && a != b, "expected two distinct rows, got {a:?} and {b:?}");
    let active = state.repo.get_provider_connections("zcode", true).unwrap();
    assert_eq!(active.len(), 2, "expected both accounts active");
}

// go: internal/handlers/oauth/zcode_identity_filter_test.go::TestZcodeExistingIdentitySkipsDisabledRows
#[tokio::test]
async fn zcode_identity_skips_disabled_rows() {
    let (state, _dir) = test_state();
    for (id, active) in [("zc-active", true), ("zc-disabled", false)] {
        let data = json!({
            "email": "person@example.com",
            "providerSpecificData": {"deviceId": id, "sessionSeed": format!("seed-{id}")},
        });
        state
            .repo
            .create_provider_connection(id, "zcode", "oauth", &format!("row {id}"), Some(1), data.as_object().unwrap())
            .unwrap();
        if !active {
            state.repo.set_connection_active(id, false).unwrap();
        }
    }
    let (id, specific) =
        zcode_existing_identity(&state, "person@example.com").expect("an active row");
    assert_eq!(id, "zc-active", "identity id");
    assert_eq!(specific["deviceId"], "zc-active", "the active row's deviceId");
}

// ---- Qoder post-login catalog fill and Teams identity ----

struct CatalogSeen {
    calls: AtomicUsize,
    headers: Mutex<HeaderMap>,
    paths: Mutex<Vec<String>>,
}

async fn catalog_upstream() -> (Arc<CatalogSeen>, String) {
    let seen = Arc::new(CatalogSeen {
        calls: AtomicUsize::new(0),
        headers: Mutex::new(HeaderMap::new()),
        paths: Mutex::new(Vec::new()),
    });
    let handler = seen.clone();
    let origin = serve(Router::new().fallback(move |uri: Uri, headers: HeaderMap| {
        let seen = handler.clone();
        async move {
            seen.calls.fetch_add(1, Ordering::SeqCst);
            seen.paths.lock().unwrap().push(uri.path().to_owned());
            *seen.headers.lock().unwrap() = headers;
            axum::Json(json!({"chat":[{"key":"qfmodel","enable":true,"display_name":"Qwen3.8-Flash"}]}))
        }
    }))
    .await;
    (seen, origin)
}

fn qoder_tokens(access: &str, extra: Value) -> DeviceTokens {
    DeviceTokens {
        access: access.into(),
        extra: extra.as_object().cloned().unwrap_or_default(),
        ..Default::default()
    }
}

// go: internal/handlers/oauth/device_qoder_catalog_test.go::TestRefreshQoderCatalogAfterDeviceLogin
// go: internal/handlers/oauth/device_qoder_catalog_test.go::TestRefreshQoderCatalogAfterDeviceLoginUsesDeviceClient
#[tokio::test]
async fn catalog_fill_after_login_is_signed_and_region_isolated() {
    use busbar_executor::qoder_endpoints::{endpoints, region};
    for (provider, want_url) in [
        ("qoder", "https://api3.qoder.sh/algo/api/v2/model/list"),
        ("qoder-cn", "https://gateway.qoder.com.cn/algo/api/v2/model/list"),
    ] {
        let (state, _dir) = test_state();
        let (seen, origin) = catalog_upstream().await;
        let tokens = qoder_tokens("dt-fresh", json!({"userId":"u1","machineId":"m1"}));
        refresh_qoder_catalog_after_device_login(&state, provider, &tokens, Some(&origin)).await;

        assert_eq!(seen.calls.load(Ordering::SeqCst), 1, "{provider}: catalog fetch count");
        assert_eq!(*seen.paths.lock().unwrap(), ["/algo/api/v2/model/list"]);
        // Provider isolation: the URL the fill targets is keyed by the provider's region.
        assert_eq!(endpoints(region(provider, "")).2, want_url, "{provider}");
        let headers = seen.headers.lock().unwrap();
        assert_eq!(headers["cosy-user"], "u1");
        assert!(
            headers["authorization"].to_str().unwrap().starts_with("Bearer COSY."),
            "want a COSY signature"
        );
        assert_eq!(headers["cosy-machineid"], "m1");
    }
}

// go: internal/handlers/oauth/device_qoder_catalog_test.go::TestRefreshQoderCatalogAfterDeviceLoginSkips
#[tokio::test]
async fn catalog_fill_is_skipped_without_a_network_call() {
    let cases = [
        ("other provider", "github", qoder_tokens("dt-x", json!({"userId":"u1"}))),
        ("empty token", "qoder", qoder_tokens("", json!({"userId":"u1"}))),
        ("pat cannot sign", "qoder", qoder_tokens("pt-x", json!({"userId":"u1"}))),
        ("missing user id", "qoder", qoder_tokens("dt-x", json!({"machineId":"m1"}))),
    ];
    for (name, provider, tokens) in cases {
        let (state, _dir) = test_state();
        let (seen, origin) = catalog_upstream().await;
        refresh_qoder_catalog_after_device_login(&state, provider, &tokens, Some(&origin)).await;
        assert_eq!(seen.calls.load(Ordering::SeqCst), 0, "{name}: skip case made catalog calls");
    }
}

// go: internal/handlers/oauth/device_qoder_catalog_test.go::TestRefreshQoderCatalogAfterDeviceLoginFailureIsNotFatal
#[tokio::test]
async fn catalog_fill_failure_is_not_fatal() {
    let (state, _dir) = test_state();
    let tokens = qoder_tokens("dt-fresh", json!({"userId":"u1"}));
    // Nothing listens on port 1: the fill fails and the function still returns.
    refresh_qoder_catalog_after_device_login(&state, "qoder", &tokens, Some("http://127.0.0.1:1")).await;
}

// go: internal/handlers/oauth/device_qoder_team_test.go::TestQoderTeamCatalogRefreshUsesCNHost
#[tokio::test]
async fn teams_catalog_fill_runs_on_the_cn_gateway() {
    use busbar_executor::qoder_endpoints::{endpoints, region};
    let (state, _dir) = test_state();
    let (seen, origin) = catalog_upstream().await;
    let tokens = qoder_tokens("dt-team", json!({"userId":"u1","machineId":"m1"}));
    refresh_qoder_catalog_after_device_login(&state, "qoder-team", &tokens, Some(&origin)).await;
    assert_eq!(seen.calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        endpoints(region("qoder-team", "")).2,
        "https://gateway.qoder.com.cn/algo/api/v2/model/list",
        "want the CN gateway"
    );
}

/// A Qoder upstream answering the Teams device poll and userinfo.
async fn team_login(userinfo: &'static str, state: &ApiState, nonce: &str) -> (StatusCode, Value) {
    let origin = serve(
        Router::new()
            .route(
                "/api/v1/deviceToken/poll",
                get(|| async {
                    axum::Json(json!({"token":"dt-team","refresh_token":"rt-team","expires_in":3600}))
                }),
            )
            .route(
                "/api/v1/userinfo",
                get(move || async move {
                    (
                        [("content-type", "application/json")],
                        userinfo,
                    )
                }),
            ),
    )
    .await;
    let app = routes_with_qoder_endpoints(state.clone(), QoderEndpoints { origin: Some(origin) });
    let body = format!(
        r#"{{"provider":"qoder-team","device_code":"{nonce}","session":{{"verifier":"verifier-1"}}}}"#
    );
    call(app, json_request("POST", "/api/oauth/device/poll", &body)).await
}

fn team_rows(state: &ApiState) -> Vec<Value> {
    state
        .repo
        .get_provider_connections("qoder-team", false)
        .unwrap()
        .into_iter()
        .map(|row| serde_json::from_str(&row.data).unwrap())
        .collect()
}

// go: internal/handlers/oauth/device_qoder_team_test.go::TestQoderTeamPollUsesCNOpenAPIAndStoresOrg
#[tokio::test]
async fn team_poll_stores_the_organization_identity() {
    let (state, _dir) = test_state();
    let (status, out) = team_login(
        r#"{"id":"user-7","email":"dev@example.com","name":"Dev","organization":{"id":"org-9","name":"Acme"}}"#,
        &state,
        "nonce-1",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(out["status"], "authorized", "{out}");
    let rows = team_rows(&state);
    assert_eq!(rows.len(), 1, "expected exactly 1 qoder-team connection");
    let psd = &rows[0]["providerSpecificData"];
    assert_eq!(psd["orgId"], "org-9");
    assert_eq!(psd["organizationId"], "org-9");
    assert_eq!(psd["orgName"], "Acme");
    // Exact strings, not a substring: a doubled suffix would still contain "Acme".
    assert_eq!(rows[0]["email"], "dev@example.com (Acme)");
    assert_eq!(out["name"], "dev@example.com (Acme)");
}

// go: internal/handlers/oauth/device_qoder_team_test.go::TestQoderTeamPollWithoutOrgKeepsPlainEmail
#[tokio::test]
async fn team_poll_without_an_organization_keeps_the_plain_email() {
    let (state, _dir) = test_state();
    let (status, out) = team_login(
        r#"{"id":"user-8","email":"solo@example.com","name":"Solo"}"#,
        &state,
        "nonce-2",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{out}");
    let rows = team_rows(&state);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["email"], "solo@example.com");
    let org = rows[0]["providerSpecificData"]["orgId"].as_str().unwrap_or_default();
    assert_eq!(org, "", "orgId");
}

// go: internal/handlers/oauth/device_qoder_team_test.go::TestQoderTeamDoesNotCollideWithPersonalQoderCN
#[tokio::test]
async fn team_and_personal_rows_do_not_collide() {
    let (state, _dir) = test_state();
    let (status, out) = team_login(
        r#"{"id":"user-7","email":"dev@example.com","organization_id":"org-9","organization_name":"Acme"}"#,
        &state,
        "nonce-3",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{out}");
    // A personal qoder-cn login for the same account, no organization suffix.
    let mut personal = qoder_tokens("dt-personal", json!({"userId":"user-7","machineId":"m-7"}));
    personal.email = "dev@example.com".into();
    save_connection(&state, "qoder-cn", personal).await;

    let teams = team_rows(&state);
    let cn = state.repo.get_provider_connections("qoder-cn", false).unwrap();
    assert_eq!((teams.len(), cn.len()), (1, 1), "rows: teams and personal, want 1 and 1");
    let personal_email = serde_json::from_str::<Value>(&cn[0].data).unwrap()["email"].clone();
    assert_ne!(teams[0]["email"], personal_email, "teams and personal rows share an email");
    assert_eq!(teams[0]["email"], "dev@example.com (Acme)");
}
