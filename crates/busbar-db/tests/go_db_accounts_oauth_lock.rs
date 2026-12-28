use chrono::{Duration, Utc};
use busbar_db::repo::{
    Repo, connection_account_lock_until, connection_blocked_until, connection_oauth_failures,
    connection_oauth_lock_until, oauth_lock_delay,
};
use busbar_db::{Db, schema};
use serde_json::Value;
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("oauth-lock.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    let repo = Repo::new(db);
    repo.create_provider_connection(
        "conn-1",
        "openai",
        "oauth",
        "account",
        Some(1),
        &Default::default(),
    )
    .expect("seed connection");
    (dir, repo)
}
fn data(repo: &Repo) -> Value {
    repo.db()
        .with(|conn| {
            let raw: String = conn
                .query_row(
                    "SELECT data FROM providerConnections WHERE id='conn-1'",
                    [],
                    |row| row.get(0),
                )
                .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
            serde_json::from_str(&raw).map_err(|error| busbar_db::Error::Db(error.to_string()))
        })
        .expect("read connection data")
}

#[test]
// go: internal/db/accounts_oauth_lock_test.go::TestRecordConnectionAccountBanFailure_EscalatesAndClears
fn test_record_connection_account_ban_failure_escalates_and_clears() {
    let (_dir, repo) = setup();
    let windows = [24, 48, 96, 168, 336, 336];
    let mut previous = None;
    for (index, hours) in windows.into_iter().enumerate() {
        let (until, failures) = repo
            .record_connection_account_ban_failure("conn-1")
            .expect("record ban");
        assert_eq!(failures, (index + 1) as i64);
        let remaining = until - Utc::now();
        assert!(
            remaining >= Duration::hours(hours) - Duration::seconds(30)
                && remaining <= Duration::hours(hours) + Duration::seconds(30),
            "streak {}, remaining {remaining}",
            index + 1
        );
        if index > 0 && hours > windows[index - 1] {
            assert!(until > previous.expect("prior lock"));
        }
        previous = Some(until);
    }
    let (until, failures) = repo
        .record_connection_account_ban_failure("conn-1")
        .expect("repeat ban");
    assert_eq!(failures, 7);
    let remaining = until - Utc::now();
    assert!(
        remaining >= Duration::hours(336) - Duration::seconds(30)
            && remaining <= Duration::hours(336) + Duration::seconds(30)
    );
    repo.clear_connection_account_ban_lock("conn-1")
        .expect("clear ban");
    assert_eq!(repo.connection_account_ban_failures("conn-1"), 0);
    assert!(connection_account_lock_until(&data(&repo).to_string()).is_none());
    let (until, failures) = repo
        .record_connection_account_ban_failure("conn-1")
        .expect("ban after clear");
    assert_eq!(failures, 1);
    assert!(until - Utc::now() >= Duration::hours(24) - Duration::seconds(30));
}

