use busbar_db::{Db, repo::Repo, schema, usage::UsageHistoryWrite};
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("db1-run-tag.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

// go: internal/db/usage_by_run_test.go::TestUsageByRunTagReturnsExactlyTheTaggedRows
#[test]
fn usage_by_run_tag_returns_exact_rows() {
    let (_dir, repo) = setup();
    let tokens = r#"{"prompt_tokens":100,"completion_tokens":50,"cached_tokens":20,"cache_creation_input_tokens":7,"reasoning_tokens":5}"#;
    for (index, tag) in ["lane-1/run-42", "lane-1/run-42", "lane-1/run-43", ""]
        .into_iter()
        .enumerate()
    {
        repo.insert_usage_history(&UsageHistoryWrite {
            provider: "openai".into(),
            model: format!("gpt-probe-{}", char::from(b'a' + index as u8)),
            connection_id: "conn-1".into(),
            endpoint: "/v1/chat/completions".into(),
            prompt_tokens: 100,
            completion_tokens: 50,
            cost: 0.021,
            status: "success".into(),
            tokens: tokens.into(),
            session_tag: tag.into(),
            ..Default::default()
        })
        .expect("write history");
    }
    let rows = repo
        .get_usage_by_run_tag("lane-1/run-42")
        .expect("read run");
    assert_eq!(rows.len(), 2);
    assert_eq!(
        (rows[0].model.as_str(), rows[1].model.as_str()),
        ("gpt-probe-b", "gpt-probe-a")
    );
    assert_eq!(
        (
            rows[0].provider.as_str(),
            rows[0].tokens_input,
            rows[0].tokens_output
        ),
        ("openai", 100, 50)
    );
    assert_eq!(
        (
            rows[0].tokens_cache_read,
            rows[0].tokens_cache_creation,
            rows[0].tokens_reasoning
        ),
        (20, 7, 5)
    );
    assert_eq!(rows[0].amount_usd, 0.021);
    assert!(!rows[0].request_id.is_empty() && !rows[0].timestamp.is_empty());
    let sibling = repo
        .get_usage_by_run_tag("lane-1/run-43")
        .expect("read sibling run");
    assert_eq!(sibling.len(), 1);
    assert_eq!(sibling[0].model, "gpt-probe-c");
    assert!(repo.get_usage_by_run_tag("").expect("empty run").is_empty());
}

// go: internal/db/usage_by_run_test.go::TestUsageByRunUnknownTagIsEmpty
#[test]
fn usage_by_run_unknown_tag_is_empty() {
    let (_dir, repo) = setup();
    assert!(
        repo.get_usage_by_run_tag(&"x".repeat(256))
            .expect("unknown run")
            .is_empty()
    );
}
