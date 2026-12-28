use busbar_db::{Db, repo::Repo, schema};
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("client-key-usage.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

// go: internal/db/usage_client_key_test.go::TestUsageGroupByClientKeyQueryPlan
#[test]
fn client_key_usage_group_query_uses_timestamp_index() {
    let (_dir, repo) = setup();
    let plan = repo.db().with(|conn| {
        let mut statement = conn.prepare("EXPLAIN QUERY PLAN SELECT COALESCE(clientKey,''),COUNT(*) FROM usageHistory WHERE timestamp >= ? GROUP BY COALESCE(clientKey,'')")
            .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
        let rows = statement.query_map(["2026-01-01T00:00:00Z"], |row| row.get::<_, String>(3))
            .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(|error| busbar_db::Error::Db(error.to_string()))
    }).expect("explain client-key usage query").join("\n");
    assert!(
        plan.contains("idx_uh_ts"),
        "client key read misses timestamp index: {plan}"
    );
    assert!(
        !plan.contains("SCAN usageHistory"),
        "client key read scans ledger: {plan}"
    );
}

// go: internal/db/usage_client_key_test.go::TestUsageGroupByClientKeyReadsTheCachedTokens
#[test]
fn client_key_usage_reads_cached_tokens_by_precedence() {
    let (_dir, repo) = setup();
    let cases = [
        (r#"{"cached_tokens":400}"#, 400),
        (r#"{"cache_read_input_tokens":350}"#, 350),
        (r#"{"prompt_tokens_details":{"cached_tokens":300}}"#, 300),
        (r#"{"input_tokens_details":{"cached_tokens":250}}"#, 250),
        (r#"{"prompt_eval_cached_count":200}"#, 200),
        (r#"{"cached_tokens":0,"cache_read_input_tokens":900}"#, 0),
        (r#"{"other":1}"#, 0),
        ("not json", 0),
    ];
    for (index, (tokens, _)) in cases.iter().enumerate() {
        let key = format!("sk-client-{}", char::from(b'a' + index as u8));
        repo.db().with(|conn| {
            conn.execute("INSERT INTO usageHistory(timestamp,provider,model,promptTokens,completionTokens,clientKey,tokens) VALUES('2026-01-02T00:00:00Z','p','m',10,5,?1,?2)", rusqlite::params![key,tokens])
                .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
            Ok(())
        }).expect("seed client usage row");
    }
    let rows = repo
        .get_usage_group_by_client_key_since("2026-01-01T00:00:00Z")
        .expect("group client usage");
    assert_eq!(rows.len(), cases.len());
    for (index, (_, expected)) in cases.iter().enumerate() {
        let key = format!("sk-client-{}", char::from(b'a' + index as u8));
        let row = rows
            .iter()
            .find(|row| row.client_key == key)
            .expect("client group");
        assert_eq!(
            row.cached_tokens, *expected,
            "cached token extraction for {key}"
        );
    }
}
