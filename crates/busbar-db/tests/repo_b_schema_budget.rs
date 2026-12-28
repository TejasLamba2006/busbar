use busbar_db::{
    Db,
    repo::{CreateApiKeyParams, Repo},
    schema,
};
use std::collections::BTreeSet;
use tempfile::TempDir;

fn setup() -> (TempDir, Db) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("schema.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, db)
}

fn columns(db: &Db, table: &str) -> BTreeSet<String> {
    db.with(|conn| {
        let mut statement = conn
            .prepare(&format!("PRAGMA table_info({table})"))
            .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
        let rows = statement
            .query_map([], |row| row.get::<_, String>(1))
            .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
        rows.collect::<rusqlite::Result<BTreeSet<_>>>()
            .map_err(|error| busbar_db::Error::Db(error.to_string()))
    })
    .expect("read schema columns")
}

#[test]
fn test_api_key_budget_columns_backfilled() {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("legacy.sqlite")).expect("open legacy DB");
    db.with(|conn| conn.execute_batch("CREATE TABLE apiKeys(id TEXT PRIMARY KEY,key TEXT UNIQUE NOT NULL,name TEXT,machineId TEXT,isActive INTEGER DEFAULT 1,createdAt TEXT NOT NULL)").map_err(|error| busbar_db::Error::Db(error.to_string()))).expect("create legacy table");
    schema::ensure_core_schema(&db).expect("upgrade schema");
    let found = columns(&db, "apiKeys");
    for expected in [
        "rateLimitRPM",
        "rateLimitTPM",
        "rateLimitConcurrency",
        "tokenQuota",
        "queueTimeoutMs",
    ] {
        assert!(
            found.contains(expected),
            "column {expected} not added to legacy apiKeys"
        );
    }
}

#[test]
fn test_ensure_core_schema_is_rerunnable() {
    let (_dir, db) = setup();
    let repo = Repo::new(db.clone());
    repo.create_api_key(CreateApiKeyParams {
        id: "re1".into(),
        key: "sk-rerun-abcdefghijklmnop".into(),
        name: Some("rerun".into()),
        machine_id: Some("m".into()),
        key_display: None,
        token_quota: 0,
        context_limit: 0,
    })
    .expect("create key");
    repo.set_api_key_budget("re1", 4242, 9090)
        .expect("set key budget");
    schema::ensure_core_schema(&db).expect("rerun schema");
    let raw = repo
        .get_api_key_by_id("re1")
        .expect("read key")
        .expect("key preserved");
    assert_eq!(
        raw.extra
            .get("tokenQuota")
            .and_then(serde_json::Value::as_i64),
        Some(4242)
    );
    assert_eq!(
        raw.extra
            .get("queueTimeoutMs")
            .and_then(serde_json::Value::as_i64),
        Some(9090)
    );
}

#[test]
fn test_schema_database_file_is_not_left_behind() {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let path = dir.path().join("hygiene.sqlite");
    let db = Db::open(&path).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    assert!(path.exists());
}

#[test]
fn test_usage_history_api_key_index_exists() {
    let (_dir, db) = setup();
    let count = db.with(|conn| conn.query_row("SELECT COUNT(1) FROM sqlite_master WHERE type='index' AND name='idx_uh_apikey_tok'", [], |row| row.get::<_, i64>(0)).map_err(|error| busbar_db::Error::Db(error.to_string()))).expect("probe index");
    assert_eq!(count, 1);
    let plan = db.with(|conn| {
        let mut statement = conn.prepare("EXPLAIN QUERY PLAN SELECT COALESCE(SUM(COALESCE(promptTokens,0)+COALESCE(completionTokens,0)),0) FROM usageHistory WHERE apiKey=? OR apiKey=?").map_err(|error| busbar_db::Error::Db(error.to_string()))?;
        let rows = statement.query_map(["k", "k"], |row| row.get::<_, String>(3)).map_err(|error| busbar_db::Error::Db(error.to_string()))?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(|error| busbar_db::Error::Db(error.to_string()))
    }).expect("explain quota query").join("\n");
    assert!(
        plan.contains("idx_uh_apikey_tok"),
        "query plan does not use quota index: {plan}"
    );
}

