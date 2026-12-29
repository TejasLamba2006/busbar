//! Go dashboard login, session timeout, auth status and TOTP tests, driven through the full router.

use std::{net::SocketAddr, sync::Arc, time::SystemTime};

use axum::{
    body::Body,
    extract::ConnectInfo,
    http::{HeaderMap, Method, Request, StatusCode, header},
};
use busbar_auth::{AuthState, derive_cli_token, load_or_create_secret};
use busbar_db::{Db, repo::Repo};
use busbar_server::{AppState, Config, build_router};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

const SECRET: &str = "jwt-test-secret";
const NEVER_MAX_AGE: u64 = 400 * 24 * 60 * 60;

struct Fixture {
    _dir: TempDir,
    state: AppState,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().expect("data dir");
    let config = Config {
        host: "127.0.0.1".into(),
        port: 0,
        data_dir: dir.path().into(),
        jwt_secret: Some(SECRET.into()),
        initial_password: None,
        ..Default::default()
    };
    let db = Db::open(config.db_path()).expect("database");
    busbar_db::schema::ensure_core_schema(&db).expect("schema");
    let repo = Arc::new(Repo::new(db.clone()));
    let machine_id = load_or_create_secret(&dir.path().join("machine-id"), 16).expect("machine id");
    let cli_secret = load_or_create_secret(&dir.path().join("auth/cli-secret"), 32).expect("cli secret");
    let auth = AuthState {
        repo: repo.clone(),
        jwt_secret: SECRET.into(),
        cli_token: derive_cli_token(&machine_id, &cli_secret).into(),
        initial_password: None,
    };
    let (shutdown, _) = tokio::sync::broadcast::channel(1);
    let chat = busbar_chat::ChatState::new(db.clone(), repo.clone());
    let state = AppState::from(busbar_server::AppParts {
        config: Arc::new(config),
        db,
        repo,
        auth,
        http: reqwest::Client::new(),
        token_refresher: Arc::new(busbar_auth::token_refresh::NoRefresher),
        shutdown,
        stop_requested: tokio_util::sync::CancellationToken::new(),
        draining: Arc::default(),
        chat,
        console_log: busbar_api::system::install_console_log(),
    });
    Fixture { _dir: dir, state }
}

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    body: Value,
}

impl Reply {
    /// `auth_token` cookie the reply set: (value, Max-Age), `None` when it set no non-empty one.
    fn session(&self) -> Option<(String, u64)> {
        self.headers.get_all(header::SET_COOKIE).iter().find_map(|value| {
            let text = value.to_str().ok()?;
            let rest = text.strip_prefix("auth_token=")?;
            let token = rest.split(';').next()?.to_owned();
            let max_age = text.split("Max-Age=").nth(1)?.split(';').next()?.parse().ok()?;
            (!token.is_empty()).then_some((token, max_age))
        })
    }
}

struct Req<'a> {
    method: Method,
    uri: &'a str,
    body: Option<&'a str>,
    peer: &'a str,
    headers: Vec<(&'a str, String)>,
}

fn req<'a>(method: Method, uri: &'a str, body: Option<&'a str>, peer: &'a str) -> Req<'a> {
    Req { method, uri, body, peer, headers: Vec::new() }
}

impl<'a> Req<'a> {
    fn header(mut self, name: &'a str, value: impl Into<String>) -> Self {
        self.headers.push((name, value.into()));
        self
    }
}

async fn send(fixture: &Fixture, request: Req<'_>) -> Reply {
    let mut builder = Request::builder().method(request.method).uri(request.uri);
    for (name, value) in &request.headers {
        builder = builder.header(*name, value);
    }
    let body = match request.body {
        Some(text) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(text.to_owned())
        }
        None => Body::empty(),
    };
    let mut http = builder.body(body).expect("request");
    let peer: SocketAddr = request.peer.parse().expect("peer");
    http.extensions_mut().insert(ConnectInfo(peer));
    let response = build_router(fixture.state.clone()).oneshot(http).await.expect("response");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.expect("body");
    Reply { status, headers, body: serde_json::from_slice(&bytes).unwrap_or(Value::Null) }
}

