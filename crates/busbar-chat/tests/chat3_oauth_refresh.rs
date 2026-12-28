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
use busbar_db::repo::Obj;
use serde_json::{Map, Value, json};

/// Rotates to `new-at-<n>` / `new-rt-<n>` on its n-th exchange, or fails when `fail` is set.
struct Counting {
    calls: AtomicUsize,
    fail: bool,
}

impl Counting {
    fn new(fail: bool) -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
            fail,
        })
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl TokenRefresher for Counting {
    async fn refresh(
        &self,
        _provider: &str,
        _connection: &Map<String, Value>,
    ) -> Result<RefreshedToken, busbar_core::Error> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        // Long enough that every queued caller is waiting on the lock when the first one ends.
        tokio::time::sleep(Duration::from_millis(100)).await;
        if self.fail {
            return Err(busbar_core::Error::Unauthorized("invalid_grant".into()));
        }
        Ok(RefreshedToken {
            access_token: format!("new-at-{n}"),
            refresh_token: Some(format!("new-rt-{n}")),
            expires_at: Some(chrono::Utc::now().timestamp() + 3600),
            extra: Map::new(),
        })
    }
}

/// Refresh locks and failure records are process-wide per connection id, so tests that run in
/// parallel must not share one.
fn seed(f: &Fixture, upstream: &Mock, extra: Value) -> String {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let id = format!("conn-oauth-{}", NEXT.fetch_add(1, Ordering::SeqCst));
    let mut data = json!({
        "apiKey": "old-at",
        "accessToken": "old-at",
        "baseUrl": upstream.url,
        "allowPrivateNetworking": true,
    });
    data.as_object_mut()
        .expect("object")
        .extend(extra.as_object().expect("object").clone());
    f.repo
        .create_provider_connection(
            &id,
            "deepseek",
            "oauth",
            "OAuth",
            Some(1),
            &serde_json::from_value::<Obj>(data).expect("connection data"),
        )
        .expect("create connection");
    id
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

#[tokio::test]
async fn no_exchange_unless_refresh_token_and_expiry_say_so() {
    let unexpired = json!({"refreshToken": "rt", "expiresAt": iso_in(chrono::Duration::hours(1))});
    let no_refresh_token = json!({"expiresAt": iso_in(chrono::Duration::hours(-1))});
    let no_expiry = json!({"refreshToken": "rt"});
    for (name, extra) in [
        ("unexpired", unexpired),
        ("no refresh token", no_refresh_token),
        ("no expiry", no_expiry),
    ] {
        let mut f = fixture();
        let upstream = spawn_mock(|_, _| Reply::ok("hi")).await;
        let _ = seed(&f, &upstream, extra);
        let refresher = Counting::new(false);
        f.state = f.state.clone().with_token_refresher(refresher.clone());
        assert_eq!(one_request(&f).await, StatusCode::OK, "{name}");
        assert_eq!(refresher.calls(), 0, "{name}: no exchange expected");
        assert_eq!(bearer(&upstream), ["Bearer old-at"], "{name}");
    }
}

#[tokio::test]
async fn expired_token_is_exchanged_once_and_survives_a_reread() {
    let mut f = fixture();
    let upstream = spawn_mock(|_, _| Reply::ok("hi")).await;
    let id = seed(
        &f,
        &upstream,
        json!({"refreshToken": "old-rt", "expiresAt": iso_in(chrono::Duration::hours(-1))}),
    );
    let refresher = Counting::new(false);
    f.state = f.state.clone().with_token_refresher(refresher.clone());

    assert_eq!(one_request(&f).await, StatusCode::OK);
    assert_eq!(one_request(&f).await, StatusCode::OK);

    assert_eq!(refresher.calls(), 1, "the new expiry must stop the next exchange");
    assert_eq!(bearer(&upstream), ["Bearer new-at-1", "Bearer new-at-1"]);
    let data: Value = serde_json::from_str(&f.connection_data(&id)).expect("data");
    assert_eq!(data["accessToken"], "new-at-1");
    assert_eq!(data["apiKey"], "new-at-1", "a mirrored apiKey follows the rotation");
    assert_eq!(data["refreshToken"], "new-rt-1");
    let expires = chrono::DateTime::parse_from_rfc3339(data["expiresAt"].as_str().expect("expiry"))
        .expect("rfc3339 expiry");
    assert!(expires > chrono::Utc::now() + chrono::Duration::minutes(30));
}

#[tokio::test]
async fn ten_concurrent_requests_cause_one_exchange() {
    let mut f = fixture();
    let upstream = spawn_mock(|_, _| Reply::ok("hi")).await;
    let _ = seed(
        &f,
        &upstream,
        json!({"refreshToken": "old-rt", "expiresAt": iso_in(chrono::Duration::hours(-1))}),
    );
    let refresher = Counting::new(false);
    f.state = f.state.clone().with_token_refresher(refresher.clone());

    let app = f.app();
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..10 {
        let app = app.clone();
        tasks.spawn(async move {
            call(&app, "/chat/completions", &chat("deepseek/deepseek-chat"))
                .await
                .0
        });
    }
    while let Some(status) = tasks.join_next().await {
        assert_eq!(status.expect("task"), StatusCode::OK);
    }

    assert_eq!(refresher.calls(), 1);
    let tokens = bearer(&upstream);
    assert_eq!(tokens.len(), 10);
    assert!(tokens.iter().all(|token| token == "Bearer new-at-1"), "{tokens:?}");
}

#[tokio::test]
async fn failed_lazy_refresh_sends_the_stored_token() {
    let mut f = fixture();
    let upstream = spawn_mock(|_, _| Reply::ok("hi")).await;
    let _ = seed(
        &f,
        &upstream,
        json!({"refreshToken": "old-rt", "expiresAt": iso_in(chrono::Duration::hours(-1))}),
    );
    let refresher = Counting::new(true);
    f.state = f.state.clone().with_token_refresher(refresher.clone());

    assert_eq!(one_request(&f).await, StatusCode::OK);
    assert_eq!(refresher.calls(), 1);
    assert_eq!(bearer(&upstream), ["Bearer old-at"]);
}

#[tokio::test]
async fn upstream_401_forces_one_refresh_and_retries_with_the_new_token() {
    let mut f = fixture();
    let upstream = spawn_mock(|n, _| {
        if n == 1 {
            Reply::json(401, r#"{"error":{"message":"invalid token"}}"#)
        } else {
            Reply::ok("hi")
        }
    })
    .await;
    // Unexpired by its own clock: only the 401 can trigger the exchange.
    let id = seed(
        &f,
        &upstream,
        json!({"refreshToken": "old-rt", "expiresAt": iso_in(chrono::Duration::hours(1))}),
    );
    let refresher = Counting::new(false);
    f.state = f.state.clone().with_token_refresher(refresher.clone());

    assert_eq!(one_request(&f).await, StatusCode::OK);
    assert_eq!(refresher.calls(), 1);
    assert_eq!(bearer(&upstream), ["Bearer old-at", "Bearer new-at-1"]);
    let data: Value = serde_json::from_str(&f.connection_data(&id)).expect("data");
    assert_eq!(data["refreshToken"], "new-rt-1");
}

#[tokio::test]
async fn failed_forced_refresh_leaves_the_401_standing() {
    let mut f = fixture();
    let upstream =
        spawn_mock(|_, _| Reply::json(401, r#"{"error":{"message":"invalid token"}}"#)).await;
    let _ = seed(
        &f,
        &upstream,
        json!({"refreshToken": "old-rt", "expiresAt": iso_in(chrono::Duration::hours(1))}),
    );
    let refresher = Counting::new(true);
    f.state = f.state.clone().with_token_refresher(refresher.clone());

    assert_eq!(one_request(&f).await, StatusCode::UNAUTHORIZED);
    assert_eq!(refresher.calls(), 1);
    assert_eq!(upstream.hits(), 1, "no retry without a new credential");
}
