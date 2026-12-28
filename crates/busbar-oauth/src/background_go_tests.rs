//! Go `internal/proxy/oauth/background_test.go`: which connections the background refresh picks up,
//! and how it behaves against a refresh another caller already finished.

use super::*;
use crate::test_support::test_state;
use async_trait::async_trait;
use busbar_auth::token_refresh::{RefreshedToken, TokenRefresher};
use serde_json::Map;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

fn connection(auth_type: &str, data: &str) -> ProviderConnection {
    serde_json::from_value(json!({
        "id": "c1", "provider": "kiro", "authType": auth_type, "isActive": 1, "data": data,
        "createdAt": "2026-01-01T00:00:00Z", "updatedAt": "2026-01-01T00:00:00Z",
    }))
    .expect("a connection row")
}

fn at(minutes: i64) -> String {
    (Utc::now() + chrono::Duration::minutes(minutes)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

// go: internal/proxy/oauth/background_test.go::TestSelectConnectionsNeedingRefresh
#[test]
fn select_connections_needing_refresh() {
    let now = Utc::now();
    for (name, auth_type, data, want) in [
        (
            "expiring oauth connection is due",
            "oauth",
            json!({"refreshToken": "rt", "expiresAt": at(10)}),
            true,
        ),
        (
            "fresh oauth connection is not due",
            "oauth",
            json!({"refreshToken": "rt", "expiresAt": at(120)}),
            false,
        ),
        (
            "apikey connection is not due",
            "apikey",
            json!({"apiKey": "sk", "expiresAt": at(1)}),
            false,
        ),
        (
            "missing refresh token is not due",
            "oauth",
            json!({"expiresAt": at(1)}),
            false,
        ),
        ("missing expiry is not due", "oauth", json!({"refreshToken": "rt"}), false),
        (
            "parked connection is not retried on every tick",
            "oauth",
            json!({"refreshToken": "rt", "expiresAt": at(1), "oauthLockedUntil": at(20)}),
            false,
        ),
        (
            "expired park lets the connection back in",
            "oauth",
            json!({"refreshToken": "rt", "expiresAt": at(1), "oauthLockedUntil": at(-1)}),
            true,
        ),
        (
            "malformed park is not due-blocking",
            "oauth",
            json!({"refreshToken": "rt", "expiresAt": at(1), "oauthLockedUntil": "soon"}),
            true,
        ),
    ] {
        let row = connection(auth_type, &data.to_string());
        assert_eq!(refresh_candidate(&row, now), want, "{name}");
    }
}

/// A refresher that rejects every exchange as a dead grant and counts how often it was asked.
struct Rejecting(AtomicUsize);

#[async_trait]
impl TokenRefresher for Rejecting {
    async fn refresh(
        &self,
        _provider: &str,
        _connection: &Map<String, Value>,
    ) -> Result<RefreshedToken, busbar_core::Error> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Err(busbar_core::Error::Upstream {
            status: 401,
            body: "invalid_grant".into(),
        })
    }
}

fn state_with(refresher: Arc<Rejecting>) -> (ApiState, tempfile::TempDir) {
    let (mut state, dir) = test_state();
    state.chat = busbar_chat::ChatState::new(state.db.clone(), state.repo.clone()).with_token_refresher(refresher);
    (state, dir)
}

fn payload(access: &str, refresh: &str, expires_in_minutes: i64) -> Map<String, Value> {
    Map::from_iter([
        ("accessToken".into(), json!(access)),
        ("refreshToken".into(), json!(refresh)),
        ("expiresAt".into(), json!(at(expires_in_minutes))),
    ])
}

fn parked(state: &ApiState, id: &str) -> bool {
    let data = state.repo.get_provider_connection_by_id(id).unwrap().unwrap().data;
    let data: Map<String, Value> = serde_json::from_str(&data).unwrap();
    data.get("oauthLockedUntil").is_some_and(|until| !until.is_null())
        || data.get("testStatus").and_then(Value::as_str) == Some("reauth_required")
}

// go: internal/proxy/oauth/background_test.go::TestRefreshBackgroundConnection_SkipsAlreadyRefreshedRow
#[tokio::test]
async fn background_refresh_skips_an_already_refreshed_row() {
    let refresher = Arc::new(Rejecting(AtomicUsize::new(0)));
    let (state, _dir) = state_with(refresher.clone());
    let id = "conn-bg-skip";
    let fresh = payload("fresh-at", "fresh-rt", 120);
    state
        .repo
        .create_provider_connection(id, "bg-lock-skip-test", "oauth", "Fresh", Some(1), &fresh)
        .unwrap();

    // The tick selected the row while it was still expiring; another caller refreshed it since.
    let mut stale = state.repo.get_provider_connection_by_id(id).unwrap().unwrap();
    stale.data = serde_json::to_string(&payload("stale-at", "stale-rt", 1)).unwrap();
    refresh_connection(&state, &stale).await.unwrap();

    assert_eq!(refresher.0.load(Ordering::SeqCst), 0, "the refresher ran on an already-fresh row");
    assert!(!parked(&state, id), "a healthy refreshed connection was wrongly parked for OAuth failure");
}

// go: internal/proxy/oauth/background_test.go::TestRefreshBackgroundConnection_SerializesWithRefreshLock
#[tokio::test]
async fn background_refresh_serializes_with_the_refresh_lock() {
    let refresher = Arc::new(Rejecting(AtomicUsize::new(0)));
    let (state, _dir) = state_with(refresher.clone());
    let state = Arc::new(state);
    let id = "conn-bg-race";
    state
        .repo
        .create_provider_connection(id, "bg-lock-race-test", "oauth", "Race", Some(1), &payload("initial-at", "initial-rt", 5))
        .unwrap();
    let due = state.repo.get_provider_connection_by_id(id).unwrap().unwrap();

    // Another caller (a chat request) holds the connection's refresh lock and rotates the grant.
    let guard = busbar_chat::service::lock_oauth_connection(id).await;
    let background = tokio::spawn({
        let state = state.clone();
        async move { refresh_connection(&state, &due).await }
    });
    // Keep the lock held long enough for an unlocked caller to reach the refresher.
    tokio::time::sleep(Duration::from_millis(40)).await;
    state
        .repo
        .update_connection_data(id, &payload("chat-at", "chat-rt", 120))
        .unwrap();
    drop(guard);
    background.await.unwrap().unwrap();

    assert_eq!(
        refresher.0.load(Ordering::SeqCst),
        0,
        "background refresh ran despite a concurrent lock owner refreshing the row"
    );
    assert!(!parked(&state, id), "connection wrongly parked after the lock owner rotated the grant");
    let stored = state.repo.get_provider_connection_by_id(id).unwrap().unwrap().data;
    assert!(stored.contains("chat-rt"), "the concurrent rotated refresh token was not preserved");
}