fn store_password(fixture: &Fixture, password: &str) {
    let hash = bcrypt::hash(password, 4).expect("bcrypt");
    set_settings(fixture, json!({"password": hash}));
}

fn set_settings(fixture: &Fixture, update: Value) {
    let Value::Object(update) = update else { unreachable!() };
    fixture.state.repo.update_settings_raw(&update).expect("settings");
}

async fn login(fixture: &Fixture, peer: &str, password: &str) -> Reply {
    let body = json!({"password": password}).to_string();
    send(fixture, req(Method::POST, "/api/auth/login", Some(&body), peer)).await
}

/// The TOTP routes sit behind the dashboard gate; the CLI token is the way in.
fn cli<'a>(fixture: &Fixture, request: Req<'a>) -> Req<'a> {
    let token = fixture.state.auth.cli_token.to_string();
    request.header("x-9r-cli-token", token)
}

fn cookie_of(token: &str) -> String {
    format!("auth_token={token}")
}

// go: internal/handlers/dashboard/auth_test.go::TestHandleAuthLogin_InvalidPassword
#[tokio::test]
async fn login_invalid_password() {
    let f = fixture();
    let reply = login(&f, "198.51.100.20:1000", "wrong").await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{}", reply.body);
    assert!(reply.body.to_string().contains("Invalid password"), "{}", reply.body);
}

// go: internal/handlers/dashboard/auth_test.go::TestHandleAuthLogin_SetsSessionCookie
#[tokio::test]
async fn login_sets_session_cookie() {
    let f = fixture();
    store_password(&f, "s3cret-pass");
    let reply = login(&f, "198.51.100.21:1000", "s3cret-pass").await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let cookie = reply
        .headers
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find(|text| text.starts_with("auth_token="))
        .expect("auth_token cookie");
    assert!(cookie.contains("HttpOnly"), "session cookie must be httpOnly: {cookie}");
    let (token, _) = reply.session().expect("session token");
    assert!(
        busbar_auth::verify_session(&token, SECRET, SystemTime::now()).is_some(),
        "session cookie must carry a verifiable token"
    );
}

// go: internal/handlers/dashboard/auth_test.go::TestHandleAuthLogout_ClearsCookie
#[tokio::test]
async fn logout_clears_cookie() {
    let f = fixture();
    let reply = send(&f, req(Method::POST, "/api/auth/logout", None, "198.51.100.22:1000")).await;
    assert_eq!(reply.status, StatusCode::OK);
    let cookie = reply
        .headers
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find(|text| text.starts_with("auth_token="))
        .expect("logout must clear the session cookie");
    assert!(cookie.starts_with("auth_token=;"), "logout cookie should be empty: {cookie}");
    assert!(cookie.contains("Max-Age=0"), "logout cookie should expire immediately: {cookie}");
}

