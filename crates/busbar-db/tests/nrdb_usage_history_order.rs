use busbar_db::{Db, repo::Repo, schema};
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("usage-history-order.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

fn insert(repo: &Repo, timestamp: &str) {
    repo.db().with(|conn| {
        conn.execute("INSERT INTO usageHistory(timestamp,provider,model,endpoint,promptTokens,completionTokens,cost,status,tokens) VALUES(?1,'openai','gpt-5.5','/v1/chat/completions',10,5,0.1,'success','{}')", [timestamp])
            .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
        Ok(())
    }).expect("insert history row");
}

fn timestamps(rows: &[busbar_db::usage::UsageHistoryRow]) -> Vec<&str> {
    rows.iter().map(|row| row.timestamp.as_str()).collect()
}

// go: internal/db/settings_shared_reader_test.go::TestSettingsSharedForRequestHandsOutOneValue
// go: internal/db/settings_shared_reader_test.go::TestSettingsSharedForRequestIsFreshPerRequest
#[test]
fn request_memo_settings_are_shared_and_fresh_per_request() {
    let (_dir, repo) = setup();
    repo.db()
        .with(|conn| {
            conn.execute(
                "INSERT INTO settings(id,data) VALUES(1,?1) ON CONFLICT(id) DO UPDATE SET data=excluded.data",
                [r#"{"seatAttemptBudgetMs":10,"observabilityMode":"full"}"#],
            )
            .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
            Ok(())
        })
        .expect("seed settings row");
    let first_memo = busbar_db::repo::RequestMemo::new();
    let first = repo
        .settings_for_request(&first_memo)
        .expect("first request settings");
    assert_eq!(first.seat_attempt_budget_ms, 10);
    assert!(repo.settings_for_request(&first_memo).is_some());
    repo.db()
        .with(|conn| {
            conn.execute(
                "UPDATE settings SET data=?1 WHERE id=1",
                [r#"{"seatAttemptBudgetMs":99}"#],
            )
            .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
            Ok(())
        })
        .expect("update settings row");
    assert_eq!(
        repo.settings_for_request(&first_memo)
            .expect("memoized in-flight settings")
            .seat_attempt_budget_ms,
        10
    );
    assert_eq!(
        repo.settings_for_request(&busbar_db::repo::RequestMemo::new())
            .expect("next request settings")
            .seat_attempt_budget_ms,
        99
    );
}

// go: internal/db/usage_query_plan_test.go::TestUsageHistoryReadsUseTheTimestampIndex
// go: internal/db/portable_sql_test.go::TestPortableSQL
#[test]
fn usage_history_reads_use_timestamp_index() {
    let (_dir, repo) = setup();
    let plan = repo.db().with(|conn| {
        let queries = [
            ("SELECT id FROM usageHistory WHERE timestamp >= ? ORDER BY timestamp DESC", vec!["2026-03-01T01:00:00Z"]),
            ("SELECT id FROM usageHistory WHERE timestamp > ? AND timestamp <= ? ORDER BY timestamp ASC", vec!["2026-03-01T01:00:00Z", "2026-03-01T02:00:00Z"]),
            ("SELECT id FROM usageHistory ORDER BY timestamp DESC LIMIT ?", vec!["60"]),
        ];
        let mut plans = Vec::new();
        for (sql, args) in queries {
            let explain = format!("EXPLAIN QUERY PLAN {sql}");
            let mut statement = conn.prepare(&explain).map_err(|error| busbar_db::Error::Db(error.to_string()))?;
            let rows = statement.query_map(rusqlite::params_from_iter(args), |row| row.get::<_, String>(3)).map_err(|error| busbar_db::Error::Db(error.to_string()))?;
            plans.extend(rows.collect::<rusqlite::Result<Vec<_>>>().map_err(|error| busbar_db::Error::Db(error.to_string()))?);
        }
        Ok(plans)
    }).expect("explain history reads").join("\n");
    assert!(
        plan.contains("idx_uh_ts"),
        "usage history readers miss timestamp index: {plan}"
    );
    assert!(
        plan.lines().all(|line| !line.contains("SCAN usageHistory")
            || line.contains("USING INDEX")
            || line.contains("USING COVERING INDEX")),
        "usage history read scans ledger without an index: {plan}"
    );
}

// go: internal/db/usage_query_plan_test.go::TestUsageHistoryReadersOrderByTimestampNotInsertion
#[test]
fn usage_history_readers_order_by_timestamp_not_insertion() {
    let (_dir, repo) = setup();
    insert(&repo, "2026-03-01T00:00:00Z");
    insert(&repo, "2026-03-03T00:00:00Z");
    insert(&repo, "2026-03-02T00:00:00Z");
    let since = repo
        .get_usage_history_since("2026-02-28T00:00:00Z")
        .expect("read since");
    assert_eq!(
        timestamps(&since),
        [
            "2026-03-03T00:00:00Z",
            "2026-03-02T00:00:00Z",
            "2026-03-01T00:00:00Z"
        ]
    );
    let mut oldest_first = Vec::new();
    repo.for_each_usage_history_since("2026-03-02T00:00:00Z", |row| oldest_first.push(row))
        .expect("visit since");
    assert_eq!(
        timestamps(&oldest_first),
        ["2026-03-02T00:00:00Z", "2026-03-03T00:00:00Z"]
    );
    let recent = repo.get_recent_usage_history(2).expect("read recent");
    assert_eq!(
        timestamps(&recent),
        ["2026-03-03T00:00:00Z", "2026-03-02T00:00:00Z"]
    );
}
