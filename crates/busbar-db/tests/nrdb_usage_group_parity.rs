use busbar_db::{Db, repo::Repo, schema};
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("usage-groups.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

#[allow(clippy::too_many_arguments)] // one argument per seeded column keeps each fixture row on one line
fn insert_usage(
    repo: &Repo,
    provider: &str,
    model: &str,
    status: &str,
    prompt: i64,
    completion: i64,
    cost: f64,
    tokens: &str,
) {
    repo.db().with(|conn| {
        conn.execute("INSERT INTO usageHistory(timestamp,provider,model,connectionId,apiKey,clientKey,endpoint,promptTokens,completionTokens,cost,status,tokens) VALUES('2026-12-24T10:00:00Z',?1,?2,'conn','sk','client','/v1',?3,?4,?5,?6,?7)", rusqlite::params![provider, model, prompt, completion, cost, status, tokens])
            .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
        Ok(())
    }).expect("insert usage");
}

// go: internal/db/usage_group_fold_test.go::TestFoldUsageGroupByProviderMatchesQuery
#[test]
fn fold_usage_group_by_provider_matches_query() {
    let (_dir, repo) = setup();
    for row in [
        ("deepseek", "deepseek-chat", "success", 100, 50, 0.01),
        ("deepseek", "deepseek-chat", "error", 200, 60, 0.02),
        ("deepseek", "deepseek-reasoner", "success", 300, 70, 0.03),
        ("openai", "gpt-5", "success", 400, 80, 0.04),
        ("openai", "openai", "success", 500, 90, 0.05),
    ] {
        insert_usage(&repo, row.0, row.1, row.2, row.3, row.4, row.5, "{}");
    }
    let model_rows = repo
        .get_usage_group_by_model_since("2026-12-24T00:00:00Z")
        .expect("group by model");
    let provider_rows = repo
        .get_usage_group_by_provider_since("2026-12-24T00:00:00Z")
        .expect("group by provider");
    let folded = Repo::fold_usage_group_by_provider(&model_rows);
    assert_eq!(folded.len(), provider_rows.len());
    for expected in provider_rows {
        let actual = folded
            .iter()
            .find(|row| row.provider == expected.provider)
            .expect("provider folded");
        assert_eq!(actual.requests, expected.requests);
        assert_eq!(actual.errors, expected.errors);
        assert_eq!(actual.prompt_tokens, expected.prompt_tokens);
        assert_eq!(actual.completion_tokens, expected.completion_tokens);
        assert_eq!(actual.last_used, expected.last_used);
        assert_eq!(actual.model, "");
        assert!((actual.cost - expected.cost).abs() < 1e-9);
    }
}

// go: internal/db/usage_group_fold_test.go::TestTopUsageGroupByTokensMatchesQuery
#[test]
fn top_usage_group_by_tokens_matches_query() {
    let (_dir, repo) = setup();
    for row in [
        ("zeta", "m-small", 100, 20),
        ("alpha", "m-tie", 400, 100),
        ("beta", "m-tie", 450, 50),
        ("alpha", "m-zero", 0, 0),
    ] {
        insert_usage(&repo, row.0, row.1, "success", row.2, row.3, 0.01, "{}");
    }
    let rows = repo
        .get_usage_group_by_model_since("2026-12-24T00:00:00Z")
        .expect("group by model");
    let folded = Repo::top_usage_group_by_tokens(&rows);
    let queried = repo
        .get_usage_top_model_since("2026-12-24T00:00:00Z")
        .expect("top model query");
    assert_eq!(folded, queried);
    assert_eq!(folded, Some(("alpha".into(), "m-tie".into(), 500)));
}

// go: internal/db/usage_group_fold_test.go::TestTopUsageGroupByTokensEmpty
#[test]
fn top_usage_group_by_tokens_empty() {
    assert_eq!(Repo::top_usage_group_by_tokens(&[]), None);
}

// go: internal/db/usage_group_canceled_test.go::TestUsageGroupExcludesCanceledFromErrors
#[test]
fn usage_groups_exclude_canceled_from_errors() {
    let (_dir, repo) = setup();
    for status in ["ok", "success", "error", "canceled"] {
        insert_usage(&repo, "openai", "gpt-5", status, 10, 5, 0.001, "{}");
    }
    let rows = repo
        .get_usage_group_by_provider_since("")
        .expect("provider usage groups");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].requests, 4);
    assert_eq!(rows[0].errors, 1);
}

// go: internal/db/usage_latency_test.go::TestGetModelLatencyEmptyRing
#[test]
fn get_model_latency_empty_ring() {
    let (_dir, repo) = setup();
    assert!(
        repo.get_model_latency()
            .expect("empty model latency")
            .is_empty()
    );
}
