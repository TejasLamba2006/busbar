use busbar_db::{
    Db,
    repo::{CreateApiKeyParams, Repo},
    schema,
};
use serde_json::Value;
use std::time::Duration;
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("usage-retention-parity.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

// go: internal/db/usage_retention_test.go::TestPruneRequestDetails_CancelledContextStops
#[test]
fn prune_request_details_canceled_context_rolls_back() {
    let (_dir, repo) = setup();
    for index in 0..20 {
        insert_detail(&repo, &format!("req-{index}"), chrono::Duration::days(400));
    }
    let cancelled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    assert!(
        repo.prune_request_details_with_context(
            &cancelled,
            Duration::from_secs(30 * 24 * 3600),
            500_000
        )
        .is_err()
    );
    assert_eq!(row_count(&repo, "requestDetails"), 20);
}

fn insert_detail(repo: &Repo, id: &str, age: chrono::Duration) {
    let timestamp = (chrono::Utc::now() - age).to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    repo.db().with(|conn| {
        conn.execute(
            "INSERT INTO requestDetails(id,timestamp,provider,model,connectionId,status,data) VALUES(?1,?2,'openai','gpt-5.5','conn-1','success','{}')",
            rusqlite::params![id, timestamp],
        )
        .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
        Ok(())
    }).expect("insert request detail");
}

fn insert_ledger(
    repo: &Repo,
    id: i64,
    client: &str,
    api_key: &str,
    prompt: i64,
    completion: i64,
    age: chrono::Duration,
) {
    let timestamp = (chrono::Utc::now() - age).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    repo.db().with(|conn| {
        conn.execute(
            "INSERT INTO usageHistory(id,timestamp,provider,model,connectionId,apiKey,clientKey,endpoint,promptTokens,completionTokens,cost,status,tokens,meta) VALUES(?1,?2,'openai','gpt-4o','conn-1',?3,?4,'/v1/chat/completions',?5,?6,0.01,'success','{}','')",
            rusqlite::params![id, timestamp, api_key, client, prompt, completion],
        )
        .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
        Ok(())
    }).expect("insert usage history");
}

fn row_count(repo: &Repo, table: &str) -> i64 {
    repo.db()
        .with(|conn| {
            conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .map_err(|error| busbar_db::Error::Db(error.to_string()))
        })
        .expect("count rows")
}

fn create_key(repo: &Repo, id: &str, key: &str) {
    repo.create_api_key(CreateApiKeyParams {
        id: id.into(),
        key: key.into(),
        name: Some(id.into()),
        machine_id: None,
        key_display: None,
        token_quota: 0,
        context_limit: 0,
    })
    .expect("create API key");
}

// go: internal/db/usage_retention_test.go::TestPruneRequestDetails_KeepsRecentDropsOld
#[test]
fn prune_request_details_keeps_recent_drops_old() {
    let (_dir, repo) = setup();
    let hour = chrono::Duration::hours(1);
    insert_detail(&repo, "fresh", hour);
    insert_detail(&repo, "edge", chrono::Duration::days(29));
    insert_detail(&repo, "stale", chrono::Duration::days(31));
    insert_detail(&repo, "ancient", chrono::Duration::days(400));
    let result = repo
        .prune_request_details(Duration::from_secs(30 * 24 * 3600), 500_000)
        .expect("prune details");
    assert_eq!(result.by_age, 2);
    assert_eq!(row_count(&repo, "requestDetails"), 2);
    let surviving = repo
        .db()
        .with(|conn| {
            let mut statement = conn
                .prepare("SELECT id FROM requestDetails ORDER BY timestamp DESC")
                .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
            let rows = statement
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(|error| busbar_db::Error::Db(error.to_string()))
        })
        .expect("read surviving details");
    assert_eq!(surviving, ["fresh", "edge"]);
}

// go: internal/db/usage_retention_test.go::TestPruneRequestDetails_NeverTouchesTheLedger
#[test]
fn prune_request_details_never_touches_ledger() {
    let (_dir, repo) = setup();
    insert_ledger(
        &repo,
        1,
        "client",
        "upstream",
        1,
        1,
        chrono::Duration::days(400),
    );
    insert_ledger(
        &repo,
        2,
        "client",
        "upstream",
        1,
        1,
        chrono::Duration::hours(1),
    );
    insert_detail(&repo, "stale", chrono::Duration::days(400));
    repo.prune_request_details(Duration::from_secs(30 * 24 * 3600), 500_000)
        .expect("prune details");
    assert_eq!(row_count(&repo, "usageHistory"), 2);
    assert_eq!(row_count(&repo, "requestDetails"), 0);
}

// go: internal/db/usage_retention_test.go::TestPruneRequestDetails_EnforcesRowCeiling
#[test]
fn prune_request_details_enforces_row_ceiling() {
    let (_dir, repo) = setup();
    let now = chrono::Utc::now();
    for index in 0..507 {
        let timestamp = (now - chrono::Duration::seconds(index))
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let id = format!("req-{index:07}");
        repo.db().with(|conn| {
            conn.execute("INSERT INTO requestDetails(id,timestamp,provider,model,connectionId,status,data) VALUES(?1,?2,'openai','gpt-5.5','conn-1','success','{}')", rusqlite::params![id, timestamp])
                .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
            Ok(())
        }).expect("seed request detail");
    }
    let result = repo
        .prune_request_details(Duration::from_secs(365 * 24 * 3600), 500)
        .expect("prune by size");
    assert_eq!(result.by_age, 0);
    assert_eq!(result.by_size, 7);
    assert_eq!(row_count(&repo, "requestDetails"), 500);
    let oldest: String = repo
        .db()
        .with(|conn| {
            conn.query_row(
                "SELECT id FROM requestDetails ORDER BY timestamp ASC LIMIT 1",
                [],
                |row| row.get(0),
            )
            .map_err(|error| busbar_db::Error::Db(error.to_string()))
        })
        .expect("oldest survivor");
    let newest: String = repo
        .db()
        .with(|conn| {
            conn.query_row(
                "SELECT id FROM requestDetails ORDER BY timestamp DESC LIMIT 1",
                [],
                |row| row.get(0),
            )
            .map_err(|error| busbar_db::Error::Db(error.to_string()))
        })
        .expect("newest survivor");
    assert_eq!(oldest, "req-0000499");
    assert_eq!(newest, "req-0000000");
}

// go: internal/db/usage_retention_test.go::TestPruneRequestDetails_NothingToDoIsSilent
#[test]
fn prune_request_details_nothing_to_do_is_silent() {
    let (_dir, repo) = setup();
    insert_detail(&repo, "fresh", chrono::Duration::hours(1));
    let result = repo
        .prune_request_details(Duration::from_secs(30 * 24 * 3600), 500_000)
        .expect("prune fresh details");
    assert_eq!(result.total(), 0);
    assert_eq!(row_count(&repo, "requestDetails"), 1);
}

// go: internal/db/usage_retention_test.go::TestPruneRequestDetails_RejectsBadInput
#[test]
fn prune_request_details_rejects_bad_input() {
    let (_dir, repo) = setup();
    assert!(repo.prune_request_details(Duration::ZERO, 500_000).is_err());
    assert!(
        repo.prune_request_details(Duration::from_secs(u64::MAX), 500_000)
            .is_err()
    );
}

// go: internal/db/usage_retention_ledger_test.go::TestCountExpiredUsageHistory_MatchesActualPrune
#[test]
fn count_expired_usage_history_matches_prune() {
    let (_dir, repo) = setup();
    insert_ledger(
        &repo,
        1,
        "client",
        "cred",
        10,
        0,
        chrono::Duration::days(50),
    );
    insert_ledger(
        &repo,
        2,
        "client",
        "cred",
        20,
        0,
        chrono::Duration::days(40),
    );
    insert_ledger(
        &repo,
        3,
        "client",
        "cred",
        30,
        0,
        chrono::Duration::hours(1),
    );
    let (count, cutoff) = repo
        .count_expired_usage_history(Duration::from_secs(30 * 24 * 3600))
        .expect("count old rows");
    assert_eq!(count, 2);
    assert!(!cutoff.is_empty());
    assert_eq!(row_count(&repo, "usageHistory"), 3);
    let result = repo
        .prune_usage_history(Duration::from_secs(30 * 24 * 3600))
        .expect("prune old rows");
    assert_eq!(result.rows as i64, count);
}

// go: internal/db/usage_retention_rollup_test.go::TestRollupUsageHistoryBeforeDate_AggregatesAndPersists
#[test]
fn rollup_usage_history_aggregates_and_persists() {
    let (_dir, repo) = setup();
    for (id, timestamp, provider, model, prompt, completion, cost) in [
        (
            1,
            "2026-01-15T10:00:00Z",
            "openai",
            "gpt-4o",
            100,
            50,
            0.002,
        ),
        (
            2,
            "2026-01-15T11:00:00Z",
            "anthropic",
            "claude-3-5-sonnet",
            200,
            100,
            0.005,
        ),
        (
            3,
            "2026-01-16T14:00:00Z",
            "openai",
            "gpt-4o",
            300,
            150,
            0.006,
        ),
        (4, "2099-01-01T00:00:00Z", "openai", "gpt-4o", 50, 25, 0.001),
    ] {
        repo.db().with(|conn| {
            conn.execute("INSERT INTO usageHistory(id,timestamp,provider,model,connectionId,apiKey,endpoint,promptTokens,completionTokens,cost,status,tokens,meta) VALUES(?1,?2,?3,?4,'conn-1','sk-test','/v1/chat/completions',?5,?6,?7,'success','{}','')", rusqlite::params![id, timestamp, provider, model, prompt, completion, cost])
                .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
            Ok(())
        }).expect("seed rollup row");
    }
    let result = repo
        .prune_usage_history(Duration::from_secs(30 * 24 * 3600))
        .expect("prune old usage");
    assert_eq!(result.rows, 3);
    let first: Value = serde_json::from_str(
        &repo
            .get_usage_daily("2026-01-15")
            .expect("read first daily")
            .expect("daily summary exists"),
    )
    .expect("parse first daily");
    assert_eq!(first["requests"], 2);
    assert_eq!(first["promptTokens"], 300);
    assert_eq!(first["completionTokens"], 150);
    let second: Value = serde_json::from_str(
        &repo
            .get_usage_daily("2026-01-16")
            .expect("read second daily")
            .expect("daily summary exists"),
    )
    .expect("parse second daily");
    assert_eq!(second["requests"], 1);
    assert_eq!(second["promptTokens"], 300);
    assert_eq!(row_count(&repo, "usageHistory"), 1);
}

// go: internal/db/usage_retention_rollup_test.go::TestRollupUsageHistoryBeforeDate_DoesNotDoubleExistingDaily
#[test]
fn rollup_does_not_double_existing_daily_summary() {
    let (_dir, repo) = setup();
    repo.upsert_usage_daily(
        "2026-01-15",
        r#"{"requests":5,"promptTokens":100,"completionTokens":40,"cachedTokens":10,"cost":0.01}"#,
    )
    .expect("seed existing daily summary");
    for (id, timestamp, prompt, completion) in [
        (1, "2026-01-15T10:00:00Z", 100, 50),
        (2, "2026-01-15T11:00:00Z", 200, 100),
        (3, "2026-01-16T14:00:00Z", 300, 150),
    ] {
        repo.db().with(|conn| {
            conn.execute("INSERT INTO usageHistory(id,timestamp,provider,model,connectionId,apiKey,endpoint,promptTokens,completionTokens,cost,status,tokens,meta) VALUES(?1,?2,'openai','gpt-4o','conn-1','sk-test','/v1/chat/completions',?3,?4,0.01,'success','{}','')", rusqlite::params![id, timestamp, prompt, completion])
                .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
            Ok(())
        }).expect("seed raw history");
    }
    let result = repo
        .prune_usage_history(Duration::from_secs(30 * 24 * 3600))
        .expect("prune old usage");
    assert_eq!(result.rows, 3);
    let first: Value = serde_json::from_str(
        &repo
            .get_usage_daily("2026-01-15")
            .expect("read first daily")
            .expect("summary exists"),
    )
    .expect("parse existing summary");
    assert_eq!(first["requests"], 5);
    assert_eq!(first["promptTokens"], 100);
    let second: Value = serde_json::from_str(
        &repo
            .get_usage_daily("2026-01-16")
            .expect("read second daily")
            .expect("summary exists"),
    )
    .expect("parse rolled summary");
    assert_eq!(second["requests"], 1);
    assert_eq!(second["promptTokens"], 300);
    assert_eq!(row_count(&repo, "usageHistory"), 0);
}

// go: internal/db/usage_retention_ledger_test.go::TestPruneUsageHistory_SpendInvariant
#[test]
fn prune_usage_history_preserves_key_spend() {
    let (_dir, repo) = setup();
    let raw = "sk-client-secret-alpha-998877";
    let masked = "sk-clien***8877";
    create_key(&repo, "key-1", raw);
    insert_ledger(
        &repo,
        1,
        masked,
        "upstream-cred",
        300,
        50,
        chrono::Duration::days(100),
    );
    insert_ledger(
        &repo,
        2,
        masked,
        "upstream-cred",
        100,
        25,
        chrono::Duration::days(40),
    );
    insert_ledger(
        &repo,
        3,
        masked,
        "upstream-cred",
        40,
        10,
        chrono::Duration::days(2),
    );
    insert_ledger(
        &repo,
        4,
        "other-client",
        "upstream-cred",
        1000,
        500,
        chrono::Duration::days(50),
    );
    let before = repo
        .get_api_key_token_usage(raw)
        .expect("usage before pruning");
    assert_eq!(before, 525);
    let result = repo
        .prune_usage_history(Duration::from_secs(30 * 24 * 3600))
        .expect("prune usage history");
    assert_eq!(result.rows, 3);
    assert_eq!(result.carried_tokens, 475);
    assert_eq!(
        repo.get_api_key_token_usage(raw)
            .expect("usage after pruning"),
        before
    );
    assert_eq!(
        repo.get_api_key_token_usage_by_id("key-1")
            .expect("usage by key ID"),
        before
    );
    assert_eq!(row_count(&repo, "usageHistory"), 1);
}

// go: internal/db/usage_retention_ledger_test.go::TestPruneUsageHistory_ResetExcludesPreResetSpend
#[test]
fn prune_usage_history_does_not_carry_pre_reset_spend() {
    let (_dir, repo) = setup();
    let raw = "sk-reset-test-key-12345678";
    let masked = "sk-reset***5678";
    create_key(&repo, "key-r", raw);
    insert_ledger(
        &repo,
        1,
        masked,
        "cred",
        500,
        100,
        chrono::Duration::days(50),
    );
    assert_eq!(repo.reset_api_key_quota("key-r").expect("reset key"), 1);
    insert_ledger(&repo, 2, masked, "cred", 20, 5, chrono::Duration::days(40));
    insert_ledger(&repo, 3, masked, "cred", 10, 2, chrono::Duration::days(1));
    let before = repo
        .get_api_key_token_usage(raw)
        .expect("usage before prune");
    assert_eq!(before, 37);
    let result = repo
        .prune_usage_history(Duration::from_secs(30 * 24 * 3600))
        .expect("prune history");
    assert_eq!(result.rows, 2);
    assert_eq!(result.carried_tokens, 25);
    assert_eq!(
        repo.get_api_key_token_usage(raw)
            .expect("usage after prune"),
        before
    );
}

// go: internal/db/usage_retention_ledger_test.go::TestPruneUsageHistory_ResetClearsCarryover
#[test]
fn prune_usage_history_reset_clears_carryover() {
    let (_dir, repo) = setup();
    let raw = "sk-carryover-reset-test";
    create_key(&repo, "key-c", raw);
    insert_ledger(
        &repo,
        10,
        "sk-carry***test",
        "cred",
        400,
        100,
        chrono::Duration::days(60),
    );
    repo.prune_usage_history(Duration::from_secs(30 * 24 * 3600))
        .expect("prune into carryover");
    assert_eq!(
        repo.get_api_key_token_usage(raw)
            .expect("usage from carryover"),
        500
    );
    repo.reset_api_key_quota("key-c").expect("reset quota");
    assert_eq!(
        repo.get_api_key_token_usage(raw)
            .expect("usage after reset"),
        0
    );
    let carry = repo
        .db()
        .with(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM usageLedgerCarryover WHERE keyId='key-c'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .map_err(|error| busbar_db::Error::Db(error.to_string()))
        })
        .expect("count carryover");
    assert_eq!(carry, 0);
}

