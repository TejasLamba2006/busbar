use busbar_db::{
    Db,
    repo::Repo,
    schema,
    usage::{CompressionAnalyticsRecord, UsageWindow},
};
use rusqlite::OptionalExtension;
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("db1-compression.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

// go: internal/db/compression_analytics_rtk_categories_test.go::TestCompressionAnalytics_RTKCategoryCountsRoundTrip

// go: internal/db/compression_analytics_test.go::TestCompressionAnalytics_InsertAndSummary
#[test]
fn compression_analytics_insert_and_summary() {
    let (_dir, repo) = setup();
    let price = |_: &str, _: &str| Some(3.0);
    for record in [
        CompressionAnalyticsRecord {
            timestamp: "2026-01-01T00:00:00Z".into(),
            provider: "anthropic".into(),
            mode: "rtk".into(),
            original_tokens: 1000,
            compressed_tokens: 600,
            tokens_saved: 400,
            duration_ms: 30,
            request_id: "req-1".into(),
            actual_prompt_tokens: 600,
            actual_completion_tokens: 200,
            actual_total_tokens: 800,
            ..Default::default()
        },
        CompressionAnalyticsRecord {
            timestamp: "2026-01-01T00:00:00Z".into(),
            provider: "openai".into(),
            mode: "caveman".into(),
            original_tokens: 500,
            compressed_tokens: 350,
            tokens_saved: 150,
            duration_ms: 20,
            request_id: "req-2".into(),
            actual_prompt_tokens: 350,
            actual_completion_tokens: 100,
            actual_total_tokens: 450,
            ..Default::default()
        },
    ] {
        repo.insert_compression_analytics(&record, &price)
            .expect("insert analytics");
    }
    let summary = repo
        .get_compression_analytics_summary(&UsageWindow::new("all", None), &|_: &str, _: &str| None)
        .expect("summary");
    assert_eq!(
        (summary.total_requests, summary.total_tokens_saved),
        (2, 550)
    );
    assert!((35.0..=35.0).contains(&summary.avg_savings_pct));
    assert_eq!(summary.by_mode["rtk"].tokens_saved, 400);
    assert_eq!(summary.by_mode["caveman"].tokens_saved, 150);
    assert_eq!(summary.by_provider["anthropic"].tokens_saved, 400);
    assert_eq!(summary.real_usage.requests_with_receipts, 2);
    assert_eq!(summary.real_usage.prompt_tokens, 950);
    assert_eq!(summary.roi_tokens_per_ms, 0.0);
    assert_eq!(summary.top_savers.len(), 2);
    assert_eq!(summary.top_savers[0].tokens_saved, 400);
}

// go: internal/db/compression_analytics_test.go::TestCompressionAnalytics_UsageHistoryBackfill
#[test]
fn compression_analytics_usage_history_backfill() {
    let (_dir, repo) = setup();
    for _ in 0..3 {
        repo.db().with(|conn| conn.execute("INSERT INTO usageHistory(timestamp,provider,model,promptTokens,completionTokens,tokens) VALUES('2026-01-01T00:00:00Z','anthropic','claude-3-5',600,200,'{\"original_input_tokens\":1000,\"compressed_input_tokens\":600,\"saved_tokens\":400,\"saved_percent\":40}')", []).map_err(|error| busbar_db::Error::Db(error.to_string())).map(|_| ())).expect("seed history");
    }
    let summary = repo
        .get_compression_analytics_summary(&UsageWindow::new("all", None), &|_: &str, _: &str| None)
        .expect("backfill summary");
    assert_eq!(
        (
            summary.total_requests,
            summary.total_tokens_saved,
            summary.avg_savings_pct
        ),
        (3, 1200, 40.0)
    );
}

// go: internal/db/compression_analytics_test.go::TestBackfillCompressionAnalytics_FailureLeavesRetryable
#[test]
fn compression_backfill_failure_leaves_retryable() {
    let (_dir, repo) = setup();
    repo.db().with(|conn| {
        conn.execute("INSERT INTO requestDetails(id,timestamp,provider,model,connectionId,status,data) VALUES('req-f1','2026-10-06T01:00:00Z','anthropic','claude-3-5','conn-1','success',?)", [r#"{"id":"req-f1","latency":{"total":40},"tokens":{"original_input_tokens":1000,"compressed_input_tokens":600,"saved_tokens":400,"prompt_tokens":600,"completion_tokens":100},"request":{"messages":[{"role":"user","content":"hello"}]}}"#]).map_err(|error| busbar_db::Error::Db(error.to_string()))?;
        conn.execute_batch("CREATE TRIGGER fail_ca_insert BEFORE INSERT ON compressionAnalytics BEGIN SELECT RAISE(ABORT, 'simulated write failure'); END;").map_err(|error| busbar_db::Error::Db(error.to_string()))
    }).expect("seed row and failure trigger");
    assert!(busbar_db::usage::backfill_compression_analytics(&repo, &|_: &str, _: &str| None).is_err());
    let done = repo
        .db()
        .with(|conn| {
            conn.query_row(
                "SELECT value FROM _meta WHERE key='migration_compression_backfill_done'",
                [],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(|error| busbar_db::Error::Db(error.to_string()))
        })
        .expect("read failed marker");
    assert!(done.is_none());
    repo.db()
        .with(|conn| {
            conn.execute_batch("DROP TRIGGER fail_ca_insert")
                .map_err(|error| busbar_db::Error::Db(error.to_string()))
        })
        .expect("remove trigger");
    busbar_db::usage::backfill_compression_analytics(&repo, &|_: &str, _: &str| None)
        .expect("retry backfill");
    let done = repo
        .db()
        .with(|conn| {
            conn.query_row(
                "SELECT value FROM _meta WHERE key='migration_compression_backfill_done'",
                [],
                |row| row.get::<_, String>(0),
            )
            .map_err(|error| busbar_db::Error::Db(error.to_string()))
        })
        .expect("read success marker");
    assert_eq!(done, "true");
}
// go: internal/db/compression_analytics_rtk_categories_test.go::TestCompressionAnalytics_RTKCategoryCountsRoundTrip
#[test]
fn compression_analytics_rtk_category_counts_round_trip() {
    let (_dir, repo) = setup();
    repo.insert_compression_analytics(
        &CompressionAnalyticsRecord {
            timestamp: "2026-01-01T00:00:00Z".into(),
            provider: "anthropic".into(),
            model: "claude-sonnet-4".into(),
            mode: "rtk".into(),
            original_tokens: 1000,
            compressed_tokens: 700,
            tokens_saved: 300,
            duration_ms: 30,
            request_id: "req-rtk-1".into(),
            rtk_category_counts: r#"{"git":{"count":2,"tokensSaved":180,"compressedOutputs":2},"test":{"count":1,"tokensSaved":120,"compressedOutputs":1}}"#.into(),
            ..Default::default()
        },
        &|_, _| None,
    ).expect("insert analytics");
    let summary = repo
        .get_compression_analytics_summary(&UsageWindow::new("all", None), &|_, _| None)
        .expect("read summary");
    assert_eq!(summary.by_rtk_category["git"].count, 2);
    assert_eq!(summary.by_rtk_category["git"].tokens_saved, 180);
    assert_eq!(summary.by_rtk_category["git"].compressed_outputs, 2);
    assert_eq!(summary.by_rtk_category["test"].tokens_saved, 120);
}
