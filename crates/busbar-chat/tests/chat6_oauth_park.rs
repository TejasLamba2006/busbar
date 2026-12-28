//! Go `parkRejectedOAuthAccount` / `clearOAuthAccountPark` and the cross-process refresh wait,
//! driven through `/chat/completions`.

mod common;

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

use async_trait::async_trait;
use axum::http::StatusCode;
use common::{Fixture, Mock, Reply, call, chat, fixture, iso_in, spawn_mock};
use busbar_auth::token_refresh::{RefreshedToken, TokenRefresher};
use busbar_core::Error;
use busbar_db::repo::Obj;
use serde_json::{Map, Value, json};

type Script = Box<dyn Fn(usize) -> Result<RefreshedToken, Error> + Send + Sync>;
type ErrorCase = (&'static str, fn() -> Error);

/// Answers the n-th exchange (1-based) from a script.
struct Scripted {
    calls: AtomicUsize,
    script: Script,
}

impl Scripted {
    fn new(script: impl Fn(usize) -> Result<RefreshedToken, Error> + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
            script: Box::new(script),
        })
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl TokenRefresher for Scripted {
    async fn refresh(
        &self,
        _provider: &str,
        _connection: &Map<String, Value>,
    ) -> Result<RefreshedToken, Error> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        (self.script)(n)
    }
}

/// Refresh locks and failure records are process-wide per connection id and these tests share
/// ids, so they run one at a time.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn fresh_token(n: usize) -> RefreshedToken {
    RefreshedToken {
        access_token: format!("new-at-{n}"),
        refresh_token: Some(format!("new-rt-{n}")),
        expires_at: Some(chrono::Utc::now().timestamp() + 3600),
        extra: Map::new(),
    }
}

fn seed(f: &Fixture, upstream: &Mock, id: &str, priority: i64, token: &str, extra: Value) {
    let mut data = json!({
        "apiKey": token,
        "accessToken": token,
        "baseUrl": upstream.url,
        "allowPrivateNetworking": true,
    });
    data.as_object_mut()
        .expect("object")
        .extend(extra.as_object().expect("object").clone());
    f.repo
        .create_provider_connection(
            id,
            "deepseek",
            "oauth",
            id,
            Some(priority),
            &serde_json::from_value::<Obj>(data).expect("connection data"),
        )
        .expect("create connection");
}

fn bearer(upstream: &Mock) -> Vec<String> {
    upstream
        .headers
        .lock()
        .iter()
        .map(|headers| headers.get("authorization").cloned().unwrap_or_default())
        .collect()
}

async fn one_request(f: &Fixture) -> StatusCode {
    call(&f.app(), "/chat/completions", &chat("deepseek/deepseek-chat"))
        .await
        .0
}

fn row(f: &Fixture, id: &str) -> Value {
    serde_json::from_str(&f.connection_data(id)).expect("connection data")
}

fn expired() -> String {
    iso_in(chrono::Duration::hours(-1))
}

#[tokio::test]
async fn a_rejected_grant_parks_the_account_and_the_next_request_skips_it() {
    let _serial = SERIAL.lock().await;
    let dead: [ErrorCase; 3] = [
        ("401 from the token endpoint", || Error::Upstream {
            status: 401,
            body: String::new(),
        }),
        ("400 invalid_grant", || Error::Upstream {
            status: 400,
            body: r#"{"error":"invalid_grant"}"#.into(),
        }),
        ("re-login required", || Error::Unauthorized("re-login required".into())),
    ];
    for (name, error) in dead {
        let mut f = fixture();
        let upstream = spawn_mock(|_, _| Reply::ok("hi")).await;
        seed(&f, &upstream, "conn-a", 1, "at-a", json!({"refreshToken": "rt-a", "expiresAt": expired()}));
        seed(&f, &upstream, "conn-b", 2, "at-b", json!({}));
        let refresher = Scripted::new(move |_| Err(error()));
        f.state = f.state.clone().with_token_refresher(refresher.clone());

        assert_eq!(one_request(&f).await, StatusCode::OK, "{name}");
        let parked = row(&f, "conn-a");
        assert_eq!(parked["testStatus"], "reauth_required", "{name}");
        assert_eq!(parked["oauthFailureCount"], 1, "{name}");
        let until = chrono::DateTime::parse_from_rfc3339(parked["oauthLockedUntil"].as_str().expect("park"))
            .expect("rfc3339");
        assert!(until > chrono::Utc::now() + chrono::Duration::minutes(4), "{name}: 5 minute park");

        assert_eq!(one_request(&f).await, StatusCode::OK, "{name}");
        assert_eq!(bearer(&upstream), ["Bearer at-a", "Bearer at-b"], "{name}");
        assert_eq!(refresher.calls(), 1, "{name}: no second refresh against a dead grant");
    }
}

