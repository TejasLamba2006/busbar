use std::time::Duration;

use chrono::Utc;
use busbar_core::Error;
use serde_json::{Value, json};

use super::*;
use crate::usage::{
    live::{
        Endpoints, UsageResult,
        testutil::{Mock, Reply, serve},
    },
    test_support::{
        StubRefresher, has_quota_row, read_usage, runtime, seed, state_with, stored, token,
    },
};

fn expired(hours: i64) -> String {
    (Utc::now() - chrono::Duration::hours(hours))
        .format("%Y-%m-%dT%H:%M:%SZ")
        .to_string()
}

fn raw(value: Value) -> Map<String, Value> {
    value.as_object().cloned().unwrap()
}

fn ollama_endpoints(mock: &Mock) -> Endpoints {
    Endpoints {
        ollama: crate::usage::live::ollama_urls(&mock.url),
        ..Default::default()
    }
}

const SESSION: &str = r#"{"limits":{"session":{"usage":0.1}}}"#;

// go: internal/handlers/dashboard/usage_credentials_test.go::TestUsageCredentialsNeedsRefresh
#[test]
fn needs_refresh_table() {
    for (name, value, want) in [
        (
            "expiry long past counts as expired",
            json!({"expiresAt": expired(2)}),
            true,
        ),
        (
            "unparseable expiry is not treated as expired",
            json!({"expiresAt": "2026-10-02 07:12:32 +0000 UTC"}),
            false,
        ),
        (
            "fractional-second expiry in the past counts as expired",
            json!({"expiresAt": "2026-10-01T00:00:00.000Z"}),
            true,
        ),
        ("absent expiry is not treated as expired", json!({}), false),
    ] {
        assert_eq!(
            Credentials::new("kiro", raw(value)).needs_refresh(),
            want,
            "{name}"
        );
    }
}

// go: internal/handlers/dashboard/usage_credentials_test.go::TestUsageCredentialsAccessTokenFallsBackToAPIKey
#[test]
fn access_token_falls_back_to_api_key() {
    let creds = Credentials::new("", raw(json!({"apiKey": "kc-key"})));
    assert_eq!(creds.access_token(), "kc-key");
}

// go: internal/handlers/dashboard/usage_credentials_test.go::TestIsAuthExpiredUsageMessage
#[test]
fn auth_expired_message_table() {
    for (message, want) in [
        (
            "Kiro quota API authentication expired. Chat may still work.",
            true,
        ),
        // Upstream matches on wording only and its IDC-session message contains none of it.
        (
            "Kiro quota API is unavailable for the current AWS IAM Identity Center session.",
            false,
        ),
        ("Unable to fetch Kiro usage right now. (q-get:503)", false),
        ("", false),
    ] {
        assert_eq!(is_auth_expired_message(message), want, "{message}");
    }
    let live = UsageResult {
        plan: "Kiro".into(),
        ..UsageResult::default()
    };
    assert!(!is_auth_expired_message(&live.message));
}

// go: internal/handlers/dashboard/usage_credentials_test.go::TestIsUsageRefreshable
#[test]
fn is_usage_refreshable_table() {
    assert!(is_usage_refreshable(
        "oauth",
        &raw(json!({"refreshToken": "rt"}))
    ));
    assert!(!is_usage_refreshable("oauth", &raw(json!({}))));
    assert!(!is_usage_refreshable(
        "oauth",
        &raw(json!({"refreshToken": "  "}))
    ));
    assert!(!is_usage_refreshable(
        "api_key",
        &raw(json!({"refreshToken": "rt"}))
    ));
}

// go: internal/handlers/dashboard/usage_credentials_test.go::TestHandleGetConnectionUsage_RefreshesExpiredTokenBeforeReading
#[tokio::test]
async fn refreshes_expired_token_before_reading() {
    let stub = StubRefresher::new(|_, _| Ok(token("fresh-token", Some("fresh-refresh"), 3600)));
    let (_dir, state) = state_with(Some(stub.clone()));
    let mock = serve(|_| Reply::json(SESSION)).await;
    let past = expired(2);
    seed(
        &state,
        "conn-refresh",
        "ollama",
        "oauth",
        &json!({"accessToken":"stale","apiKey":"stale","refreshToken":"rt","expiresAt": past}),
    );
    let (status, _) = read_usage(
        &state,
        &runtime(ollama_endpoints(&mock), Duration::ZERO),
        "conn-refresh",
    )
    .await;
    assert_eq!(status, 200);
    // The quota read must carry the refreshed token, not the stale one that kept chat working.
    assert_eq!(
        mock.calls_to("/api/usage")[0].header("authorization"),
        "Bearer fresh-token"
    );
    let row = stored(&state, "conn-refresh");
    assert_eq!(row["accessToken"], "fresh-token");
    assert_eq!(row["refreshToken"], "fresh-refresh");
    assert_ne!(
        row["expiresAt"],
        json!(past),
        "expiresAt must move forward after a refresh"
    );
}

