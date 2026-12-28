//! Client sessions through the production router: login, signup, the route allowlist and the
//! re-read of the key row (docs/BUSBAR_DASHBOARD_GAP.md section 1.6).

#[path = "it/common.rs"]
mod common;

use axum::{
    body::Body,
    extract::ConnectInfo,
    http::{Method, Request, header},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use common::{Env, Res};
use hmac::{Hmac, Mac};
use busbar_db::SqlExt;
use serde_json::{Value, json};
use sha2::Sha256;
use std::net::SocketAddr;

const PASSWORD: &str = "owner-password";
const CLIENT_KEY: &str = "sk-busbar-client-key";

fn env() -> Env {
    let env = Env::with_config(|config| config.initial_password = Some(PASSWORD.into()));
    // A key row as Busbar writes it.
    env.db
        .with(|c| {
            c.execute(
                "INSERT INTO apiKeys (id,key,name,isActive,createdAt,clientEmail) VALUES ('client-1',?,'Acme',1,'2026-01-01T00:00:00.000Z','a@acme.test')",
                [CLIENT_KEY],
            )
            .db()
        })
        .unwrap();
    env
}

/// The lockout buckets are per peer and process-wide, so each test brings its own address.
struct Peer<'a> {
    env: &'a Env,
    addr: SocketAddr,
}

impl Peer<'_> {
    fn at<'a>(env: &'a Env, ip: &str) -> Peer<'a> {
        Peer { env, addr: format!("{ip}:5000").parse().unwrap() }
    }

    async fn send(&self, method: Method, path: &str, cookie: Option<&str>, body: Option<Value>) -> Res {
        let mut request = Request::builder().method(method).uri(path).header(header::HOST, "localhost");
        if let Some(cookie) = cookie {
            request = request.header(header::COOKIE, cookie);
        }
        let mut request = request
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.map_or_else(Body::empty, |body| Body::from(body.to_string())))
            .unwrap();
        request.extensions_mut().insert(ConnectInfo(self.addr));
        self.env.send(request).await
    }

    async fn get(&self, path: &str, cookie: &str) -> Res {
        self.send(Method::GET, path, Some(cookie), None).await
    }

    async fn login(&self, body: Value) -> Res {
        self.send(Method::POST, "/api/auth/login", None, Some(body)).await
    }
}

fn cookie_of(res: &Res) -> String {
    let set = res.headers.get(header::SET_COOKIE).expect("session cookie").to_str().unwrap();
    set.split(';').next().unwrap().to_owned()
}

/// A cookie as Busbar mints it: no `tv`/`ph`, and the plaintext key in the claims.
fn busbar_cookie(env: &Env, claims: Value) -> String {
    let secret = env.state.auth.jwt_secret.as_bytes();
    let part = |value: &Value| URL_SAFE_NO_PAD.encode(value.to_string());
    let mut full = json!({"authenticated": true, "exp": 4_000_000_000_u64});
    full.as_object_mut().unwrap().extend(claims.as_object().unwrap().clone());
    let input = format!("{}.{}", part(&json!({"alg": "HS256", "typ": "JWT"})), part(&full));
    let mut mac = Hmac::<Sha256>::new_from_slice(secret).unwrap();
    mac.update(input.as_bytes());
    format!("auth_token={input}.{}", URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes()))
}

fn busbar_client(env: &Env) -> String {
    busbar_cookie(env, json!({"role": "client", "apiKeyId": "client-1", "apiKey": CLIENT_KEY, "clientEmail": "a@acme.test"}))
}

#[tokio::test]
async fn a_busbar_client_cookie_is_a_client_and_never_the_owner() {
    let env = env();
    let peer = Peer::at(&env, "10.1.0.1");
    let cookie = busbar_client(&env);

    let status = peer.get("/api/auth/status", &cookie).await.json();
    assert_eq!(status["authenticated"], true, "{status}");
    assert_eq!(status["role"], "client");
    assert_eq!(status["clientEmail"], "a@acme.test");
    assert_eq!(status["apiKeyId"], "client-1");
    assert_eq!(status["displayName"], "a@acme.test");

    for (method, path) in [
        (Method::GET, "/api/keys"),
        (Method::PUT, "/api/settings"),
        (Method::PUT, "/settings"),
        (Method::GET, "/api/usage/errors"),
        (Method::GET, "/api/usage/stream"),
        (Method::GET, "/api/provider-nodes"),
        (Method::GET, "/api/combos"),
        (Method::GET, "/api/notifications"),
        (Method::POST, "/api/notifications/read"),
        (Method::GET, "/api/audit"),
        (Method::POST, "/api/auth/oidc/test"),
        (Method::POST, "/api/setup"),
        (Method::GET, "/api/auth/totp"),
        (Method::POST, "/admin/health/reset"),
        (Method::GET, "/api/settings/database"),
    ] {
        let res = peer.send(method.clone(), path, Some(&cookie), Some(json!({}))).await;
        assert_eq!(res.status, 403, "{method} {path}: {}", res.text());
        assert_eq!(res.json()["error"], "Forbidden: Master account required", "{path}");
    }
    for path in ["/api/version", "/api/health", "/api/auth/status"] {
        assert_eq!(peer.get(path, &cookie).await.status, 200, "{path}");
    }

    // The password fingerprint headers cannot promote it either.
    let export = peer
        .send(Method::GET, "/api/settings/database", Some(&cookie), None)
        .await;
    assert_eq!(export.status, 403);

    // Without a key row or with another role the cookie is nothing.
    let gone = busbar_cookie(&env, json!({"role": "client", "apiKeyId": "nope"}));
    assert_eq!(peer.get("/api/keys", &gone).await.status, 401);
    let odd = busbar_cookie(&env, json!({"role": "viewer"}));
    assert_eq!(peer.get("/api/keys", &odd).await.status, 401);
    // The owner's Busbar cookie still works.
    let owner = busbar_cookie(&env, json!({"role": "master"}));
    assert_eq!(peer.get("/api/keys", &owner).await.status, 200);
}