#[tokio::test]
async fn a_refresh_that_proves_nothing_about_the_grant_parks_nothing() {
    let _serial = SERIAL.lock().await;
    let transient: [ErrorCase; 3] = [
        ("503 from the token endpoint", || Error::Upstream {
            status: 503,
            body: "busy".into(),
        }),
        ("400 invalid_scope", || Error::Upstream {
            status: 400,
            body: r#"{"error":"invalid_scope"}"#.into(),
        }),
        ("transport", || Error::Transport("reset".into())),
    ];
    for (name, error) in transient {
        let mut f = fixture();
        let upstream = spawn_mock(|_, _| Reply::ok("hi")).await;
        seed(&f, &upstream, "conn-a", 1, "at-a", json!({"refreshToken": "rt-a", "expiresAt": expired()}));
        let refresher = Scripted::new(move |_| Err(error()));
        f.state = f.state.clone().with_token_refresher(refresher.clone());

        assert_eq!(one_request(&f).await, StatusCode::OK, "{name}");
        assert_eq!(one_request(&f).await, StatusCode::OK, "{name}");
        assert_eq!(bearer(&upstream), ["Bearer at-a", "Bearer at-a"], "{name}");
        assert_eq!(refresher.calls(), 2, "{name}: tried again");
        let data = row(&f, "conn-a");
        assert!(data.get("oauthLockedUntil").is_none_or(Value::is_null), "{name}");
        assert!(data.get("testStatus").is_none_or(Value::is_null), "{name}");
    }
}

#[tokio::test]
async fn a_refreshed_account_leaves_the_park() {
    let _serial = SERIAL.lock().await;
    let mut f = fixture();
    let upstream = spawn_mock(|_, _| Reply::ok("hi")).await;
    // The park has run out: the account is a normal candidate again, and its token needs a refresh.
    seed(
        &f,
        &upstream,
        "conn-a",
        1,
        "at-a",
        json!({
            "refreshToken": "rt-a", "expiresAt": expired(),
            "oauthLockedUntil": iso_in(chrono::Duration::minutes(-1)),
            "oauthFailureCount": 3, "testStatus": "reauth_required",
        }),
    );
    let refresher = Scripted::new(|n| Ok(fresh_token(n)));
    f.state = f.state.clone().with_token_refresher(refresher.clone());

    assert_eq!(one_request(&f).await, StatusCode::OK);
    assert_eq!(bearer(&upstream), ["Bearer new-at-1"]);
    let data = row(&f, "conn-a");
    assert!(data["oauthLockedUntil"].is_null(), "{data}");
    assert_eq!(data["oauthFailureCount"], 0);
    assert!(data["testStatus"].is_null(), "{data}");
    assert_eq!(data["refreshToken"], "new-rt-1");
}