// go: internal/handlers/dashboard/auth_test.go::TestHandleAuthLogin_RemoteDefaultPasswordMustChange
#[tokio::test]
async fn login_remote_default_password_must_change() {
    let f = fixture();
    let reply = send(
        &f,
        req(Method::POST, "/api/auth/login", Some(r#"{"password":"123456"}"#), "203.0.113.11:1234")
            .header("host", "203.0.113.11:20130"),
    )
    .await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN, "{}", reply.body);
    assert_eq!(reply.body["mustChangePassword"], true);
    assert!(reply.session().is_none(), "remote default login must not issue a session cookie");
}

// go: internal/handlers/dashboard/auth_test.go::TestHandleAuthLogin_RemoteDefaultPassword_HostSpoofingFails
#[tokio::test]
async fn login_remote_default_password_host_spoofing_fails() {
    let f = fixture();
    let reply = send(
        &f,
        req(Method::POST, "/api/auth/login", Some(r#"{"password":"123456"}"#), "203.0.113.12:1234")
            .header("host", "localhost"),
    )
    .await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN, "{}", reply.body);
    assert_eq!(reply.body["mustChangePassword"], true);
}

// go: internal/handlers/dashboard/auth_test.go::TestHandleAuthStatus_SessionRoundTrip
#[tokio::test]
async fn auth_status_session_round_trip() {
    let f = fixture();
    store_password(&f, "s3cret-pass");
    let anon = send(&f, req(Method::GET, "/api/auth/status", None, "198.51.100.1:1000")).await;
    assert_eq!(anon.status, StatusCode::OK);
    assert_eq!(anon.body["requireLogin"], true, "requireLogin defaults on when unset");
    assert_eq!(anon.body["authenticated"], false);
    assert_eq!(anon.body["hasPassword"], true);

    let logged_in = login(&f, "198.51.100.1:1000", "s3cret-pass").await;
    let (token, _) = logged_in.session().expect("login cookie");
    let status = send(
        &f,
        req(Method::GET, "/api/auth/status", None, "198.51.100.1:1000").header("cookie", cookie_of(&token)),
    )
    .await;
    assert_eq!(status.body["authenticated"], true);
}

// go: internal/handlers/dashboard/auth_test.go::TestHandleRequireLogin_ReflectsSetting
#[tokio::test]
async fn require_login_reflects_setting() {
    let f = fixture();
    let read = || async {
        send(&f, req(Method::GET, "/api/settings/require-login", None, "198.51.100.2:1000")).await.body
    };
    assert_eq!(read().await["requireLogin"], true, "unset requireLogin should be true");
    set_settings(&f, json!({"requireLogin": false}));
    assert_eq!(read().await["requireLogin"], false, "requireLogin false should be honored");
}

// go: internal/handlers/dashboard/auth_test.go::TestHandleAuthLogin_LocksOutAfterFiveFails
#[tokio::test]
async fn login_locks_out_after_five_fails() {
    let f = fixture();
    let peer = "198.51.100.3:1000";
    let mut last = login(&f, peer, "wrong").await;
    for _ in 1..5 {
        last = login(&f, peer, "wrong").await;
    }
    assert_eq!(last.status, StatusCode::TOO_MANY_REQUESTS, "{}", last.body);
    assert!(last.headers.get(header::RETRY_AFTER).is_some(), "lockout carries Retry-After");
    assert!(last.body.get("retryAfter").is_some(), "lockout body includes retryAfter");
    assert!(last.body.get("resetHint").is_some(), "lockout body includes resetHint");
    assert_eq!(login(&f, peer, "wrong").await.status, StatusCode::TOO_MANY_REQUESTS);
}

// go: internal/handlers/dashboard/auth_test.go::TestHandleAuthLogin_RemoteDefaultPasswordRotation
#[tokio::test]
async fn login_remote_default_password_rotation() {
    let f = fixture();
    let body = r#"{"password":"123456","newPassword":"custom-new-password"}"#;
    // Unlike Go, choosing a new password does not let a remote caller claim an install on 123456.
    let remote = send(
        &f,
        req(Method::POST, "/api/auth/login", Some(body), "203.0.113.10:1234").header("host", "203.0.113.10:20130"),
    )
    .await;
    assert_eq!(remote.status, StatusCode::FORBIDDEN, "{}", remote.body);
    let reply = send(
        &f,
        req(Method::POST, "/api/auth/login", Some(body), "127.0.0.21:1234").header("host", "localhost:20130"),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!((&reply.body["success"], &reply.body["mustChangePassword"]), (&json!(true), &json!(false)));
    assert!(reply.session().is_some(), "successful rotation must issue a session cookie");
    assert!(busbar_auth::verify_password(&f.state.auth, "custom-new-password").await.unwrap());
    assert!(!busbar_auth::verify_password(&f.state.auth, "123456").await.unwrap());
}

// go: internal/handlers/dashboard/auth_test.go::TestHandleAuthLogin_TunnelAndSSOGates
#[tokio::test]
async fn login_tunnel_and_sso_gates() {
    let f = fixture();
    store_password(&f, "s3cret-pass");
    set_settings(&f, json!({"tunnelUrl": "https://tunnel.example.com"}));
    let tunnel = send(
        &f,
        req(Method::POST, "/api/auth/login", Some(r#"{"password":"s3cret-pass"}"#), "198.51.100.5:1000")
            .header("host", "tunnel.example.com"),
    )
    .await;
    assert_eq!(tunnel.status, StatusCode::FORBIDDEN, "tunnel login: {}", tunnel.body);

    set_settings(
        &f,
        json!({"tunnelDashboardAccess": true, "authMode": "sso", "ssoType": "oidc",
            "oidcIssuerUrl": "https://idp.example.com", "oidcClientId": "client-id",
            "oidcClientSecret": "client-secret"}),
    );
    // Nobody is on the allowed list yet, so SSO cannot let anyone in and the password still does.
    assert_eq!(login(&f, "198.51.100.5:1000", "s3cret-pass").await.status, StatusCode::OK);
    set_settings(&f, json!({"ssoAllowedEmails": ["me@example.com"]}));
    let settings = f.state.repo.get_settings_raw().expect("settings");
    set_settings(&f, json!({"ssoLoginOk": busbar_auth::sso::login_fingerprint(&settings, "oidc")}));
    let sso = login(&f, "198.51.100.5:1000", "s3cret-pass").await;
    assert_eq!(sso.status, StatusCode::FORBIDDEN, "SSO-only password login: {}", sso.body);
    assert!(
        sso.body.to_string().contains("Use OIDC sign in"),
        "the SSO gate, not the tunnel gate, must refuse this login: {}",
        sso.body
    );
}

// go: internal/handlers/dashboard/auth_test.go::TestHandleAuthStatus_SSOFlagsAndIdentity
#[tokio::test]
async fn auth_status_sso_flags_and_identity() {
    let f = fixture();
    let anon = send(&f, req(Method::GET, "/api/auth/status", None, "198.51.100.6:1000")).await;
    assert_eq!((&anon.body["oidcConfigured"], &anon.body["samlConfigured"]), (&json!(false), &json!(false)));
    assert!(anon.body["oidcName"].is_null() && anon.body["samlName"].is_null(), "{}", anon.body);

    set_settings(
        &f,
        json!({"oidcIssuerUrl": "https://idp.example.com/", "oidcClientId": "client-id",
            "oidcClientSecret": "client-secret", "samlEntryPoint": "https://idp.example.com/sso",
            "samlCert": "cert-body"}),
    );
    let flagged = send(&f, req(Method::GET, "/api/auth/status", None, "198.51.100.6:1000")).await;
    assert_eq!((&flagged.body["oidcConfigured"], &flagged.body["samlConfigured"]), (&json!(true), &json!(true)));
}

// go: internal/handlers/dashboard/auth_test.go::TestHandleAuthLogin_HonorsSessionTimeout
#[tokio::test]
async fn login_honors_session_timeout() {
    let f = fixture();
    store_password(&f, "s3cret-pass");
    let cases: [(&str, u64, u64); 3] = [
        ("15m", 15 * 60, 15 * 60),
        ("7d", 7 * 24 * 60 * 60, 7 * 24 * 60 * 60),
        ("never", NEVER_MAX_AGE, 0),
    ];
    for (setting, want_max_age, want_ttl) in cases {
        set_settings(&f, json!({"sessionTimeout": setting}));
        let reply = login(&f, "198.51.100.7:1000", "s3cret-pass").await;
        assert_eq!(reply.status, StatusCode::OK, "{setting}: {}", reply.body);
        let (token, max_age) = reply.session().expect("login must set the session cookie");
        assert_eq!(max_age, want_max_age, "cookie Max-Age for sessionTimeout {setting}");
        let claims = busbar_auth::verify_session(&token, SECRET, SystemTime::now()).expect("cookie decodes");
        if want_ttl == 0 {
            assert_eq!(claims.exp, 0, "never token carries no expiry");
            continue;
        }
        let want = std::time::UNIX_EPOCH.elapsed().unwrap().as_secs() + want_ttl;
        assert!(claims.exp.abs_diff(want) <= 5, "{setting}: exp {} want about {want}", claims.exp);
    }
}

// go: internal/handlers/dashboard/auth_totp_test.go::TestHandleAuthLogin_RequiresTotpWhenEnabled
#[tokio::test]
async fn login_requires_totp_when_enabled() {
    let f = fixture();
    store_password(&f, "s3cret-pass");
    let secret = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
    let armed = json!({"enabled":true,"secret":secret,"backupHashes":[],"pendingSecret":"","pendingBackupHashes":[]});
    f.state.repo.set_kv("totp", "config", &armed.to_string()).expect("arm totp");
    let reply = login(&f, "198.51.100.8:1000", "s3cret-pass").await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{}", reply.body);
    assert_eq!(reply.body["totpRequired"], true);
    assert!(reply.body.get("remainingBeforeLock").is_some(), "a TOTP miss counts toward the lockout");
    assert!(reply.session().is_none(), "a failed second factor must not set a session cookie");
}

/// Runs setup and enable through the route and returns (secret, backup codes).
async fn enable_totp(f: &Fixture, peer: &str) -> (String, Vec<String>) {
    let setup = send(f, cli(f, req(Method::POST, "/api/auth/totp", Some(r#"{"action":"setup"}"#), peer))).await;
    assert_eq!(setup.status, StatusCode::OK, "{}", setup.body);
    let secret = setup.body["secret"].as_str().unwrap().to_owned();
    let codes = setup.body["backupCodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|code| code.as_str().unwrap().to_owned())
        .collect();
    let code = totp_now(&secret);
    let body = json!({"action":"enable","code":code}).to_string();
    let enabled = send(f, cli(f, req(Method::POST, "/api/auth/totp", Some(&body), peer))).await;
    assert_eq!(enabled.status, StatusCode::OK, "{}", enabled.body);
    (secret, codes)
}

fn totp_now(secret: &str) -> String {
    let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_secs();
    busbar_auth::totp_code_at(secret, now).expect("totp code")
}

async fn login_with_code(f: &Fixture, peer: &str, password: &str, code: &str) -> Reply {
    let body = json!({"password": password, "totpCode": code}).to_string();
    send(f, req(Method::POST, "/api/auth/login", Some(&body), peer)).await
}

// go: internal/handlers/dashboard/auth_totp_test.go::TestHandleAuthLogin_TotpValidCodeSucceeds
#[tokio::test]
async fn login_totp_valid_code_succeeds() {
    let f = fixture();
    store_password(&f, "s3cret-pass");
    let (secret, _) = enable_totp(&f, "198.51.100.9:1000").await;
    let reply = login_with_code(&f, "198.51.100.9:1000", "s3cret-pass", &totp_now(&secret)).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert!(reply.session().is_some(), "a fully verified login must set the session cookie");
}

// go: internal/handlers/dashboard/auth_totp_test.go::TestHandleAuthLogin_TotpBackupCodeOnce
#[tokio::test]
async fn login_totp_backup_code_once() {
    let f = fixture();
    store_password(&f, "s3cret-pass");
    let (_, codes) = enable_totp(&f, "198.51.100.10:1000").await;
    let reply = login_with_code(&f, "198.51.100.10:1000", "s3cret-pass", &codes[0]).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert!(reply.session().is_some(), "backup-code login must set the session cookie");

    busbar_auth::clear_login_lockout("198.51.100.10");
    let again = login_with_code(&f, "198.51.100.10:1000", "s3cret-pass", &codes[0]).await;
    assert_eq!(again.status, StatusCode::UNAUTHORIZED, "{}", again.body);
    assert!(again.session().is_none(), "a consumed backup code must not set a session cookie");
}

// go: internal/handlers/dashboard/auth_totp_test.go::TestHandleAuthLogin_PasswordStillFailsUnderTotp
#[tokio::test]
async fn login_password_still_fails_under_totp() {
    let f = fixture();
    store_password(&f, "s3cret-pass");
    let (secret, _) = enable_totp(&f, "198.51.100.11:1000").await;
    let reply = login_with_code(&f, "198.51.100.11:1000", "wrong", &totp_now(&secret)).await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    assert!(!reply.body.to_string().contains("totpRequired"), "a password failure must not advertise totpRequired");
}

async fn totp_status(f: &Fixture, peer: &str) -> Value {
    send(f, cli(f, req(Method::GET, "/api/auth/totp", None, peer))).await.body
}

async fn totp_post(f: &Fixture, peer: &str, body: &str) -> Reply {
    send(f, cli(f, req(Method::POST, "/api/auth/totp", Some(body), peer))).await
}

// go: internal/handlers/dashboard/auth_totp_test.go::TestHandleAuthTotpSetupEnableDisableFlow
#[tokio::test]
async fn totp_setup_enable_disable_flow() {
    let f = fixture();
    let peer = "198.51.100.12:1000";
    let status = totp_status(&f, peer).await;
    assert_eq!(
        (&status["enabled"], &status["backupCodesRemaining"], &status["hasPendingSetup"]),
        (&json!(false), &json!(0), &json!(false)),
        "default status must be disabled: {status}"
    );

    let setup = totp_post(&f, peer, r#"{"action":"setup"}"#).await;
    assert_eq!(setup.status, StatusCode::OK, "{}", setup.body);
    let secret = setup.body["secret"].as_str().unwrap().to_owned();
    let url = setup.body["otpauthUrl"].as_str().unwrap();
    assert!(
        secret.len() == 32
            && url.contains(&format!("secret={secret}"))
            && setup.body["backupCodes"].as_array().is_some_and(|codes| codes.len() == 10),
        "setup response incomplete: {}",
        setup.body
    );
    let pending = totp_status(&f, peer).await;
    assert_eq!((&pending["hasPendingSetup"], &pending["enabled"]), (&json!(true), &json!(false)));

    assert_eq!(
        totp_post(&f, peer, r#"{"action":"enable","code":"000000"}"#).await.status,
        StatusCode::UNAUTHORIZED
    );
    let code = totp_now(&secret);
    let enable = json!({"action":"enable","code":code}).to_string();
    assert_eq!(totp_post(&f, peer, &enable).await.status, StatusCode::OK);
    let enabled = totp_status(&f, peer).await;
    assert_eq!(
        (&enabled["enabled"], &enabled["backupCodesRemaining"], &enabled["hasPendingSetup"]),
        (&json!(true), &json!(10), &json!(false)),
        "{enabled}"
    );

    let disable = json!({"action":"disable","code":code}).to_string();
    assert_eq!(totp_post(&f, peer, &disable).await.status, StatusCode::OK);
    let disabled = totp_status(&f, peer).await;
    assert_eq!((&disabled["enabled"], &disabled["backupCodesRemaining"]), (&json!(false), &json!(0)));

    assert_eq!(
        totp_post(&f, peer, r#"{"action":"disable","code":"AAAA-AAAA"}"#).await.status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(totp_post(&f, peer, r#"{"action":"bogus"}"#).await.status, StatusCode::BAD_REQUEST);
}

// go: internal/handlers/dashboard/auth_totp_test.go::TestHandleAuthTotpSetupRejectedWhileEnabled
#[tokio::test]
async fn totp_setup_rejected_while_enabled() {
    let f = fixture();
    let peer = "198.51.100.13:1000";
    enable_totp(&f, peer).await;
    assert_eq!(totp_post(&f, peer, r#"{"action":"setup"}"#).await.status, StatusCode::BAD_REQUEST);
}

// go: internal/handlers/dashboard/auth_totp_test.go::TestHandleAuthTotpDisableWithBackupCode
#[tokio::test]
async fn totp_disable_with_backup_code() {
    let f = fixture();
    let peer = "198.51.100.14:1000";
    let (_, codes) = enable_totp(&f, peer).await;
    let body = json!({"action":"disable","code":codes[3]}).to_string();
    assert_eq!(totp_post(&f, peer, &body).await.status, StatusCode::OK);
    assert_eq!(totp_status(&f, peer).await["enabled"], false);
}
