use busbar_db::{
    Db,
    repo::Repo,
    schema,
    usage::{CompressionAnalyticsRecord, UsageBundleWrite},
};

fn setup() -> (tempfile::TempDir, std::path::PathBuf, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let path = dir.path().join("rowsc-compression.sqlite");
    let db = Db::open(&path).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, path, Repo::new(db))
}

fn saved_usd(path: &std::path::Path, request_id: &str) -> f64 {
    rusqlite::Connection::open(path)
        .expect("open raw")
        .query_row(
            "SELECT estimatedUsdSaved FROM compressionAnalytics WHERE requestId=?",
            [request_id],
            |row| row.get(0),
        )
        .expect("compression row")
}

// The live usage write (not only InsertCompressionAnalytics) values saved tokens like Go
// `Repo.InsertCompressionAnalytics`: no dollar figure from the caller means table rate, else $3/1M.
#[test]
fn live_usage_write_values_saved_tokens() {
    let (_dir, path, repo) = setup();
    let record = |request_id: &str, usd: f64| CompressionAnalyticsRecord {
        provider: "no-such-provider".into(),
        model: "no-such-model".into(),
        tokens_saved: 2_000_000,
        request_id: request_id.into(),
        estimated_usd_saved: usd,
        ..Default::default()
    };
    for (id, usd) in [("valued", 0.0), ("given", 1.25)] {
        repo.write_usage_bundle(&UsageBundleWrite {
            compression: Some(record(id, usd)),
            ..Default::default()
        })
        .expect("write bundle");
    }
    assert_eq!(saved_usd(&path, "valued"), 6.0);
    assert_eq!(saved_usd(&path, "given"), 1.25);
}