#[tokio::test]
async fn reset_password_from_loopback_is_refused_to_a_client() {
    let env = env();
    let peer = Peer::at(&env, "127.0.0.1");
    let res = peer.send(Method::POST, "/api/auth/reset-password", Some(&busbar_client(&env)), Some(json!({}))).await;
    assert_eq!(res.status, 403, "{}", res.text());
    let login = peer.login(json!({"password": PASSWORD})).await;
    assert_eq!(login.json()["role"], "master", "{}", login.text());
}

#[tokio::test]
async fn disabling_deleting_or_rotating_the_key_ends_the_session() {
    let env = env();
    let peer = Peer::at(&env, "10.1.0.2");
    let cookie = cookie_of(&peer.login(json!({"email": "A@acme.test", "password": CLIENT_KEY, "mode": "client"})).await);
    let busbar = busbar_client(&env);
    let ends = async |cookie: &str| {
        let res = peer.get("/api/keys", cookie).await;
        assert_eq!(res.status, 401, "{}", res.text());
        assert!(res.headers.get(header::SET_COOKIE).is_some(), "the cookie is dropped");
        assert_eq!(peer.get("/api/auth/status", cookie).await.json()["authenticated"], false);
    };
    for cookie in [&cookie, &busbar] {
        assert_eq!(peer.get("/api/version", cookie).await.status, 200);
    }

    env.repo.set_api_key_status("client-1", false).unwrap();
    ends(&cookie).await;
    ends(&busbar).await;
    env.repo.set_api_key_status("client-1", true).unwrap();
    assert_eq!(peer.get("/api/version", &cookie).await.status, 200);

    env.repo.rotate_api_key_secret("client-1", "sk-rotated", "sk-r").unwrap();
    ends(&cookie).await;

    env.repo.delete_api_key("client-1").unwrap();
    ends(&busbar).await;
}

#[tokio::test]
async fn client_login_answers_like_busbar() {
    let env = env();
    let peer = Peer::at(&env, "10.1.0.3");
    for body in [
        json!({"password": CLIENT_KEY}),
        json!({"email": "a@acme.test", "password": format!("  {CLIENT_KEY}  "), "mode": "client"}),
    ] {
        let res = peer.login(body).await;
        assert_eq!(res.status, 200, "{}", res.text());
        assert_eq!(res.headers[header::CACHE_CONTROL], "no-store");
        assert_eq!(res.json(), json!({"success": true, "role": "client", "clientEmail": "a@acme.test", "mustChangePassword": false}));
    }
    let wrong = peer.login(json!({"email": "b@acme.test", "password": CLIENT_KEY, "mode": "client"})).await;
    assert_eq!(wrong.status, 401);
    assert_eq!(wrong.json()["error"], "Invalid credentials. 4 attempt(s) left before lockout.");
    // Client mode never tries the master password.
    let master = peer.login(json!({"email": "a@acme.test", "password": PASSWORD, "mode": "client"})).await;
    assert_eq!(master.status, 401);
}

#[tokio::test]
async fn the_lockout_is_one_bucket_for_every_mode_and_a_client_cannot_clear_it() {
    let env = env();
    let peer = Peer::at(&env, "10.1.0.4");
    for _ in 0..2 {
        assert_eq!(peer.login(json!({"password": "wrong"})).await.status, 401);
    }
    let signup = peer.login(json!({"mode": "signup", "masterPassword": "wrong", "clientEmail": "x@y.zz"})).await;
    assert_eq!(signup.json()["error"], "Only Master password can create client accounts. 2 attempt(s) left before lockout.");
    assert_eq!(peer.login(json!({"password": CLIENT_KEY})).await.status, 200);
    let fourth = peer.login(json!({"email": "a@acme.test", "password": "sk-guess", "mode": "client"})).await;
    assert_eq!(fourth.json()["remainingBeforeLock"], 1, "a client login cleared the bucket");
    let fifth = peer.login(json!({"password": "wrong"})).await;
    assert_eq!(fifth.status, 429);
    let locked = peer.login(json!({"password": PASSWORD})).await;
    assert_eq!(locked.status, 429);
    assert!(locked.headers.contains_key(header::RETRY_AFTER));
}