#[tokio::test]
async fn a_parked_account_is_never_force_refreshed() {
    let _serial = SERIAL.lock().await;
    let mut f = fixture();
    let upstream = spawn_mock(|_, _| Reply::json(401, r#"{"error":{"message":"invalid token"}}"#)).await;
    seed(
        &f,
        &upstream,
        "conn-a",
        1,
        "at-a",
        json!({
            "refreshToken": "rt-a", "expiresAt": iso_in(chrono::Duration::hours(1)),
            "oauthLockedUntil": iso_in(chrono::Duration::minutes(-1)), "testStatus": "reauth_required",
        }),
    );
    let refresher = Scripted::new(|n| Ok(fresh_token(n)));
    f.state = f.state.clone().with_token_refresher(refresher.clone());

    assert_eq!(one_request(&f).await, StatusCode::UNAUTHORIZED);
    assert_eq!(refresher.calls(), 0, "the single-use token was already refused");
    assert_eq!(upstream.hits(), 1);
}

#[tokio::test]
async fn a_refresh_another_process_holds_is_waited_out_not_sent_stale() {
    let _serial = SERIAL.lock().await;
    let mut f = fixture();
    let upstream = spawn_mock(|_, _| Reply::ok("hi")).await;
    seed(&f, &upstream, "conn-a", 1, "old-at", json!({"refreshToken": "old-rt", "expiresAt": expired()}));
    // The lease holder never lets this process exchange the stale refresh token.
    let refresher = Scripted::new(|_| Err(Error::Conflict("OAuth refresh already in progress".into())));
    f.state = f.state.clone().with_token_refresher(refresher.clone());

    let repo = f.repo.clone();
    let other_process = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(400)).await;
        // The expiry goes last: it is what makes the row read as fresh.
        for (key, value) in [
            ("accessToken", json!("other-at")),
            ("apiKey", json!("other-at")),
            ("refreshToken", json!("other-rt")),
            ("expiresAt", json!(iso_in(chrono::Duration::hours(1)))),
        ] {
            repo.set_connection_data_field("conn-a", key, value).expect("write");
        }
    });

    assert_eq!(one_request(&f).await, StatusCode::OK);
    other_process.await.expect("writer");
    assert_eq!(bearer(&upstream), ["Bearer other-at"]);
    assert!(refresher.calls() >= 2, "retried the lease while waiting: {}", refresher.calls());
}

#[tokio::test]
async fn a_lease_released_without_a_write_is_taken_over() {
    let _serial = SERIAL.lock().await;
    let mut f = fixture();
    let upstream = spawn_mock(|_, _| Reply::ok("hi")).await;
    seed(&f, &upstream, "conn-a", 1, "old-at", json!({"refreshToken": "old-rt", "expiresAt": expired()}));
    let refresher = Scripted::new(|n| {
        if n < 3 {
            Err(Error::Conflict("OAuth refresh already in progress".into()))
        } else {
            Ok(fresh_token(n))
        }
    });
    f.state = f.state.clone().with_token_refresher(refresher.clone());

    assert_eq!(one_request(&f).await, StatusCode::OK);
    assert_eq!(bearer(&upstream), ["Bearer new-at-3"]);
    assert_eq!(refresher.calls(), 3);
}

/// Kiro answers a dead access token with a 403 that names the token, not with a 401.
#[tokio::test]
async fn a_403_that_names_the_token_is_refreshed_like_a_401() {
    let _serial = SERIAL.lock().await;
    for (refusal, refreshed) in [
        (r#"{"message":"The bearer token included in the request is invalid."}"#, true),
        (r#"{"message":"Your account is not entitled to this model"}"#, false),
    ] {
        let upstream = spawn_mock(move |hit, _| {
            if hit == 1 { Reply::json(403, refusal) } else { Reply::ok("back") }
        })
        .await;
        let mut f = fixture();
        let refresher = Scripted::new(|n| Ok(fresh_token(n)));
        f.state = f.state.clone().with_token_refresher(refresher.clone());
        seed(&f, &upstream, "conn-403", 1, "dead-at", json!({"refreshToken": "rt",
            "expiresAt": iso_in(chrono::Duration::hours(1))}));
        let status = one_request(&f).await;
        assert_eq!(status == StatusCode::OK, refreshed, "{refusal}: {status}");
        assert_eq!(refresher.calls(), usize::from(refreshed), "{refusal}");
    }
}
