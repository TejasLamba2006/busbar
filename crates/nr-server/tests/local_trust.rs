//! Security review findings 1-3, 5, 6, 8, 9, 15: a loopback peer alone proves nothing, the
//! password has one set of rules, and a foreign website cannot write.
#[path = "it/common.rs"]
mod common;

use axum::{body::Body, extract::ConnectInfo, http::{Method, Request}};
use common::{Env, Res};
use nr_db::SqlExt;
use serde_json::{Value, json};
use std::net::SocketAddr;

/// A browser on this machine.
const LOCAL: &[(&str, &str)] = &[("host", "localhost:20128"), ("origin", "http://localhost:20128")];
/// The same loopback peer as the built-in tunnel, a proxy that says so, and one that only keeps
/// the public `Host`.
const RELAYED: [&[(&str, &str)]; 3] = [
    &[("host", "abc.trycloudflare.com"), ("x-forwarded-for", "203.0.113.9"), ("cf-connecting-ip", "203.0.113.9")],
    &[("host", "127.0.0.1:20128"), ("x-forwarded-for", "203.0.113.9")],
    &[("host", "gw.example.com")],
];
const WIPE: &str = r#"{"scope":{"sections":["settings"]},"settings":{"requireLogin":false},"modelAliases":{},"customModels":[],"mitmAlias":{},"pricing":{}}"#;

/// `peer` picks the lockout bucket, so tests do not lock each other out.
async fn send(env: &Env, method: Method, path: &str, peer: &str, headers: &[(&str, &str)], body: &str) -> Res {
    let mut builder = Request::builder().method(method).uri(path).header("content-type", "application/json");
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let mut request = builder.body(Body::from(body.to_owned())).expect("request");
    request.extensions_mut().insert(ConnectInfo(format!("{peer}:40000").parse::<SocketAddr>().expect("peer")));
    env.send(request).await
}

async fn post(env: &Env, path: &str, peer: &str, headers: &[(&str, &str)], body: &str) -> Res {
    send(env, Method::POST, path, peer, headers, body).await
}

fn with<'a>(base: &[(&'a str, &'a str)], extra: &[(&'a str, &'a str)]) -> Vec<(&'a str, &'a str)> {
    base.iter().chain(extra).copied().collect()
}

fn cli_token(env: &Env) -> String {
    nr_auth::cli_token_for_data_dir(env.dir.path()).expect("cli token")
}

fn set(env: &Env, settings: Value) {
    env.repo.update_settings_raw(settings.as_object().expect("object")).expect("settings");
}

fn setting(env: &Env, name: &str) -> Value {
    env.repo.get_settings_raw().expect("settings").get(name).cloned().unwrap_or_default()
}

fn set_password(env: &Env, password: &str) {
    set(env, json!({"password": bcrypt::hash(password, 4).expect("hash")}));
}

async fn login(env: &Env, peer: &str, headers: &[(&str, &str)], body: Value) -> Res {
    post(env, "/api/auth/login", peer, headers, &body.to_string()).await
}

async fn session(env: &Env, password: &str) -> String {
    let res = login(env, "127.0.0.9", LOCAL, json!({"password": password})).await;
    res.assert_status(200);
    res.headers["set-cookie"].to_str().expect("cookie").split(';').next().expect("pair").to_owned()
}

