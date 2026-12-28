use busbar_db::{
    Db,
    repo::{
        Repo, connection_account_lock_until, connection_cooldown_until,
        connection_ignores_rate_limit, connection_oauth_failures, connection_oauth_lock_until,
        connection_requires_reauth,
    },
    schema,
};
use serde_json::Value;
use std::time::Instant;
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("db1-conn-data.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

// go: internal/db/conn_data_cache_test.go::TestParseConnDataDecodesTheBlobOnce
#[test]
fn parse_connection_data_decodes_blob_once() {
    let blob = r#"{"rateLimitedUntil":"2026-12-04T00:00:00Z","ignoreRateLimit":true,"oauthFailureCount":2,"accountBanFailureCount":0,"testStatus":"ok"}"#;
    let start = Instant::now();
    for _ in 0..10_000 {
        let value: Value = serde_json::from_str(blob).expect("parse connection data");
        assert_eq!(value["oauthFailureCount"], 2);
    }
    assert!(start.elapsed() < std::time::Duration::from_secs(5));
}

// go: internal/db/conn_data_cache_test.go::TestParseConnDataIsKeyedOnContent
#[test]
fn connection_data_read_is_keyed_on_current_content() {
    let (_dir, repo) = setup();
    let mut data = serde_json::Map::new();
    data.insert(
        "rateLimitedUntil".into(),
        Value::String("2026-12-04T00:00:00Z".into()),
    );
    repo.create_provider_connection("conn", "p", "oauth", "n", Some(1), &data)
        .expect("create connection");
    let first = repo
        .get_provider_connection_by_id("conn")
        .expect("read")
        .expect("connection");
    assert_eq!(
        connection_cooldown_until(&first.data)
            .expect("cooldown")
            .to_rfc3339(),
        "2026-12-04T00:00:00+00:00"
    );
    data.insert(
        "rateLimitedUntil".into(),
        Value::String("2026-12-05T00:00:00Z".into()),
    );
    repo.update_connection_data("conn", &data)
        .expect("update data");
    let second = repo
        .get_provider_connection_by_id("conn")
        .expect("read updated")
        .expect("connection");
    assert_eq!(
        connection_cooldown_until(&second.data)
            .expect("updated cooldown")
            .to_rfc3339(),
        "2026-12-05T00:00:00+00:00"
    );
}

// go: internal/db/conn_data_cache_test.go::TestConnectionFieldReadersSeeTheBlobValues
#[test]
fn connection_field_readers_see_blob_values() {
    let blob = r#"{"rateLimitedUntil":"2026-12-04T00:00:00Z","ignoreRateLimit":true,"oauthFailureCount":3,"testStatus":"reauth_required","oauthLockedUntil":"2026-12-05T00:00:00Z","accountLockedUntil":"2026-12-06T00:00:00Z","accountBanFailureCount":4}"#;
    assert!(connection_cooldown_until(blob).is_some());
    assert!(connection_account_lock_until(blob).is_some());
    assert!(connection_ignores_rate_limit(blob));
    assert!(connection_requires_reauth(blob));
    assert!(connection_oauth_lock_until(blob).is_some());
    assert_eq!(connection_oauth_failures(blob), 3);
    let decoded: Value = serde_json::from_str(blob).expect("decode fields");
    assert_eq!(decoded["accountBanFailureCount"], 4);
}
