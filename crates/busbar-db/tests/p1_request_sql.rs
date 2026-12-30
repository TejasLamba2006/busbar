use busbar_db::{
    Db,
    repo::{CreateApiKeyParams, Repo, RequestMemo},
    schema,
};
use serde_json::json;
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("request-sql.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

#[test]
fn request_memo_shares_settings_snapshot_across_readers() {
    let (_dir, repo) = setup();
    repo.update_settings_raw(
        &serde_json::from_value(json!({
            "guardrailsEnabled": false,
            "rateLimitEnabled": true,
            "defaultRpm": 42,
        }))
        .expect("settings object"),
    )
    .expect("seed settings");
    let memo = RequestMemo::new();
    let raw = repo
        .settings_raw_for_request(&memo)
        .expect("raw request settings");
    assert_eq!(raw["defaultRpm"], 42);
    assert_eq!(
        repo.settings_raw_for_request(&memo)
            .expect("cached request settings"),
        raw
    );
    assert!(repo.settings_for_request(&memo).is_some());
}

// go: internal/db/request_sql_count_test.go::TestRecordApiKeyUsageCoalescesWrites
#[test]
fn api_key_usage_flush_coalesces_pending_records() {
    let (_dir, repo) = setup();
    repo.create_api_key(CreateApiKeyParams {
        id: "k1".into(),
        key: "sk-coalesce-test".into(),
        name: Some("test".into()),
        machine_id: None,
        key_display: None,
        token_quota: 0,
        context_limit: 0,
    })
    .expect("create API key");
    for _ in 0..5 {
        repo.record_api_key_usage("k1").expect("record use");
    }
    repo.flush_api_key_usage("k1").expect("flush usage");
    let count = repo
        .db()
        .with(|conn| {
            conn.query_row("SELECT usedCount FROM apiKeys WHERE id='k1'", [], |row| {
                row.get::<_, i64>(0)
            })
            .map_err(|error| busbar_db::Error::Db(error.to_string()))
        })
        .expect("read usage count");
    assert_eq!(count, 5);
}

/// Counting stays in memory; uses that fall due and uses still counted both reach the key's row.
#[test]
fn uses_counted_and_stored_apart_add_up() {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("uses.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    let repo = Repo::new(db);
    let params = CreateApiKeyParams {
        id: "k1".into(),
        key: "sk-uses".into(),
        name: None,
        machine_id: None,
        key_display: None,
        token_quota: 0,
        context_limit: 0,
    };
    repo.create_api_key(params).expect("create API key");
    let stored = || {
        repo.db()
            .with(|conn| {
                conn.query_row("SELECT usedCount FROM apiKeys WHERE id='k1'", [], |row| row.get::<_, i64>(0))
                    .map_err(|error| busbar_db::Error::Db(error.to_string()))
            })
            .expect("read usage count")
    };
    for _ in 0..3 {
        assert_eq!(repo.count_api_key_use("k1").expect("count"), None);
    }
    assert_eq!(stored(), 0);
    repo.store_api_key_uses("k1", (4, "2026-12-29T00:00:00Z".into())).expect("store");
    assert_eq!(stored(), 4);
    repo.flush_all_api_key_usage().expect("flush");
    assert_eq!(stored(), 7);
}
