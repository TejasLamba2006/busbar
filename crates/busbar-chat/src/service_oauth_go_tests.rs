//! Go `internal/proxy/oauth`: `mirror_apikey_test.go`, `singleflight_test.go` and
//! `singleflight_generation_test.go`. Go's `RunRefresh` is the refresh lock of
//! [`refresh_oauth_connection`] here: concurrent callers of one connection share a single exchange,
//! and each connection locks on its own.

use super::*;
use async_trait::async_trait;
use busbar_auth::token_refresh::{RefreshedToken, TokenRefresher};
use serde_json::json;
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

// ---- mirror_apikey_test.go ----

// go: internal/proxy/oauth/mirror_apikey_test.go::TestSyncMirroredAPIKey
#[test]
fn sync_mirrored_api_key_follows_only_a_mirror() {
    // (name, provider, stored apiKey, previous access token, want)
    for (name, provider, api_key, prev_access, want) in [
        // Login wrote the same token into both fields: rotate the copy.
        ("mirror rotates", "kiro", "old", "old", Some("new")),
        // An independent credential (iflow HMAC key, Kiro api_key) stays.
        ("independent key kept", "iflow", "platform-key", "old", Some("platform-key")),
        // Antigravity rows that already drifted heal on the next refresh.
        ("drifted antigravity heals", "antigravity", "older", "old", Some("new")),
        ("drifted gemini-cli heals", "gemini-cli", "older", "old", Some("new")),
        // No apiKey stored: nothing to add.
        ("empty apiKey untouched", "antigravity", "", "old", None),
    ] {
        let mut existing = serde_json::Map::from_iter([("accessToken".to_owned(), json!(prev_access))]);
        if !api_key.is_empty() {
            existing.insert("apiKey".into(), json!(api_key));
        }
        sync_mirrored_api_key(&mut existing, provider, "new");
        assert_eq!(existing.get("apiKey").and_then(Value::as_str), want, "{name}");
    }
}

// go: internal/proxy/oauth/mirror_apikey_test.go::TestSyncMirroredAPIKey_EmptyNewTokenIsNoop
#[test]
fn an_empty_new_token_leaves_the_api_key() {
    let mut existing = serde_json::Map::from_iter([
        ("apiKey".to_owned(), json!("old")),
        ("accessToken".to_owned(), json!("old")),
    ]);
    sync_mirrored_api_key(&mut existing, "antigravity", "");
    assert_eq!(existing["apiKey"], "old", "an empty refreshed token must not clear apiKey");
}

// ---- singleflight_test.go / singleflight_generation_test.go ----

/// The exchange of a test: waits `delay`, counts the call and answers `outcome(call number)`.
struct Scripted {
    calls: AtomicUsize,
    delay: Duration,
    outcome: Box<dyn Fn(usize) -> Result<RefreshedToken, busbar_core::Error> + Send + Sync>,
}

#[async_trait]
impl TokenRefresher for Scripted {
    async fn refresh(
        &self,
        _provider: &str,
        _connection: &serde_json::Map<String, Value>,
    ) -> Result<RefreshedToken, busbar_core::Error> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        tokio::time::sleep(self.delay).await;
        (self.outcome)(call)
    }
}

fn scripted(
    delay_ms: u64,
    outcome: impl Fn(usize) -> Result<RefreshedToken, busbar_core::Error> + Send + Sync + 'static,
) -> Arc<Scripted> {
    Arc::new(Scripted {
        calls: AtomicUsize::new(0),
        delay: Duration::from_millis(delay_ms),
        outcome: Box::new(outcome),
    })
}

fn fresh(access: &str, lifetime_seconds: i64) -> Result<RefreshedToken, busbar_core::Error> {
    Ok(RefreshedToken {
        access_token: access.to_owned(),
        refresh_token: Some("rt-rotated".into()),
        expires_at: Some(chrono::Utc::now().timestamp() + lifetime_seconds),
        ..Default::default()
    })
}

fn state_with(refresher: Arc<Scripted>) -> (ChatState, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let db = busbar_db::Db::open(dir.path().join("refresh.sqlite")).unwrap();
    busbar_db::schema::ensure_core_schema(&db).unwrap();
    let repo = Arc::new(busbar_db::repo::Repo::new(db.clone()));
    (ChatState::new(db, repo).with_token_refresher(refresher), dir)
}

/// A connection whose access token expires in `expires_in` seconds.
fn add_connection(state: &ChatState, id: &str, expires_in: i64) {
    let expires = (chrono::Utc::now() + chrono::Duration::seconds(expires_in))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let data = serde_json::Map::from_iter([
        ("accessToken".to_owned(), json!("old-token")),
        ("refreshToken".to_owned(), json!("rt")),
        ("expiresAt".to_owned(), json!(expires)),
    ]);
    state
        .repo
        .create_provider_connection(id, "kiro", "oauth", id, Some(1), &data)
        .unwrap();
}

