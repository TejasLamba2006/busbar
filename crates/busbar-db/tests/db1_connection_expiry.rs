use chrono::{TimeZone, Utc};
use busbar_db::{
    Db,
    repo::{ConnectionExpiryUpdate, Repo},
    schema,
};
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("db1-expiry.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

// go: internal/db/connections_expiry_test.go::TestConnectionExpiryStatusDerivation
#[test]
fn connection_expiry_status_derivation() {
    let now = Utc.with_ymd_and_hms(2026, 12, 17, 12, 0, 0).unwrap();
    for (expiry, alert, expected) in [
        (None, None, "unknown"),
        (Some(""), None, "unknown"),
        (Some("next tuesday"), None, "unknown"),
        (Some("2026-12-16T00:00:00Z"), None, "expired"),
        (Some("2026-12-17T12:00:00Z"), None, "expired"),
        (Some("2026-12-20T12:00:00Z"), None, "expiring_soon"),
        (Some("2026-12-24T12:00:00Z"), Some(7), "expiring_soon"),
        (Some("2026-12-24T12:00:01Z"), Some(7), "active"),
        (Some("2027-06-01T00:00:00Z"), Some(365), "expiring_soon"),
        (Some("2026-12-17T13:00:00Z"), Some(0), "active"),
        (Some("2026-12-23T11:59:59Z"), None, "expiring_soon"),
    ] {
        assert_eq!(
            busbar_db::repo::connection_expiry_status(expiry, alert, now),
            expected
        );
    }
}

// go: internal/db/connections_expiry_test.go::TestConnectionExpiryTypeContract
#[test]
fn connection_expiry_type_contract() {
    for valid in [
        "oauth_token",
        "subscription",
        "api_credits",
        "free_tier_reset",
    ] {
        assert!(busbar_db::repo::is_valid_connection_expiry_type(valid));
    }
    for invalid in ["", "oauth", "token", "OAUTH_TOKEN", "subscription "] {
        assert!(!busbar_db::repo::is_valid_connection_expiry_type(invalid));
    }
}

// go: internal/db/connections_expiry_test.go::TestConnectionExpiryUpdateAndList
#[test]
fn connection_expiry_update_and_list() {
    let (_dir, repo) = setup();
    let mut data = serde_json::Map::new();
    data.insert("apiKey".into(), serde_json::json!("key"));
    repo.create_provider_connection("c-exp", "claude", "oauth", "Claude Pro", Some(1), &data)
        .expect("create connection");
    repo.update_connection_expiry(
        "c-exp",
        &ConnectionExpiryUpdate {
            expiry_type: Some("invalid".into()),
            ..Default::default()
        },
    )
    .expect("expiry type stored without validating");
    let future = (Utc::now() + chrono::Duration::days(40)).to_rfc3339();
    repo.update_connection_expiry(
        "c-exp",
        &ConnectionExpiryUpdate {
            expiry_type: Some("subscription".into()),
            expires_at: Some(future.clone()),
            alert_days: Some(30),
            note: Some("team seat".into()),
            stamp_check: true,
        },
    )
    .expect("update expiry");
    let row = repo
        .list_connection_expirations()
        .expect("list expirations")
        .into_iter()
        .find(|row| row.id == "c-exp")
        .expect("expiry row");
    assert_eq!(row.provider, "claude");
    assert_eq!(row.name.as_deref(), Some("Claude Pro"));
    assert_eq!(row.expiry_type, "subscription");
    assert_eq!(row.expires_at.as_deref(), Some(future.as_str()));
    assert_eq!(row.alert_days, Some(30));
    assert_eq!(row.note.as_deref(), Some("team seat"));
    assert!(row.last_checked.is_some());
    let conn = repo
        .get_provider_connection_by_id("c-exp")
        .expect("read connection")
        .expect("connection");
    assert_eq!(conn.expires_at.as_deref(), Some(future.as_str()));
    repo.update_connection_expiry(
        "c-exp",
        &ConnectionExpiryUpdate {
            note: Some(String::new()),
            ..Default::default()
        },
    )
    .expect("clear note");
    assert_eq!(
        repo.get_provider_connection_by_id("c-exp")
            .expect("read cleared note")
            .expect("connection")
            .note
            .as_deref(),
        Some("")
    );
    assert!(
        repo.update_connection_expiry(
            "missing",
            &ConnectionExpiryUpdate {
                stamp_check: true,
                ..Default::default()
            }
        )
        .is_err()
    );
}

// go: internal/db/connections_expiry_test.go::TestConnectionExpiryRunsOnBothEngines
#[test]
fn connection_expiry_runs_on_both_engines() {
    let (_dir, repo) = setup();
    let data = serde_json::Map::new();
    repo.create_provider_connection("diff", "claude", "oauth", "Claude", None, &data)
        .expect("create connection");
    let expires = (Utc::now() + chrono::Duration::days(3)).to_rfc3339();
    repo.update_connection_expiry(
        "diff",
        &ConnectionExpiryUpdate {
            expiry_type: Some("oauth_token".into()),
            expires_at: Some(expires.clone()),
            note: Some("watch it".into()),
            stamp_check: true,
            ..Default::default()
        },
    )
    .expect("update expiry");
    let row = repo
        .list_connection_expirations()
        .expect("list")
        .into_iter()
        .find(|row| row.id == "diff")
        .expect("diff row");
    assert_eq!(row.expires_at.as_deref(), Some(expires.as_str()));
    assert_eq!(row.note.as_deref(), Some("watch it"));
    assert!(row.last_checked.is_some());
    assert_eq!(row.alert_days, Some(7));
    assert_eq!(
        busbar_db::repo::connection_expiry_status(
            row.expires_at.as_deref(),
            row.alert_days,
            Utc::now()
        ),
        "expiring_soon"
    );
}
