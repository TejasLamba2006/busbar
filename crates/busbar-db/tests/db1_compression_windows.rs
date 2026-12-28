use busbar_db::{
    Db,
    repo::Repo,
    schema,
    usage::{CompressionAnalyticsRecord, UsageWindow},
};
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("db1-compression-window.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

fn insert(repo: &Repo, age_hours: i64, provider: &str, model: &str, saved: i64) {
    let timestamp = (chrono::Utc::now() - chrono::Duration::hours(age_hours)).to_rfc3339();
    repo.insert_compression_analytics(
        &CompressionAnalyticsRecord {
            timestamp,
            provider: provider.into(),
            model: model.into(),
            mode: "rtk".into(),
            original_tokens: 1000,
            compressed_tokens: 1000 - saved,
            tokens_saved: saved,
            duration_ms: 25,
            request_id: format!("{provider}-{model}-{age_hours}"),
            ..Default::default()
        },
        &|_, _| None,
    )
    .expect("seed compression analytics");
}

// go: internal/db/compression_analytics_test.go::TestCompressionAnalytics_SummaryHonoursWindow
#[test]
fn compression_summary_honours_window() {
    let (_dir, repo) = setup();
    insert(&repo, 2, "anthropic", "claude", 400);
    insert(&repo, 6, "openai", "gpt-4o", 150);
    insert(&repo, 72, "deepseek", "deepseek-chat", 900);
    let now = chrono::Utc::now();
    let day = repo
        .get_compression_analytics_summary(
            &UsageWindow::new(
                "24h",
                Some((now - chrono::Duration::hours(24)).to_rfc3339()),
            ),
            &|_, _| None,
        )
        .expect("day summary");
    assert_eq!((day.total_requests, day.total_tokens_saved), (2, 550));
    assert!(!day.by_provider.contains_key("deepseek"));
    assert!(!day.by_model.contains_key("deepseek-chat"));
    assert!(!day.trend.is_empty());
    let week = repo
        .get_compression_analytics_summary(
            &UsageWindow::new("7d", Some((now - chrono::Duration::days(7)).to_rfc3339())),
            &|_, _| None,
        )
        .expect("week summary");
    assert_eq!(week.total_requests, 3);
    let all = repo
        .get_compression_analytics_summary(&UsageWindow::new("all", None), &|_, _| None)
        .expect("all summary");
    assert_eq!(all.total_requests, 3);
    assert!(all.trend.is_empty());
}

// go: internal/db/compression_analytics_test.go::TestCompressionAnalytics_BackfillHonoursWindow
#[test]
fn compression_backfill_honours_window() {
    let (_dir, repo) = setup();
    for (age, provider, saved) in [(2, "anthropic", 400), (72, "openai", 900)] {
        let timestamp = (chrono::Utc::now() - chrono::Duration::hours(age)).to_rfc3339();
        let tokens = format!(r#"{{"saved_tokens":{saved},"saved_percent":40}}"#);
        repo.db().with(|conn| conn.execute("INSERT INTO usageHistory(timestamp,provider,model,promptTokens,completionTokens,tokens) VALUES(?,?, 'm',1000,200,?)", rusqlite::params![timestamp,provider,tokens]).map_err(|error| busbar_db::Error::Db(error.to_string())).map(|_| ())).expect("seed history");
    }
    let now = chrono::Utc::now();
    let day = repo
        .get_compression_analytics_summary(
            &UsageWindow::new(
                "24h",
                Some((now - chrono::Duration::hours(24)).to_rfc3339()),
            ),
            &|_, _| None,
        )
        .expect("day fallback");
    assert_eq!((day.total_requests, day.total_tokens_saved), (1, 400));
    assert!(!day.by_provider.contains_key("openai"));
    let week = repo
        .get_compression_analytics_summary(
            &UsageWindow::new("7d", Some((now - chrono::Duration::days(7)).to_rfc3339())),
            &|_, _| None,
        )
        .expect("week fallback");
    assert_eq!(week.total_requests, 2);
    let all = repo
        .get_compression_analytics_summary(&UsageWindow::new("all", None), &|_, _| None)
        .expect("all fallback");
    assert_eq!(all.total_requests, 2);
}