fn stored_access(state: &ChatState, id: &str) -> String {
    let row = state.repo.get_provider_connection_by_id(id).unwrap().unwrap();
    let data: serde_json::Map<String, Value> = serde_json::from_str(&row.data).unwrap();
    data_str(&data, "accessToken").to_owned()
}

fn due() -> RefreshMode {
    RefreshMode::Expired { lead_seconds: 0 }
}

// go: internal/proxy/oauth/singleflight_test.go::TestRunRefresh_CollapsesConcurrentCallers
#[tokio::test]
async fn concurrent_callers_share_one_exchange() {
    let refresher = scripted(30, |_| fresh("fresh-token", 3600));
    let (state, _dir) = state_with(refresher.clone());
    add_connection(&state, "conn-collapse", -60);

    let callers = (0..10).map(|_| refresh_oauth_connection(&state, "conn-collapse", due()));
    for (index, outcome) in futures::future::join_all(callers).await.into_iter().enumerate() {
        let row = outcome.unwrap().expect("the connection row");
        let data: serde_json::Map<String, Value> = serde_json::from_str(&row.data).unwrap();
        assert_eq!(data_str(&data, "accessToken"), "fresh-token", "caller {index}");
    }
    assert_eq!(refresher.calls.load(Ordering::SeqCst), 1, "the refresher must run exactly once");
}

// go: internal/proxy/oauth/singleflight_test.go::TestRunRefresh_FailureKeepsEachCallersCredential
#[tokio::test]
async fn a_failed_exchange_is_shared_and_each_caller_keeps_its_credential() {
    let refresher = scripted(300, |_| Err(busbar_core::Error::Transport("invalid_grant".into())));
    let (state, _dir) = state_with(refresher.clone());
    add_connection(&state, "conn-fail", -60);

    let callers = (0..10).map(|_| refresh_oauth_connection(&state, "conn-fail", due()));
    for (index, outcome) in futures::future::join_all(callers).await.into_iter().enumerate() {
        assert!(outcome.is_err(), "caller {index} got no error, want the refresh failure");
    }
    assert_eq!(refresher.calls.load(Ordering::SeqCst), 1, "the refresher must run exactly once");
    assert_eq!(stored_access(&state, "conn-fail"), "old-token", "a failure leaves the stored credential");
}

// go: internal/proxy/oauth/singleflight_test.go::TestRunRefresh_NoExchangeWhenNotNeeded
#[tokio::test]
async fn no_exchange_when_the_token_is_still_good() {
    let refresher = scripted(0, |_| fresh("unused", 3600));
    let (state, _dir) = state_with(refresher.clone());
    add_connection(&state, "conn-healthy", 7200);

    let row = refresh_oauth_connection(&state, "conn-healthy", due())
        .await
        .unwrap()
        .expect("the connection row");
    let data: serde_json::Map<String, Value> = serde_json::from_str(&row.data).unwrap();
    assert_eq!(data_str(&data, "accessToken"), "old-token", "no token when no refresh is needed");
    assert_eq!(refresher.calls.load(Ordering::SeqCst), 0, "the exchange ran when no refresh was needed");
}

// Two different connections must not serialise against each other: the lock is per connection.
// go: internal/proxy/oauth/singleflight_test.go::TestRunRefresh_DistinctConnectionsDoNotBlock
#[tokio::test]
async fn distinct_connections_do_not_block_each_other() {
    let refresher = scripted(100, |_| fresh("tok", 3600));
    let (state, _dir) = state_with(refresher.clone());
    add_connection(&state, "conn-a", -60);
    add_connection(&state, "conn-b", -60);

    let start = Instant::now();
    let (a, b) = tokio::join!(
        refresh_oauth_connection(&state, "conn-a", due()),
        refresh_oauth_connection(&state, "conn-b", due()),
    );
    a.unwrap();
    b.unwrap();
    assert!(
        start.elapsed() < Duration::from_millis(180),
        "two connections took {:?}, want them to run concurrently",
        start.elapsed()
    );
    assert_eq!(refresher.calls.load(Ordering::SeqCst), 2);
}