#[tokio::test]
async fn relayed_callers_cannot_import_the_database_without_proof() {
    let env = Env::new();
    set_password(&env, "owner-password");
    for headers in RELAYED {
        let headers = with(headers, &[("x-9r-password", "x")]);
        let res = post(&env, "/api/settings/database", "127.0.0.2", &headers, WIPE).await;
        assert!(matches!(res.status, 401 | 403), "{headers:?}: {}", res.status);
    }
    // A plain loopback caller proves nothing either.
    let res = post(&env, "/api/settings/database", "127.0.0.2", &[("x-9r-password", "x")], WIPE).await;
    res.assert_status(401);
    assert_ne!(setting(&env, "requireLogin"), json!(false));

    let cookie = session(&env, "owner-password").await;
    for proof in [("cookie", cookie.as_str()), (nr_auth::CLI_TOKEN_HEADER, cli_token(&env).as_str()), ("x-9r-password", "owner-password")] {
        let res = post(&env, "/api/settings/database", "127.0.0.3", &with(LOCAL, &[proof]), r#"{"scope":{"sections":["combos"]},"combos":[]}"#).await;
        res.assert_status(200);
    }
}

#[tokio::test]
async fn password_reset_needs_the_cli_token_or_the_local_owner() {
    let env = Env::new();
    set_password(&env, "owner-password");
    let reset = r#"{"confirm":true}"#;
    post(&env, "/api/auth/reset-password", "127.0.0.4", &[], reset).await.assert_status(403);
    post(&env, "/api/auth/reset-password", "127.0.0.5", LOCAL, reset).await.assert_status(403);
    let cookie = session(&env, "owner-password").await;
    let tunnelled = with(RELAYED[0], &[("cookie", &cookie)]);
    post(&env, "/api/auth/reset-password", "127.0.0.6", &tunnelled, reset).await.assert_status(403);
    assert_ne!(setting(&env, "password"), json!(""));

    post(&env, "/api/auth/reset-password", "127.0.0.7", &with(LOCAL, &[("cookie", &cookie)]), reset).await.assert_status(200);
    assert_eq!(setting(&env, "password"), json!(""));
    set_password(&env, "owner-password");
    let token = cli_token(&env);
    post(&env, "/api/auth/reset-password", "127.0.0.8", &[(nr_auth::CLI_TOKEN_HEADER, &token)], reset).await.assert_status(200);
}

#[tokio::test]
async fn first_setup_is_for_this_machine_or_the_cli() {
    let body = r#"{"password":"first-run-password"}"#;
    let env = Env::new();
    for headers in RELAYED {
        post(&env, "/api/setup", "127.0.0.1", headers, body).await.assert_status(403);
    }
    post(&env, "/api/setup", "192.0.2.4", &[], body).await.assert_status(403);
    let status = send(&env, Method::GET, "/api/setup", "127.0.0.1", RELAYED[0], "").await;
    assert_eq!(status.json()["requestIsLocal"], false);
    post(&env, "/api/setup", "127.0.0.1", LOCAL, body).await.assert_status(200);

    let env = Env::new();
    let token = cli_token(&env);
    post(&env, "/api/setup", "192.0.2.4", &[(nr_auth::CLI_TOKEN_HEADER, &token)], body).await.assert_status(200);
}

#[tokio::test]
async fn password_header_follows_the_login_rules() {
    let env = Env::new();
    let export = |peer: &'static str, headers: Vec<(&'static str, &'static str)>| {
        let env = &env;
        async move { send(env, Method::GET, "/api/settings/database", peer, &headers, "").await }
    };
    // The public default: from this machine only.
    let default = [("x-9r-password", "123456")];
    for headers in RELAYED {
        assert_eq!(export("127.0.1.1", with(headers, &default)).await.status, 403, "{headers:?}");
    }
    export("192.0.2.5", default.to_vec()).await.assert_status(403);
    export("127.0.1.2", with(LOCAL, &default)).await.assert_status(200);

    // Guesses lock the bucket that login uses.
    set_password(&env, "owner-password");
    let wrong = vec![("x-9r-password", "wrong")];
    for _ in 0..4 {
        export("127.0.1.3", wrong.clone()).await.assert_status(401);
    }
    export("127.0.1.3", wrong.clone()).await.assert_status(429);
    export("127.0.1.3", vec![("x-9r-password", "owner-password")]).await.assert_status(429);
    login(&env, "127.0.1.3", LOCAL, json!({"password":"owner-password"})).await.assert_status(429);
    export("127.0.1.4", vec![("x-9r-password", "owner-password")]).await.assert_status(200);

    set(&env, json!({"authMode":"sso","oidcIssuerUrl":"https://idp.example","oidcClientId":"c","oidcClientSecret":"s"}));
    export("127.0.1.5", vec![("x-9r-password", "owner-password")]).await.assert_status(403);
    set(&env, json!({"authMode":"password"}));
    env.repo.set_kv("totp", "config", r#"{"enabled":true,"secret":"GEZDGNBVGY3TQOJQ","pendingSecret":"","backupHashes":[]}"#).expect("totp");
    export("127.0.1.6", vec![("x-9r-password", "owner-password")]).await.assert_status(401);
}

#[tokio::test]
async fn login_switched_off_does_not_open_the_export() {
    let env = Env::new();
    set_password(&env, "owner-password");
    set(&env, json!({"requireLogin": false}));
    send(&env, Method::GET, "/api/settings/database", "127.0.1.7", &[("x-9r-password", "x")], "").await.assert_status(401);
}

#[tokio::test]
async fn a_new_password_does_not_claim_an_install_from_outside() {
    let env = Env::new();
    let claim = json!({"password":"123456","newPassword":"attacker-pass"});
    for headers in RELAYED {
        login(&env, "127.0.0.1", headers, claim.clone()).await.assert_status(403);
    }
    login(&env, "192.0.2.6", &[], claim.clone()).await.assert_status(403);
    assert_eq!(setting(&env, "password"), Value::Null);
    login(&env, "127.0.2.1", LOCAL, claim).await.assert_status(200);
}

/// How many of `n` simultaneous logins had a credential counted against the bucket. Statuses
/// cannot tell: every failure after the lock answers 429 whether or not it was looked at.
async fn guesses(env: &Env, peer: &str, n: usize, body: impl Fn(usize) -> Value) -> usize {
    futures::future::join_all((0..n).map(|i| login(env, peer, LOCAL, body(i)))).await;
    nr_auth::list_login_lockouts(std::time::SystemTime::now())
        .into_iter()
        .find(|entry| entry.ip == peer)
        .map_or(0, |entry| entry.lock_level * 5 + usize::from(entry.fails))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn parallel_logins_get_no_more_than_five_guesses() {
    let env = Env::new();
    set_password(&env, "owner-password");
    let password = guesses(&env, "127.0.3.1", 40, |i| json!({"password": format!("guess-{i}")})).await;
    let client = guesses(&env, "127.0.3.2", 40, |i| json!({"mode":"client","email":"a@b.example","password": format!("sk-guess-{i}")})).await;
    let signup = guesses(&env, "127.0.3.3", 40, |i| json!({"mode":"signup","password":"","masterPassword": format!("guess-{i}"),"clientEmail":"a@b.example"})).await;
    env.repo.set_kv("totp", "config", r#"{"enabled":true,"secret":"GEZDGNBVGY3TQOJQ","pendingSecret":"","backupHashes":[]}"#).expect("totp");
    let totp = guesses(&env, "127.0.3.4", 40, |i| json!({"password":"owner-password","totpCode": format!("{i:06}")})).await;
    for (kind, got) in [("password", password), ("client", client), ("signup", signup), ("totp", totp)] {
        assert!((1..=5).contains(&got), "{kind}: {got} attempts were verified");
    }
}

#[tokio::test]
async fn a_failed_busbar_check_does_not_make_a_key_the_owner() {
    let env = Env::new();
    env.get("/api/keys").await.assert_status(200);
    env.db.with(|conn| conn.execute_batch("DROP TABLE _meta").db()).expect("drop _meta");
    env.get("/api/keys").await.assert_status(401);
    let operator = env.get("/mcp").await;
    operator.assert_status(403);
}

#[tokio::test]
async fn a_busbar_database_stays_busbar_under_another_name() {
    let env = Env::with_config(|config| config.busbar = true);
    let stamp = |env: &Env| {
        env.db
            .with(|conn| conn.query_row("SELECT value FROM _meta WHERE key='backupSchemaVersion'", [], |row| row.get::<_, String>(0)).db())
    };
    assert_eq!(stamp(&env).expect("stamped"), "0");
    let res = env.get("/api/keys").await;
    res.assert_status(401);
    // An existing Node stamp stays.
    env.db.with(|conn| conn.execute("UPDATE _meta SET value='5' WHERE key='backupSchemaVersion'", []).db().map(|_| ())).expect("set");
    env.repo.stamp_busbar().expect("stamp again");
    assert_eq!(stamp(&env).expect("stamped"), "5");
}

#[tokio::test]
async fn a_foreign_website_cannot_write_with_login_off() {
    let env = Env::new();
    set(&env, json!({"requireLogin": false}));
    let key = |name: &str| format!(r#"{{"name":"{name}"}}"#);
    let count = || env.repo.get_api_keys().expect("keys").len();
    let before = count();
    for headers in [
        &[("host", "127.0.0.1:20128"), ("origin", "https://evil.example"), ("sec-fetch-site", "cross-site")][..],
        &[("host", "127.0.0.1:20128"), ("origin", "https://evil.example")],
        &[("host", "localhost:20128"), ("origin", "http://localhost:3000"), ("sec-fetch-site", "same-site")],
        &[("host", "127.0.0.1:20128"), ("origin", "null")],
    ] {
        let res = post(&env, "/api/keys", "127.0.0.1", headers, &key("planted")).await;
        assert_eq!(res.status, 403, "{headers:?}");
        for path in ["/api/setup", "/api/auth/login", "/api/auth/reset-password", "/admin/health/reset"] {
            assert_eq!(post(&env, path, "127.0.0.1", headers, "{}").await.status, 403, "{path} {headers:?}");
        }
    }
    assert_eq!(count(), before);

    let token = cli_token(&env);
    for (name, headers) in [
        ("api-client", vec![("host", "127.0.0.1:20128")]),
        ("app-window", with(LOCAL, &[("sec-fetch-site", "same-origin")])),
        ("dev-proxy", vec![("host", "localhost:20130"), ("origin", "http://localhost:5173"), ("sec-fetch-site", "same-origin")]),
        ("tls-proxy", vec![("host", "gw.example.com"), ("origin", "https://gw.example.com"), ("x-forwarded-proto", "https")]),
        ("cli", vec![("origin", "https://elsewhere.example"), (nr_auth::CLI_TOKEN_HEADER, token.as_str())]),
    ] {
        let res = post(&env, "/api/keys", "127.0.0.1", &headers, &key(name)).await;
        assert!(res.status < 300, "{name}: {} {}", res.status, String::from_utf8_lossy(&res.body));
    }

    // The OAuth popup on 127.0.0.1 hands its result to the dashboard on localhost.
    set(&env, json!({"requireLogin": true}));
    let popup = [("host", "localhost:20128"), ("origin", "http://127.0.0.1:20128"), ("sec-fetch-site", "cross-site")];
    let res = post(&env, "/api/oauth/relay", "127.0.0.1", &popup, r#"{"state":"s","code":"c"}"#).await;
    assert!(res.status < 300, "relay popup: {}", res.status);
    post(&env, "/api/oauth/relay", "127.0.0.1", RELAYED[0], r#"{"state":"s","code":"c"}"#).await.assert_status(401);
}