#[test]
// go: internal/db/accounts_oauth_lock_test.go::TestGetConnectionAccountBanFailures_FailsOpen
fn test_get_connection_account_ban_failures_fails_open() {
    let (_dir, repo) = setup();
    repo.db()
        .with(|conn| {
            conn.execute(
                "UPDATE providerConnections SET data=? WHERE id='conn-1'",
                [r#"{"accountBanFailureCount":"many"}"#],
            )
            .map_err(|error| busbar_db::Error::Db(error.to_string()))
            .map(|_| ())
        })
        .expect("seed corrupt counter");
    assert_eq!(repo.connection_account_ban_failures("conn-1"), 0);
    assert_eq!(repo.connection_account_ban_failures("missing-conn"), 0);
}

#[test]
// go: internal/db/accounts_oauth_lock_test.go::TestConnectionBlockedUntil_IncludesAccountBan
fn test_connection_blocked_until_includes_account_ban() {
    for (raw, expected) in [
        (
            r#"{"rateLimitedUntil":"2030-01-02T00:00:00Z","accountLockedUntil":"2030-01-01T00:00:00Z"}"#,
            "2030-01-01T00:00:00Z",
        ),
        (
            r#"{"rateLimitedUntil":"2030-01-01T00:00:00Z"}"#,
            "2030-01-01T00:00:00Z",
        ),
    ] {
        assert_eq!(
            connection_blocked_until(raw)
                .expect("park")
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            expected
        );
    }
}

#[test]
// go: internal/db/accounts_oauth_lock_test.go::TestClearConnectionAccountBanLock_PutsAccountBackInRotation
fn test_clear_connection_account_ban_lock_puts_account_back_in_rotation() {
    let (_dir, repo) = setup();
    repo.record_connection_account_ban_failure("conn-1")
        .expect("record ban");
    repo.clear_connection_account_ban_lock("conn-1")
        .expect("clear ban");
    assert!(connection_account_lock_until(&data(&repo).to_string()).is_none());
    assert_eq!(repo.connection_account_ban_failures("conn-1"), 0);
    repo.record_connection_oauth_failure("conn-1", 401, "invalid_grant", true)
        .expect("OAuth failure");
    assert!(connection_oauth_lock_until(&data(&repo).to_string()).is_some());
}

#[test]
// go: internal/db/accounts_oauth_lock_test.go::TestOAuthLockDelay
fn test_oauth_lock_delay() {
    for (name, failures, seconds) in [
        ("first rejection", 1, 300),
        ("second rejection", 2, 600),
        ("third rejection", 3, 1200),
        ("fourth rejection", 4, 2400),
        ("eighth rejection", 8, 38_400),
        ("ninth rejection", 9, 76_800),
        ("tenth rejection is capped", 10, 86_400),
        ("negative counter is first", 0, 300),
        ("negative counter clamps to first", u32::MAX, 86_400),
    ] {
        assert_eq!(oauth_lock_delay(failures).num_seconds(), seconds, "{name}");
    }
}

#[test]
// go: internal/db/accounts_oauth_lock_test.go::TestConnectionOAuthLockUntil_FailsOpen
fn test_connection_oauth_lock_until_fails_open() {
    for (name, raw, expected) in [
        ("empty blob", "", false),
        ("key missing", r#"{"apiKey":"sk-x"}"#, false),
        ("key null", r#"{"oauthLockedUntil":null}"#, false),
        ("key empty string", r#"{"oauthLockedUntil":""}"#, false),
        ("key whitespace", r#"{"oauthLockedUntil":"   "}"#, false),
        (
            "unparseable timestamp",
            r#"{"oauthLockedUntil":"soon"}"#,
            false,
        ),
        ("wrong type", r#"{"oauthLockedUntil":12345}"#, false),
        ("blob not JSON", "not json at all", false),
        (
            "valid timestamp",
            r#"{"oauthLockedUntil":"2030-01-01T00:00:00Z"}"#,
            true,
        ),
    ] {
        assert_eq!(
            connection_oauth_lock_until(raw).is_some(),
            expected,
            "{name}"
        );
    }
}

#[test]
// go: internal/db/accounts_oauth_lock_test.go::TestConnectionBlockedUntil_TakesTheEarliestPark
fn test_connection_blocked_until_takes_the_earliest_park() {
    for (name, raw, expected) in [
        ("no park", r#"{"apiKey":"sk-x"}"#, None),
        (
            "OAuth only",
            r#"{"oauthLockedUntil":"2030-01-01T00:00:00Z"}"#,
            Some("2030-01-01T00:00:00Z"),
        ),
        (
            "quota only",
            r#"{"rateLimitedUntil":"2030-01-01T00:00:00Z"}"#,
            Some("2030-01-01T00:00:00Z"),
        ),
        (
            "OAuth earlier",
            r#"{"rateLimitedUntil":"2030-01-02T00:00:00Z","oauthLockedUntil":"2030-01-01T00:00:00Z"}"#,
            Some("2030-01-01T00:00:00Z"),
        ),
        (
            "quota earlier",
            r#"{"rateLimitedUntil":"2030-01-01T00:00:00Z","oauthLockedUntil":"2030-01-02T00:00:00Z"}"#,
            Some("2030-01-01T00:00:00Z"),
        ),
        (
            "unreadable does not hide readable",
            r#"{"rateLimitedUntil":"2030-01-01T00:00:00Z","oauthLockedUntil":"soon"}"#,
            Some("2030-01-01T00:00:00Z"),
        ),
        (
            "both unreadable",
            r#"{"rateLimitedUntil":"soon","oauthLockedUntil":42}"#,
            None,
        ),
    ] {
        let got = connection_blocked_until(raw)
            .map(|time| time.to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
        assert_eq!(got.as_deref(), expected, "{name}");
    }
}

#[test]
// go: internal/db/accounts_oauth_lock_test.go::TestRecordConnectionOAuthFailure_PersistsGrowsAndClears
fn test_record_connection_oauth_failure_persists_grows_and_clears() {
    let (_dir, repo) = setup();
    let (first, failures) = repo
        .record_connection_oauth_failure(
            "conn-1",
            401,
            "token refresh rejected with status 401",
            false,
        )
        .expect("record OAuth failure");
    assert_eq!(failures, 1);
    assert!(first > Utc::now());
    assert_eq!(repo.connection_oauth_failures("conn-1"), 1);
    let locked =
        connection_oauth_lock_until(&data(&repo).to_string()).expect("persisted OAuth park");
    assert!(locked > Utc::now());
    let (_, same_failures) = repo
        .record_connection_oauth_failure("conn-1", 401, "still invalid_grant", false)
        .expect("repeat failure");
    assert_eq!(same_failures, 1);
    repo.db().with(|conn| conn.execute("UPDATE providerConnections SET data=json_set(data,'$.oauthLockedUntil',?) WHERE id='conn-1'", [(Utc::now() - Duration::minutes(1)).to_rfc3339()]).map_err(|error| busbar_db::Error::Db(error.to_string())).map(|_| ())).expect("expire park");
    let (second, failures) = repo
        .record_connection_oauth_failure("conn-1", 401, "still invalid_grant", false)
        .expect("second window");
    assert_eq!(failures, 2);
    assert!(second > locked);
    let remaining = second - Utc::now();
    let target = oauth_lock_delay(2);
    assert!(
        remaining >= target - Duration::seconds(30) && remaining <= target + Duration::seconds(30)
    );
    repo.clear_connection_oauth_lock("conn-1")
        .expect("clear OAuth park");
    assert!(connection_oauth_lock_until(&data(&repo).to_string()).is_none());
    assert_eq!(repo.connection_oauth_failures("conn-1"), 0);
}

#[test]
// go: internal/db/accounts_oauth_lock_test.go::TestRecordConnectionOAuthFailure_RecordsWhy
fn test_record_connection_oauth_failure_records_why() {
    let (_dir, repo) = setup();
    repo.record_connection_oauth_failure("conn-1", 401, "invalid_grant", false)
        .expect("record failure");
    let value = &data(&repo)["lastError"];
    assert_eq!(value["message"], "invalid_grant");
    assert_eq!(value["status"], 401);
}

#[test]
// go: internal/db/accounts_oauth_lock_test.go::TestRecordConnectionOAuthFailure_SetsReauthRequiredForDeadGrant
fn test_record_connection_oauth_failure_sets_reauth_required_for_dead_grant() {
    for (name, status, message, dead) in [
        ("401 invalid_grant", 401, "invalid_grant", true),
        ("400 invalid_grant", 400, "invalid_grant", true),
        (
            "400 refresh_token_reused",
            400,
            "refresh_token_reused",
            true,
        ),
        ("403 forbidden", 403, "forbidden", false),
    ] {
        let (_dir, repo) = setup();
        repo.record_connection_oauth_failure("conn-1", status, message, dead)
            .expect("record failure");
        let row = data(&repo);
        let test_status = row.get("testStatus").and_then(Value::as_str);
        assert_eq!(test_status, dead.then_some("reauth_required"), "{name}");
        if dead {
            repo.clear_connection_oauth_lock("conn-1")
                .expect("clear OAuth park");
            let row = data(&repo);
            assert_ne!(
                row.get("testStatus").and_then(Value::as_str),
                Some("reauth_required"),
                "{name}"
            );
        }
    }
}

#[test]
// go: internal/db/accounts_oauth_lock_test.go::TestGetConnectionOAuthFailures_FailsOpen
fn test_get_connection_oauth_failures_fails_open() {
    let (_dir, repo) = setup();
    repo.db()
        .with(|conn| {
            conn.execute(
                "UPDATE providerConnections SET data=? WHERE id='conn-1'",
                [r#"{"oauthFailureCount":"many"}"#],
            )
            .map_err(|error| busbar_db::Error::Db(error.to_string()))
            .map(|_| ())
        })
        .expect("seed corrupt counter");
    assert_eq!(repo.connection_oauth_failures("conn-1"), 0);
    assert_eq!(connection_oauth_failures(&data(&repo).to_string()), 0);
    assert_eq!(repo.connection_oauth_failures("missing-conn"), 0);
}