// go: internal/proxy/oauth/singleflight_generation_test.go::TestRunRefresh_RefreshesAgainAfterSuccessAndRetriesAfterFailure
#[tokio::test]
async fn refreshes_again_after_success_and_retries_after_failure() {
    // A subsequent expiry triggers a new refresh: each exchange hands out an already-expired token.
    let refresher = scripted(0, |call| fresh(&format!("token-{call}"), -30));
    let (state, _dir) = state_with(refresher.clone());
    add_connection(&state, "conn-reexpire", -60);
    refresh_oauth_connection(&state, "conn-reexpire", due()).await.unwrap();
    assert_eq!(stored_access(&state, "conn-reexpire"), "token-1");
    refresh_oauth_connection(&state, "conn-reexpire", due()).await.unwrap();
    assert_eq!(stored_access(&state, "conn-reexpire"), "token-2");
    assert_eq!(refresher.calls.load(Ordering::SeqCst), 2, "the exchange must run again");

    // A transient failure does not poison future refreshes.
    let refresher = scripted(0, |call| {
        if call == 1 {
            Err(busbar_core::Error::Transport("503 upstream unavailable".into()))
        } else {
            fresh("recovered-token", 3600)
        }
    });
    let (state, _dir) = state_with(refresher.clone());
    add_connection(&state, "conn-transient", -60);
    let error = refresh_oauth_connection(&state, "conn-transient", due()).await.unwrap_err();
    assert!(error.to_string().contains("503 upstream unavailable"), "{error}");
    refresh_oauth_connection(&state, "conn-transient", due()).await.unwrap();
    assert_eq!(stored_access(&state, "conn-transient"), "recovered-token");
    assert_eq!(refresher.calls.load(Ordering::SeqCst), 2);
}

// ---- oauth_lock_test.go: the lazy path hands every caller back its own credential ----

/// Stores `data` as an oauth connection of a provider no built-in refresher claims.
fn add_row(state: &ChatState, id: &str, data: Value) -> ProviderConnection {
    let Value::Object(data) = data else { panic!("connection data is an object") };
    state
        .repo
        .create_provider_connection(id, "oauth-lock-test", "oauth", id, Some(1), &data)
        .unwrap();
    state.repo.get_provider_connection_by_id(id).unwrap().unwrap()
}

fn expired_data() -> Value {
    let expired = (chrono::Utc::now() - chrono::Duration::hours(1))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    json!({
        "accessToken": "stale-token", "refreshToken": "revoked-grant",
        "expiresAt": expired, "projectId": "project-1",
    })
}

fn healthy_data() -> Value {
    let valid = (chrono::Utc::now() + chrono::Duration::hours(1))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    json!({
        "apiKey": "IFLOW-PLATFORM-KEY", "accessToken": "OAUTH-ACCESS-TOKEN",
        "refreshToken": "unused-while-valid", "expiresAt": valid,
    })
}

/// The row as one caller holds it: the stored data with the caller's own `apiKey`.
fn held_by(row: &ProviderConnection, token: &str) -> ProviderConnection {
    let mut data: serde_json::Map<String, Value> = serde_json::from_str(&row.data).unwrap();
    data.insert("apiKey".into(), json!(token));
    ProviderConnection {
        data: serde_json::to_string(&data).unwrap(),
        ..row.clone()
    }
}

// go: internal/handlers/chat/oauth_lock_test.go::TestOAuthRefresh_SingleflightCollapsesConcurrentCalls
#[tokio::test]
async fn ten_concurrent_lazy_refreshes_run_one_exchange() {
    let refresher = scripted(30, |_| fresh("fresh-token", 3600));
    let (state, _dir) = state_with(refresher.clone());
    let row = add_row(&state, "conn-concurrent", expired_data());

    let callers = (0..10).map(|_| refresh_expiring_connection(&state, row.clone()));
    for (index, refreshed) in futures::future::join_all(callers).await.into_iter().enumerate() {
        let data: serde_json::Map<String, Value> = serde_json::from_str(&refreshed.data).unwrap();
        assert_eq!(data_str(&data, "accessToken"), "fresh-token", "caller {index}");
    }
    assert_eq!(refresher.calls.load(Ordering::SeqCst), 1, "the exchange must be collapsed to one");
}

// go: internal/handlers/chat/oauth_lock_test.go::TestOAuthRefresh_UnexpiredTokenKeepsCallerToken
#[tokio::test]
async fn an_unexpired_connection_leaves_the_callers_credential_alone() {
    let refresher = scripted(0, |_| fresh("unused", 3600));
    let (state, _dir) = state_with(refresher.clone());
    let row = add_row(&state, "conn-iflow", healthy_data());

    let served = refresh_expiring_connection(&state, row.clone()).await;
    assert_eq!(
        connection_credential(&served),
        "IFLOW-PLATFORM-KEY",
        "substituting the stored access token signs iflow requests with the wrong secret"
    );
    assert_eq!(served.data, row.data);
    assert_eq!(refresher.calls.load(Ordering::SeqCst), 0);
}