// go: internal/handlers/dashboard/usage_credentials_test.go::TestHandleGetConnectionUsage_RetriesOnceWhenProviderReportsAuthExpired
#[tokio::test]
async fn retries_once_when_provider_reports_auth_expired() {
    let stub = StubRefresher::new(|_, _| Ok(token("second-try-token", None, 3600)));
    let (_dir, state) = state_with(Some(stub.clone()));
    let mock = serve(|seen| {
        if seen.path != "/api/usage" {
            Reply::json(r#"{"Plan":"pro"}"#)
        } else if seen.header("authorization") != "Bearer second-try-token" {
            Reply::with_body(401, r#"{"error":"token expired"}"#)
        } else {
            Reply::json(r#"{"limits":{"session":{"usage":0.25}}}"#)
        }
    })
    .await;
    // A live expiresAt keeps the pre-read refresh out of the way.
    seed(
        &state,
        "conn-retry",
        "ollama",
        "oauth",
        &json!({"accessToken":"stale","apiKey":"stale","refreshToken":"rt","expiresAt":"2099-01-01T00:00:00Z"}),
    );
    let (status, body) = read_usage(
        &state,
        &runtime(ollama_endpoints(&mock), Duration::ZERO),
        "conn-retry",
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(stub.count(), 1, "exactly one retry");
    assert!(
        mock.calls_to("/api/usage").len() >= 2,
        "the read is retried with the new token"
    );
    assert!(has_quota_row(&body, "Session (5h)"), "{body}");
}

// go: internal/handlers/dashboard/usage_credentials_test.go::TestHandleGetConnectionUsage_FailedRefreshStillReadsWithStoredToken
#[tokio::test]
async fn failed_refresh_still_reads_with_stored_token() {
    let stub = StubRefresher::new(|_, _| Err(Error::Transport("refresh token revoked".into())));
    let (_dir, state) = state_with(Some(stub));
    let mock = serve(|_| Reply::json(r#"{"limits":{"session":{"usage":0.5}}}"#)).await;
    seed(
        &state,
        "conn-fail",
        "ollama",
        "oauth",
        &json!({"accessToken":"still-valid","apiKey":"still-valid","refreshToken":"rt","expiresAt": expired(2)}),
    );
    let (status, body) = read_usage(
        &state,
        &runtime(ollama_endpoints(&mock), Duration::ZERO),
        "conn-fail",
    )
    .await;
    // A refused refresh must not blank the panel: the stored token is still read with.
    assert_eq!(status, 200);
    assert!(has_quota_row(&body, "Session (5h)"), "{body}");
}

async fn refresh_with_stub(state: &ApiState, id: &str, snapshot: Value) -> RefreshOutcome {
    let conn = state
        .repo
        .get_provider_connection_by_id(id)
        .unwrap()
        .unwrap();
    let mut creds = Credentials::new(&conn.provider, raw(snapshot));
    run_usage_refresh(state, &conn, &mut creds).await
}

// go: internal/handlers/dashboard/usage_credentials_test.go::TestRunUsageRefresh_SpendsTheStoredRefreshToken
#[tokio::test]
async fn spends_the_stored_refresh_token() {
    let stub = StubRefresher::new(|_, _| Ok(token("at", Some("rotated-again"), 3600)));
    let (_dir, state) = state_with(Some(stub.clone()));
    let past = expired(2);
    // The row holds the rotated token; the caller's snapshot predates that write.
    seed(
        &state,
        "conn-reuse",
        "ollama",
        "oauth",
        &json!({"accessToken":"stale","apiKey":"stale","refreshToken":"rt-rotated","expiresAt": past}),
    );
    let outcome = refresh_with_stub(
        &state,
        "conn-reuse",
        json!({"accessToken":"stale","apiKey":"stale","refreshToken":"rt-stale","expiresAt": past}),
    )
    .await;
    assert!(outcome.error.is_none(), "{outcome:?}");
    assert!(outcome.attempted);
    assert_eq!(stub.spent(), ["rt-rotated"]);
}

// go: internal/handlers/dashboard/usage_credentials_test.go::TestRunUsageRefresh_FallsBackToSnapshotWhenRowIsUnreadable
#[tokio::test]
async fn falls_back_to_snapshot_when_row_is_unreadable() {
    let stub = StubRefresher::new(|_, _| Ok(token("at", None, 3600)));
    let (_dir, state) = state_with(Some(stub.clone()));
    let past = expired(2);
    seed(
        &state,
        "conn-row-only",
        "ollama",
        "oauth",
        &json!({"refreshToken":"rt-only-on-row"}),
    );
    let mut conn = state.repo.get_provider_connection_by_id("conn-row-only").unwrap().unwrap();
    conn.id = "conn-does-not-exist".into();
    let mut creds = Credentials::new(
        "ollama",
        raw(json!({"accessToken":"a","refreshToken":"rt-snapshot","expiresAt":past})),
    );
    let outcome = run_usage_refresh(&state, &conn, &mut creds).await;
    assert!(outcome.error.is_none() && outcome.attempted, "{outcome:?}");
    assert_eq!(stub.spent(), ["rt-snapshot"]);
}

// go: internal/handlers/dashboard/usage_credentials_test.go::TestRunUsageRefresh_HoldsRefreshLockAndSpendsStoredToken
#[tokio::test]
async fn holds_refresh_lock_and_spends_stored_token() {
    let stub = StubRefresher::new(|_, _| Ok(token("at-after-lock", Some("rt-after-lock"), 3600)));
    let (_dir, state) = state_with(Some(stub.clone()));
    let snapshot = json!({"accessToken":"stale","apiKey":"stale","refreshToken":"rt-lock-1","expiresAt": expired(2)});
    seed(&state, "conn-lockrace", "ollama", "oauth", &snapshot);

    // Hold the per-connection lock the way the chat, background and probe paths do; while it is
    // held, persist the winner's rotation the way those paths would, then release.
    let guard = busbar_chat::service::lock_oauth_connection("conn-lockrace").await;
    let refresh = tokio::spawn({
        let state = state.clone();
        async move { refresh_with_stub(&state, "conn-lockrace", snapshot).await }
    });
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert!(
        stub.spent().is_empty(),
        "usage refresh spent {:?} while the per-connection refresh lock was held",
        stub.spent()
    );
    let mut data = stored(&state, "conn-lockrace");
    data.insert("refreshToken".into(), json!("rt-lock-2"));
    state.repo.update_connection_data("conn-lockrace", &data).unwrap();
    drop(guard);

    let outcome = tokio::time::timeout(Duration::from_secs(5), refresh)
        .await
        .expect("usage refresh did not finish after the lock was released")
        .unwrap();
    assert!(outcome.error.is_none(), "{outcome:?}");
    assert!(outcome.attempted, "refresh was not attempted");
    assert_eq!(
        stub.spent(),
        ["rt-lock-2"],
        "exactly the token persisted while the lock was held"
    );
}

// go: internal/handlers/dashboard/usage_credentials_test.go::TestRunUsageRefresh_KeepsSnapshotWhenRowUnchanged
#[tokio::test]
async fn keeps_snapshot_when_row_unchanged() {
    let stub = StubRefresher::new(|_, _| Ok(token("at", None, 3600)));
    let (_dir, state) = state_with(Some(stub.clone()));
    let past = expired(2);
    seed(
        &state,
        "conn-same",
        "ollama",
        "oauth",
        &json!({"accessToken":"stale","apiKey":"stale","refreshToken":"rt-same","expiresAt": past}),
    );
    refresh_with_stub(
        &state,
        "conn-same",
        json!({"accessToken":"stale","apiKey":"stale","refreshToken":"rt-same","expiresAt": past}),
    )
    .await;
    assert_eq!(stub.spent(), ["rt-same"]);
}

// go: internal/handlers/dashboard/usage_refresh_noise_test.go::TestCanAttemptRefresh_SkipsProvidersWithoutRefresher
#[tokio::test]
async fn skips_providers_without_refresher() {
    let stub = StubRefresher::new(|provider, _| {
        if provider == "can-refresh-no" {
            Err(Error::Internal(
                "no OAuth refresher for: can-refresh-no".into(),
            ))
        } else {
            Ok(token("tok", None, 0))
        }
    });
    let (_dir, state) = state_with(Some(stub));
    let data = json!({"accessToken":"a","refreshToken":"r"});
    seed(&state, "yes", "can-refresh-yes", "oauth", &data);
    seed(&state, "no", "can-refresh-no", "oauth", &data);
    assert!(
        refresh_with_stub(&state, "yes", data.clone())
            .await
            .attempted
    );
    // No refresher registered: nothing to do, not a failure, and no parked account.
    let outcome = refresh_with_stub(&state, "no", data).await;
    assert!(!outcome.attempted && outcome.error.is_none());
    assert!(stored(&state, "no").get("oauthLockedUntil").is_none());
}

// go: internal/handlers/dashboard/usage_refresh_noise_test.go::TestCanAttemptRefresh_RequiresOAuthAndRefreshToken
#[tokio::test]
async fn requires_oauth_and_refresh_token() {
    let stub = StubRefresher::new(|_, _| Ok(token("tok", None, 0)));
    let (_dir, state) = state_with(Some(stub));
    for (auth_type, data, want) in [
        ("oauth", json!({"refreshToken":"r"}), true),
        ("oauth", json!({}), false),
        ("api_key", json!({"refreshToken":"r"}), false),
    ] {
        let id = format!("{auth_type}-{want}-{}", data.to_string().len());
        seed(&state, &id, "can-refresh-guard", auth_type, &data);
        assert_eq!(
            refresh_with_stub(&state, &id, data).await.attempted,
            want,
            "{auth_type}"
        );
    }
}

// go: internal/handlers/dashboard/usage_refresh_noise_test.go::TestHandleGetConnectionUsage_RefreshesAtMostOnceWhenGrantIsDead
#[tokio::test]
async fn refreshes_at_most_once_when_grant_is_dead() {
    let stub = StubRefresher::new(|_, _| {
        Err(Error::Upstream {
            status: 400,
            body: r#"{"error":"invalid_grant","error_description":"Invalid or unknown refresh token"}"#.into(),
        })
    });
    let (_dir, state) = state_with(Some(stub.clone()));
    let mock = serve(|_| Reply::with_body(401, r#"{"error":"token expired"}"#)).await;
    seed(
        &state,
        "conn-dead",
        "usage-dead-grant-provider",
        "oauth",
        &json!({"accessToken":"dead","apiKey":"dead","refreshToken":"rt","expiresAt": expired(48)}),
    );
    let (status, _) = read_usage(
        &state,
        &runtime(ollama_endpoints(&mock), Duration::ZERO),
        "conn-dead",
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(
        stub.count(),
        1,
        "a rejected exchange cannot succeed on a retry"
    );
    // The grant is dead and only a re-login fixes it, so the row has to say so.
    let row = stored(&state, "conn-dead");
    assert!(
        row.get("oauthLockedUntil")
            .and_then(Value::as_str)
            .is_some_and(|v| !v.is_empty()),
        "{row:?}"
    );
    assert!(
        row["lastError"]["message"]
            .as_str()
            .is_some_and(|m| !m.is_empty()),
        "{row:?}"
    );
}

// go: internal/handlers/dashboard/usage_refresh_noise_test.go::TestHandleGetConnectionUsage_NoRefreshCallWithoutRefresher
#[tokio::test]
async fn no_refresh_call_without_refresher() {
    // NoRefresher stands in for a provider absent from the refresher registry (qoder's shape).
    let (_dir, state) = state_with(None);
    let mock = serve(|_| Reply::json(SESSION)).await;
    seed(
        &state,
        "conn-noref",
        "ollama",
        "oauth",
        &json!({"accessToken":"tok","apiKey":"tok","refreshToken":"rt","expiresAt": expired(48)}),
    );
    let (status, body) = read_usage(
        &state,
        &runtime(ollama_endpoints(&mock), Duration::ZERO),
        "conn-noref",
    )
    .await;
    assert_eq!(status, 200);
    assert!(has_quota_row(&body, "Session (5h)"), "{body}");
    assert!(
        stored(&state, "conn-noref")
            .get("oauthLockedUntil")
            .is_none()
    );
}

// go: internal/handlers/dashboard/usage_refresh_noise_test.go::TestHandleGetConnectionUsage_SkipsRefreshForParkedDeadGrant
#[tokio::test]
async fn skips_refresh_for_parked_dead_grant() {
    let stub = StubRefresher::new(|_, _| {
        Err(Error::Upstream {
            status: 400,
            body: r#"{"error":"invalid_grant"}"#.into(),
        })
    });
    let (_dir, state) = state_with(Some(stub.clone()));
    let mock = serve(|_| Reply::with_body(401, r#"{"error":"token expired"}"#)).await;
    let future = (Utc::now() + chrono::Duration::minutes(5))
        .format("%Y-%m-%dT%H:%M:%SZ")
        .to_string();
    seed(
        &state,
        "conn-parked",
        "usage-parked-grant-provider",
        "oauth",
        &json!({"accessToken":"dead","apiKey":"dead","refreshToken":"rt","expiresAt": expired(48),
                "oauthLockedUntil": future, "testStatus":"reauth_required"}),
    );
    let (status, _) = read_usage(
        &state,
        &runtime(ollama_endpoints(&mock), Duration::ZERO),
        "conn-parked",
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(stub.count(), 0, "no refresh for a reauth_required account");
}
