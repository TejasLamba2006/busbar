use busbar_db::{Db, repo::Repo, schema, usage::UsageWindow};
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("usage.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

fn insert(
    repo: &Repo,
    provider: &str,
    model: &str,
    timestamp: &str,
    prompt: i64,
    completion: i64,
    tokens: &str,
) {
    repo.db().with(|conn| {
        conn.execute("INSERT INTO usageHistory(timestamp,provider,model,promptTokens,completionTokens,cost,status,tokens) VALUES(?1,?2,?3,?4,?5,0,'success',?6)", rusqlite::params![timestamp, provider, model, prompt, completion, tokens])
            .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
        Ok(())
    }).expect("insert usage row");
}

#[test]
fn test_get_usage_cache_hit_totals_since_counts_cached_and_uncached_rows() {
    let (_dir, repo) = setup();
    insert(
        &repo,
        "p",
        "m",
        "2026-01-01T00:00:00Z",
        1000,
        0,
        r#"{"prompt_tokens":1000,"cached_tokens":400,"cache_creation_input_tokens":100}"#,
    );
    insert(
        &repo,
        "p",
        "m",
        "2026-01-02T00:00:00Z",
        8,
        0,
        r#"{"prompt_tokens":8,"cache_read_input_tokens":263296,"cache_creation_input_tokens":0}"#,
    );
    insert(
        &repo,
        "p",
        "m",
        "2026-01-03T00:00:00Z",
        500,
        0,
        r#"{"prompt_tokens":500}"#,
    );
    assert_eq!(
        repo.get_usage_cache_hit_totals_since("2025-01-01T00:00:00Z")
            .expect("cache totals"),
        (263696, 264296)
    );
}

#[test]
fn test_get_usage_cache_hit_totals_since_no_cache_means_no_rate() {
    let (_dir, repo) = setup();
    insert(&repo, "p", "m", "2026-01-01T00:00:00Z", 100, 0, "{}");
    assert_eq!(
        repo.get_usage_cache_hit_totals_since("2025-01-01T00:00:00Z")
            .expect("cache totals"),
        (0, 0)
    );
}

#[test]
fn test_get_usage_cache_hit_totals_since_cache_only_input_is_not_a_hit() {
    let (_dir, repo) = setup();
    insert(
        &repo,
        "p",
        "m",
        "2026-01-01T00:00:00Z",
        0,
        5,
        r#"{"cached_tokens":40}"#,
    );
    assert_eq!(
        repo.get_usage_cache_hit_totals_since("2025-01-01T00:00:00Z")
            .expect("cache totals"),
        (0, 0)
    );
}

#[test]
fn test_get_usage_cache_hit_totals_since_cache_only_input_with_a_write_is_a_hit() {
    let (_dir, repo) = setup();
    insert(
        &repo,
        "p",
        "m",
        "2026-01-01T00:00:00Z",
        500,
        0,
        r#"{"cached_tokens":500,"cache_creation_input_tokens":500}"#,
    );
    assert_eq!(
        repo.get_usage_cache_hit_totals_since("2025-01-01T00:00:00Z")
            .expect("cache totals"),
        (500, 1000)
    );
}

#[test]
fn test_get_usage_cache_hit_totals_since_falls_back_to_the_tokens_prompt() {
    let (_dir, repo) = setup();
    insert(
        &repo,
        "p",
        "m",
        "2026-01-01T00:00:00Z",
        0,
        5,
        r#"{"prompt_tokens":100,"cached_tokens":40}"#,
    );
    assert_eq!(
        repo.get_usage_cache_hit_totals_since("2025-01-01T00:00:00Z")
            .expect("cache totals"),
        (40, 100)
    );
}

#[test]
fn test_get_usage_top_model_since_picks_the_heaviest_model() {
    let (_dir, repo) = setup();
    insert(
        &repo,
        "anthropic",
        "claude-opus-4-6",
        "2026-01-01T00:00:00Z",
        1000,
        0,
        "{}",
    );
    insert(
        &repo,
        "anthropic",
        "claude-opus-4-6",
        "2026-01-02T00:00:00Z",
        500,
        0,
        "{}",
    );
    insert(
        &repo,
        "openai",
        "gpt-5.5",
        "2026-01-03T00:00:00Z",
        200,
        0,
        "{}",
    );
    assert_eq!(
        repo.get_usage_top_model_since("2025-01-01T00:00:00Z")
            .expect("top model"),
        Some(("anthropic".into(), "claude-opus-4-6".into(), 1500))
    );
}

#[test]
fn test_get_usage_top_model_since_no_traffic_has_no_top_model() {
    let (_dir, repo) = setup();
    assert!(
        repo.get_usage_top_model_since("2025-01-01T00:00:00Z")
            .expect("no top model")
            .is_none()
    );
}

#[test]
fn test_get_prompt_cache_metrics_empty_db() {
    let (_dir, repo) = setup();
    let metrics = repo
        .get_prompt_cache_metrics(&UsageWindow::new("all", None))
        .expect("metrics");
    assert_eq!(metrics.total_requests, 0);
    assert_eq!(metrics.total_cached_tokens, 0);
}
