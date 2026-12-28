use busbar_db::{Db, repo::Repo, schema};
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("request-detail-period.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

fn insert(repo: &Repo, id: &str, timestamp: &str, latency: i64, completion: i64) {
    let data = format!(
        r#"{{"latency":{{"total":{latency}}},"tokens":{{"completion_tokens":{completion}}}}}"#
    );
    repo.db().with(|conn| {
        conn.execute("INSERT INTO requestDetails(id,timestamp,provider,model,status,data) VALUES(?1,?2,'openai','gpt-5.5','success',?3)", rusqlite::params![id, timestamp, data])
            .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
        Ok(())
    }).expect("insert request detail");
}

// go: internal/db/usage_details_period_test.go::TestGetRequestDetailsPagedWindowsByTimestamp
#[test]
fn request_details_page_and_total_follow_timestamp_window() {
    let (_dir, repo) = setup();
    insert(&repo, "req-old", "2026-03-01T00:00:00Z", 10, 1);
    insert(&repo, "req-mid", "2026-03-02T00:00:00Z", 20, 2);
    insert(&repo, "req-new", "2026-03-03T00:00:00Z", 30, 3);
    for (since, limit, expected_ids, expected_total) in [
        (None, 50, vec!["req-new", "req-mid", "req-old"], 3),
        (
            Some("2026-03-02T00:00:00Z"),
            50,
            vec!["req-new", "req-mid"],
            2,
        ),
        (Some("2026-03-02T00:00:00Z"), 1, vec!["req-new"], 2),
        (Some("2026-04-01T00:00:00Z"), 50, vec![], 0),
    ] {
        let (rows, total) = repo
            .get_request_details_paged(limit, 0, since)
            .expect("page details");
        assert_eq!(total, expected_total);
        assert_eq!(
            rows.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(),
            expected_ids
        );
    }
}