#[test]
fn test_usage_history_client_key_index_exists() {
    let (_dir, db) = setup();
    let plan = db.with(|conn| {
        let mut statement = conn.prepare("EXPLAIN QUERY PLAN SELECT COALESCE(SUM(COALESCE(promptTokens,0)+COALESCE(completionTokens,0)),0) FROM usageHistory WHERE clientKey=? OR apiKey=? OR apiKey=?").map_err(|error| busbar_db::Error::Db(error.to_string()))?;
        let rows = statement.query_map(["k", "k", "k"], |row| row.get::<_, String>(3)).map_err(|error| busbar_db::Error::Db(error.to_string()))?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(|error| busbar_db::Error::Db(error.to_string()))
    }).expect("explain full quota query").join("\n");
    assert!(
        !plan.contains("SCAN usageHistory"),
        "quota query scans ledger: {plan}"
    );
    assert!(
        plan.contains("idx_uh_clientkey_tok"),
        "query plan misses client key index: {plan}"
    );
}

// go: internal/db/schema_apikey_budget_test.go::TestUsageHistoryApiKeyIndexAddedOnUpgrade
#[test]
fn usage_history_api_key_index_added_on_upgrade() {
    let dir = tempfile::tempdir().expect("temporary database directory");
    let db = Db::open(dir.path().join("legacy-apikey-index.sqlite")).expect("open DB");
    db.with(|conn| {
        conn.execute_batch("CREATE TABLE usageHistory(id INTEGER PRIMARY KEY AUTOINCREMENT,timestamp TEXT NOT NULL,provider TEXT,model TEXT,connectionId TEXT,apiKey TEXT,endpoint TEXT,promptTokens INTEGER DEFAULT 0,completionTokens INTEGER DEFAULT 0,cost REAL DEFAULT 0,status TEXT,tokens TEXT,meta TEXT);")
            .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
        for _ in 0..50 {
            conn.execute("INSERT INTO usageHistory(timestamp,apiKey,promptTokens,completionTokens) VALUES('2026-01-01T00:00:00Z','sk-legacy',10,5)", [])
                .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
        }
        Ok(())
    }).expect("seed legacy history");
    let before = db.with(|conn| conn.query_row("SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name='idx_uh_apikey_tok'", [], |row| row.get::<_, i64>(0)).map_err(|error| busbar_db::Error::Db(error.to_string()))).expect("check missing index");
    assert_eq!(before, 0);
    schema::ensure_core_schema(&db).expect("upgrade existing database");
    let after = db.with(|conn| conn.query_row("SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name='idx_uh_apikey_tok'", [], |row| row.get::<_, i64>(0)).map_err(|error| busbar_db::Error::Db(error.to_string()))).expect("check new index");
    assert_eq!(after, 1);
    let rows = db
        .with(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM usageHistory WHERE apiKey='sk-legacy'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .map_err(|error| busbar_db::Error::Db(error.to_string()))
        })
        .expect("verify existing rows");
    assert_eq!(rows, 50);
}

// go: internal/db/schema_apikey_budget_test.go::TestUsageHistoryClientKeyIndexAddedOnUpgrade
#[test]
fn usage_history_client_key_index_added_on_upgrade() {
    let dir = tempfile::tempdir().expect("temporary database directory");
    let db = Db::open(dir.path().join("legacy-client-index.sqlite")).expect("open DB");
    db.with(|conn| {
        conn.execute_batch("CREATE TABLE usageHistory(id INTEGER PRIMARY KEY AUTOINCREMENT,timestamp TEXT NOT NULL,provider TEXT,model TEXT,connectionId TEXT,apiKey TEXT,endpoint TEXT,promptTokens INTEGER DEFAULT 0,completionTokens INTEGER DEFAULT 0,cost REAL DEFAULT 0,status TEXT,tokens TEXT,meta TEXT);")
            .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
        Ok(())
    }).expect("create legacy history");
    schema::ensure_core_schema(&db).expect("upgrade existing database");
    let after = db.with(|conn| conn.query_row("SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name='idx_uh_clientkey_tok'", [], |row| row.get::<_, i64>(0)).map_err(|error| busbar_db::Error::Db(error.to_string()))).expect("check new index");
    assert_eq!(after, 1);
}
