use busbar_db::{
    Db,
    repo::Repo,
    schema,
    usage::{CompressionAnalyticsRecord, UsageWindow},
};
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("db1-compression-backfill.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

// go: internal/db/compression_analytics_test.go::TestBackfillCompressionAnalytics
#[test]
fn backfill_compression_analytics() {
    let (_dir, repo) = setup();
    let rows = [
        (
            "req-c1",
            r#"{"id":"req-c1","latency":{"total":40},"tokens":{"original_input_tokens":1000,"compressed_input_tokens":600,"saved_tokens":400,"prompt_tokens":600,"completion_tokens":100},"request":{"messages":[{"role":"system","content":"terse caveman style active"}]}}"#,
        ),
        (
            "req-a2",
            r#"{"id":"req-a2","latency":{"total":35},"tokens":{"original_input_tokens":800,"compressed_input_tokens":500,"saved_tokens":300,"prompt_tokens":500,"completion_tokens":150},"request":{"messages":[{"role":"system","content":"I have ADHD — action-first output"}]}}"#,
        ),
        (
            "req-r3",
            r#"{"id":"req-r3","latency":{"total":20},"tokens":{"original_input_tokens":500,"compressed_input_tokens":350,"saved_tokens":150,"prompt_tokens":350,"completion_tokens":50},"request":{"messages":[{"role":"user","content":"git diff"}]}}"#,
        ),
        (
            "req-n4",
            r#"{"id":"req-n4","latency":{"total":15},"tokens":{"prompt_tokens":200,"completion_tokens":50,"saved_tokens":0},"request":{"messages":[{"role":"user","content":"hello"}]}}"#,
        ),
    ];
    for (index, (id, data)) in rows.iter().enumerate() {
        let provider = if index == 1 || index == 3 {
            "openai"
        } else {
            "anthropic"
        };
        let model = if index == 1 || index == 3 {
            "gpt-4o"
        } else {
            "claude-3-5"
        };
        repo.db().with(|conn| conn.execute("INSERT INTO requestDetails(id,timestamp,provider,model,connectionId,status,data) VALUES(?,? ,?,?,'conn','success',?)", rusqlite::params![id,format!("2026-10-06T0{}:00:00Z",index+1),provider,model,data]).map_err(|error| busbar_db::Error::Db(error.to_string())).map(|_| ())).expect("seed detail");
    }
    busbar_db::usage::backfill_compression_analytics(&repo, &|_: &str, _: &str| None)
        .expect("backfill");
    let count: i64 = repo
        .db()
        .with(|conn| {
            conn.query_row("SELECT COUNT(*) FROM compressionAnalytics", [], |row| {
                row.get(0)
            })
            .map_err(|error| busbar_db::Error::Db(error.to_string()))
        })
        .expect("count analytics");
    assert_eq!(count, 3);
    for (id, expected) in [
        ("req-c1", "stacked"),
        ("req-a2", "stacked"),
        ("req-r3", "rtk"),
    ] {
        let got: String = repo
            .db()
            .with(|conn| {
                conn.query_row(
                    "SELECT mode FROM compressionAnalytics WHERE requestId=?",
                    [id],
                    |row| row.get(0),
                )
                .map_err(|error| busbar_db::Error::Db(error.to_string()))
            })
            .expect("read mode");
        assert_eq!(got, expected);
    }
    busbar_db::usage::backfill_compression_analytics(&repo, &|_: &str, _: &str| None)
        .expect("idempotent backfill");
    let count_after: i64 = repo
        .db()
        .with(|conn| {
            conn.query_row("SELECT COUNT(*) FROM compressionAnalytics", [], |row| {
                row.get(0)
            })
            .map_err(|error| busbar_db::Error::Db(error.to_string()))
        })
        .expect("count after backfill");
    assert_eq!(count_after, 3);
}

// go: internal/db/compression_analytics_test.go::TestCompressionAnalytics_SummarySurfacesRowErrors
#[test]
fn compression_summary_surfaces_row_errors() {
    let (_dir, repo) = setup();
    repo.insert_compression_analytics(
        &CompressionAnalyticsRecord {
            timestamp: "2026-01-01T00:00:00Z".into(),
            provider: "anthropic".into(),
            mode: "rtk".into(),
            original_tokens: 1000,
            compressed_tokens: 600,
            tokens_saved: 400,
            request_id: "req-good".into(),
            ..Default::default()
        },
        &|_: &str, _: &str| None,
    )
    .expect("insert valid row");
    repo.db().with(|conn| conn.execute("INSERT INTO compressionAnalytics(timestamp,mode,originalTokens,compressedTokens,tokensSaved,requestId) VALUES('2026-01-01T00:00:01Z','rtk',100,50,'not-a-number','req-corrupt')", []).map_err(|error| busbar_db::Error::Db(error.to_string())).map(|_| ())).expect("insert unreadable counter");
    let result = repo
        .get_compression_analytics_summary(&UsageWindow::new("all", None), &|_: &str, _: &str| {
            None
        });
    assert!(result.is_err(), "corrupt ledger counter must return error");
}