// go: internal/db/usage_retention_ledger_test.go::TestPruneUsageHistory_ChunkBoundaries
#[test]
fn prune_usage_history_preserves_chunk_boundaries() {
    let (_dir, repo) = setup();
    let raw = "sk-chunk-key-1";
    create_key(&repo, "key-chunk", raw);
    for id in 1..=8 {
        insert_ledger(
            &repo,
            id,
            "sk-chunk***ey-1",
            "cred",
            10,
            0,
            chrono::Duration::days(40),
        );
    }
    for id in 9..=10 {
        insert_ledger(
            &repo,
            id,
            "sk-chunk***ey-1",
            "cred",
            5,
            0,
            chrono::Duration::hours(1),
        );
    }
    let result = repo
        .prune_usage_history(Duration::from_secs(30 * 24 * 3600))
        .expect("prune history");
    assert_eq!(result.rows, 8);
    assert_eq!(result.carried_tokens, 80);
    assert_eq!(
        repo.get_api_key_token_usage(raw)
            .expect("usage with carryover"),
        90
    );
    assert_eq!(row_count(&repo, "usageHistory"), 2);
}

// go: internal/db/usage_retention_ledger_test.go::TestPruneUsageHistory_QueryPlan
#[test]
fn prune_usage_history_uses_rowid_seek_or_index() {
    let (_dir, repo) = setup();
    for id in 1..=10 {
        insert_ledger(
            &repo,
            id,
            "client",
            "cred",
            10,
            5,
            chrono::Duration::hours(id),
        );
    }
    let plan = repo.db().with(|conn| {
        let mut statement = conn.prepare("EXPLAIN QUERY PLAN SELECT id,COALESCE(clientKey,''),COALESCE(apiKey,''),CAST(COALESCE(promptTokens,0) AS INTEGER)+CAST(COALESCE(completionTokens,0) AS INTEGER) FROM usageHistory WHERE id>? AND timestamp<? ORDER BY id LIMIT ?")
            .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
        let rows = statement.query_map(rusqlite::params![0, "2099-01-01T00:00:00Z", 5], |row| row.get::<_, String>(3))
            .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(|error| busbar_db::Error::Db(error.to_string()))
    }).expect("explain retention chunk query").join(" | ");
    assert!(
        !plan.contains("SCAN usageHistory") || plan.contains("USING"),
        "unindexed full table scan: {plan}"
    );
}

// go: internal/db/usage_retention_ledger_test.go::TestDatabaseStats_ReportsUsageBounds
#[test]
fn database_stats_report_usage_bounds() {
    let (_dir, repo) = setup();
    insert_ledger(
        &repo,
        1,
        "client",
        "cred",
        10,
        0,
        chrono::Duration::days(10),
    );
    insert_ledger(
        &repo,
        2,
        "client",
        "cred",
        10,
        0,
        chrono::Duration::hours(1),
    );
    let stats = repo.get_database_stats().expect("database stats");
    assert_eq!(stats.usage_history_count, 2);
    let bounds = repo
        .db()
        .with(|conn| {
            conn.query_row(
                "SELECT MIN(timestamp),MAX(timestamp) FROM usageHistory",
                [],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .map_err(|error| busbar_db::Error::Db(error.to_string()))
        })
        .expect("read expected bounds");
    assert_eq!(stats.usage_history_oldest_timestamp, bounds.0);
    assert_eq!(stats.usage_history_newest_timestamp, bounds.1);
}
