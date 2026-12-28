use busbar_db::{
    Db,
    repo::Repo,
    schema,
};
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("db1-scan-errors.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

fn raw(repo: &Repo, sql: &str) {
    repo.db()
        .with(|conn| {
            conn.execute_batch(sql)
                .map_err(|error| busbar_db::Error::Db(error.to_string()))
        })
        .expect("execute fixture SQL");
}

// go: internal/db/usage_scan_error_test.go::TestGetUsageDailyRecent_ScanFailureIsNotSilent
#[test]
fn get_usage_daily_recent_scan_failure_is_not_silent() {
    let (_dir, repo) = setup();
    raw(
        &repo,
        "DROP TABLE usageDaily; CREATE TABLE usageDaily(dateKey TEXT PRIMARY KEY,data TEXT); INSERT INTO usageDaily VALUES('2026-03-01','{}'),('2026-03-02','{}'),('2026-03-03',NULL);",
    );
    assert!(repo.get_usage_daily_recent(30).is_err());
}

// go: internal/db/usage_scan_error_test.go::TestGetRecentUsageHistory_ScanFailureIsNotSilent
#[test]
fn get_recent_usage_history_scan_failure_is_not_silent() {
    let (_dir, repo) = setup();
    raw(
        &repo,
        "DROP TABLE usageHistory; CREATE TABLE usageHistory(id INTEGER PRIMARY KEY,timestamp TEXT NOT NULL,provider TEXT,model TEXT,connectionId TEXT,apiKey TEXT,endpoint TEXT,promptTokens INTEGER,completionTokens INTEGER,cost REAL,status TEXT,tokens TEXT,meta TEXT); INSERT INTO usageHistory(timestamp,provider,model,promptTokens,completionTokens,cost,status,tokens) VALUES('2026-03-03T00:00:00Z','openai','gpt-5.5','not-a-number',5,0.1,'success','{}'),('2026-03-02T00:00:00Z','openai','gpt-5.5',10,5,0.1,'success','{}');",
    );
    assert!(repo.get_recent_usage_history(60).is_err());
}

// go: internal/db/usage_scan_error_test.go::TestGetUsageHistorySince_ScanFailureIsNotSilent
#[test]
fn get_usage_history_since_scan_failure_is_not_silent() {
    let (_dir, repo) = setup();
    raw(
        &repo,
        "DROP TABLE usageHistory; CREATE TABLE usageHistory(id INTEGER PRIMARY KEY,timestamp TEXT NOT NULL,provider TEXT,model TEXT,connectionId TEXT,apiKey TEXT,endpoint TEXT,promptTokens INTEGER,completionTokens INTEGER,cost REAL,status TEXT,tokens TEXT,meta TEXT); INSERT INTO usageHistory(timestamp,provider,model,promptTokens,completionTokens,cost,status,tokens) VALUES('2026-03-03T00:00:00Z','openai','gpt-5.5','not-a-number',5,0.1,'success','{}'),('2026-03-02T00:00:00Z','openai','gpt-5.5',10,5,0.1,'success','{}');",
    );
    assert!(
        repo.get_usage_history_since("2026-03-01T00:00:00Z")
            .is_err()
    );
}

// go: internal/db/usage_scan_error_test.go::TestGetRequestDetailsPaged_ScanFailureIsNotSilent
#[test]
fn get_request_details_paged_scan_failure_is_not_silent() {
    let (_dir, repo) = setup();
    raw(
        &repo,
        "DROP TABLE requestDetails; CREATE TABLE requestDetails(id TEXT PRIMARY KEY,timestamp TEXT NOT NULL,provider TEXT,model TEXT,connectionId TEXT,status TEXT,data TEXT); INSERT INTO requestDetails(id,timestamp,provider,model,status,data) VALUES('req-3','2026-03-03T00:00:00Z','openai','gpt-5.5','success',NULL),('req-2','2026-03-02T00:00:00Z','openai','gpt-5.5','success','{}');",
    );
    assert!(repo.get_request_details_paged(50, 0, None).is_err());
}

// go: internal/db/usage_scan_error_test.go::TestListProxyPools_NullTestStatusStillListsThePool
#[test]
fn list_proxy_pools_null_test_status_still_lists_pool() {
    let (_dir, repo) = setup();
    raw(
        &repo,
        "DROP TABLE proxyPools; CREATE TABLE proxyPools(id TEXT PRIMARY KEY,isActive INTEGER DEFAULT 1,testStatus TEXT,data TEXT NOT NULL,createdAt TEXT,updatedAt TEXT); INSERT INTO proxyPools VALUES('pool-a',1,'ok','{\"proxyUrl\":\"http://127.0.0.1:1\"}','2026-03-03T00:00:00Z','2026-03-03T00:00:00Z'),('pool-b',1,NULL,'{\"proxyUrl\":\"http://127.0.0.1:2\"}','2026-03-02T00:00:00Z','2026-03-02T00:00:00Z');",
    );
    let rows = repo.list_proxy_pool_rows().expect("list pools");
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1]["testStatus"], "");
}

// go: internal/db/usage_scan_error_test.go::TestListProxyPools_ScanFailureIsNotSilent
#[test]
fn list_proxy_pools_scan_failure_is_not_silent() {
    let (_dir, repo) = setup();
    raw(
        &repo,
        "DROP TABLE proxyPools; CREATE TABLE proxyPools(id TEXT PRIMARY KEY,isActive INTEGER DEFAULT 1,testStatus TEXT,data TEXT NOT NULL,createdAt TEXT,updatedAt TEXT); INSERT INTO proxyPools(id,isActive,testStatus,data,createdAt,updatedAt) VALUES('pool-a','bad','ok','{}','2026','2026');",
    );
    assert!(repo.list_proxy_pool_rows().is_err());
}