// go: internal/handlers/chat/oauth_lock_test.go::TestOAuthRefresh_SharedFlightKeepsEachCallersToken
#[tokio::test]
async fn concurrent_healthy_callers_each_keep_their_own_token() {
    let (state, _dir) = state_with(scripted(0, |_| fresh("unused", 3600)));
    let row = add_row(&state, "conn-shared", healthy_data());

    let tokens = ["caller-a", "caller-b", "caller-c"];
    let callers = tokens.map(|token| refresh_expiring_connection(&state, held_by(&row, token)));
    for (token, served) in tokens.into_iter().zip(futures::future::join_all(callers).await) {
        assert_eq!(
            connection_credential(&served),
            token,
            "a shared flight must not hand one caller's token to another"
        );
    }
}

// go: internal/handlers/chat/oauth_lock_test.go::TestOAuthRefresh_FailedSharedFlightKeepsEachCallersToken
#[tokio::test]
async fn a_failed_shared_flight_leaves_each_caller_its_own_token() {
    let refresher = scripted(30, |_| {
        Err(busbar_core::Error::Upstream { status: 400, body: "invalid_grant".into() })
    });
    let (state, _dir) = state_with(refresher.clone());
    let row = add_row(&state, "conn-shared-fail", expired_data());

    let tokens = ["caller-a", "caller-b", "caller-c"];
    let callers = tokens.map(|token| refresh_expiring_connection(&state, held_by(&row, token)));
    let served = futures::future::join_all(callers).await;
    assert_eq!(refresher.calls.load(Ordering::SeqCst), 1, "the exchange must be collapsed to one");
    for (token, served) in tokens.into_iter().zip(served) {
        assert_eq!(
            connection_credential(&served),
            token,
            "caller {token} must keep its own token after a failed refresh"
        );
    }
}

// go: internal/handlers/chat/oauth_lock_test.go::TestOAuthRefresh_NilResultIsAnErrorNotAPanic
#[tokio::test]
async fn a_refresher_that_returns_no_token_is_an_error_not_a_panic() {
    let (state, _dir) = state_with(scripted(0, |_| Ok(RefreshedToken::default())));
    let row = add_row(&state, "conn-nil", expired_data());

    refresh_oauth_connection(&state, "conn-nil", due())
        .await
        .expect_err("a refresh that hands back nothing is an error");
    let served = refresh_expiring_connection(&state, row).await;
    assert_eq!(connection_credential(&served), "stale-token", "the caller keeps its own token");
    assert_eq!(stored_access(&state, "conn-nil"), "stale-token");
}

// A client disconnect drops the request's future after the provider has rotated the token.
#[tokio::test]
async fn a_dropped_caller_does_not_lose_the_rotated_token() {
    let refresher = scripted(50, |_| fresh("fresh-token", 3600));
    let (state, _dir) = state_with(refresher.clone());
    add_connection(&state, "conn-dropped", -60);
    let shared = state.clone();
    let caller = tokio::spawn(async move {
        refresh_oauth_connection(&shared, "conn-dropped", due()).await.map(drop)
    });
    while refresher.calls.load(Ordering::SeqCst) == 0 {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    caller.abort();
    // Queues behind the lock, which the abandoned exchange holds until it has saved.
    drop(lock_oauth_connection("conn-dropped").await);
    assert_eq!(stored_access(&state, "conn-dropped"), "fresh-token");
    assert_eq!(refresher.calls.load(Ordering::SeqCst), 1);
}

#[test]
fn the_standard_fallback_keeps_a_rotated_refresh_token() {
    let response = busbar_providers::oauth::OAuthTokenResponse::parse(
        br#"{"access_token":"at","refresh_token":"rt-next","expires_in":3600}"#,
    )
    .unwrap();
    assert_eq!(standard_token(response).refresh_token.as_deref(), Some("rt-next"));
}

#[tokio::test]
async fn a_sign_in_during_the_exchange_is_not_overwritten() {
    let refresher = scripted(50, |_| fresh("fresh-token", 3600));
    let (state, _dir) = state_with(refresher.clone());
    add_connection(&state, "conn-signin", -60);
    let signed_in = serde_json::Map::from_iter([
        ("accessToken".to_owned(), json!("login-token")),
        ("refreshToken".to_owned(), json!("login-rt")),
    ]);
    let (outcome, ()) = tokio::join!(
        refresh_oauth_connection(&state, "conn-signin", due()),
        async {
            while refresher.calls.load(Ordering::SeqCst) == 0 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            state.repo.update_connection_data("conn-signin", &signed_in).unwrap();
        }
    );
    outcome.unwrap();
    assert_eq!(stored_access(&state, "conn-signin"), "login-token");
}