#[tokio::test]
async fn signup_needs_the_master_password_and_returns_the_key_once() {
    let env = env();
    let peer = Peer::at(&env, "10.1.0.5");
    let signup = |master: &str, email: &str, name: &str| {
        json!({"mode": "signup", "masterPassword": master, "clientEmail": email, "keyName": name})
    };
    assert_eq!(peer.login(signup("wrong", "n@acme.test", "")).await.status, 401);
    let bad = peer.login(signup(PASSWORD, "not-an-email", "")).await;
    assert_eq!(bad.status, 400);
    assert_eq!(bad.json()["error"], "A valid client email is required.");

    let res = peer.login(signup(PASSWORD, " New@Acme.test ", "")).await;
    assert_eq!(res.status, 200, "{}", res.text());
    let body = res.json();
    assert_eq!(body["role"], "client");
    assert_eq!(body["clientEmail"], "new@acme.test");
    let key = body["apiKey"].as_str().unwrap().to_owned();
    assert!(key.starts_with("sk-"));
    let cookie = cookie_of(&res);
    assert_eq!(peer.get("/api/auth/status", &cookie).await.json()["clientEmail"], "new@acme.test");
    let row = env.repo.get_api_key_by_key(&key).unwrap().expect("key row");
    assert_eq!(row.name.as_deref(), Some("new@acme.test"));
    assert_eq!(peer.login(json!({"email": "new@acme.test", "password": key, "mode": "client"})).await.status, 200);
    // A client cannot use its session to make accounts: that needs the master password again.
    assert_eq!(peer.send(Method::GET, "/api/keys", Some(&cookie), None).await.status, 403);
}

#[tokio::test]
async fn the_default_password_creates_no_account_from_another_host() {
    let env = Env::new();
    let peer = Peer::at(&env, "10.1.0.6");
    let res = peer.login(json!({"mode": "signup", "masterPassword": "123456", "clientEmail": "n@acme.test"})).await;
    assert_eq!(res.status, 403, "{}", res.text());
    assert_eq!(res.json()["mustChangePassword"], true);
}

#[tokio::test]
async fn owner_login_still_works_and_a_password_change_ends_client_sessions() {
    let env = env();
    let peer = Peer::at(&env, "10.1.0.7");
    let owner = peer.login(json!({"password": PASSWORD})).await;
    assert_eq!(owner.json()["role"], "master", "{}", owner.text());
    let owner = cookie_of(&owner);
    assert_eq!(peer.get("/api/keys", &owner).await.status, 200);
    assert_eq!(peer.get("/api/auth/status", &owner).await.json()["role"], "master");

    let client = cookie_of(&peer.login(json!({"password": CLIENT_KEY})).await);
    let change = peer.login(json!({"password": PASSWORD, "newPassword": "another-password"})).await;
    assert_eq!(change.status, 200, "{}", change.text());
    assert_eq!(peer.get("/api/version", &client).await.status, 401);
}

#[tokio::test]
async fn client_pages_redirect_to_the_client_pages() {
    let env = env();
    let peer = Peer::at(&env, "10.1.0.8");
    let cookie = busbar_client(&env);
    for page in ["/dashboard", "/dashboard/endpoint", "/dashboard/profile", "/dashboard/console-log", "/dashboard/providersx"] {
        let res = peer.get(page, &cookie).await;
        assert_eq!(res.status, 302, "{page}");
        assert_eq!(res.headers[header::LOCATION], "/dashboard/providers", "{page}");
    }
    for page in ["/dashboard/providers", "/dashboard/usage", "/dashboard/quota", "/dashboard/token-saver", "/dashboard/playground"] {
        assert_ne!(peer.get(page, &cookie).await.status, 302, "{page}");
    }
}

/// The key of `Env` has no Busbar rule at all. busbar takes such a key for the owner.
#[tokio::test]
async fn an_unrestricted_api_key_is_not_the_owner() {
    let (env, _up) = Env::provider().await;
    env.db
        .with(|c| c.execute("INSERT INTO _meta(key,value) VALUES('backupSchemaVersion','5')", []).db())
        .unwrap();
    env.post("/v1/chat/completions", &common::chat_body("deepseek/deepseek-chat", false)).await.assert_status(200);
    for path in ["/api/providers", "/api/keys", "/api/settings", "/api/usage/stats"] {
        env.req(axum::http::Method::GET, path).api_key(&env.api_key).send().await.assert_status(401);
    }
    for path in ["/usage/stats", "/v1/usage/chart", "/v1/files", "/v1/batches", "/headroom/status"] {
        env.get(path).await.assert_status(403);
    }
}
