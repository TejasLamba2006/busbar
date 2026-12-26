use super::*;
use crate::repo::Repo;
use tempfile::tempdir;

fn setup() -> nr_core::Result<(tempfile::TempDir, Repo)> {
    let dir = tempdir()?;
    let db = crate::Db::open(dir.path().join("usage.sqlite"))?;
    crate::schema::ensure_core_schema(&db)?;
    Ok((dir, Repo::new(db)))
}

#[test]
fn usage_write_read_analytics_roundtrip() {
    let (_dir, repo) = setup().expect("schema");
    let id = repo
        .insert_usage_history(&UsageHistoryWrite {
            provider: "p".into(),
            model: "m".into(),
            prompt_tokens: 50,
            completion_tokens: 20,
            tokens: r#"{"cached_tokens":10,"cache_creation_input_tokens":5}"#.into(),
            status: "success".into(),
            ..Default::default()
        })
        .expect("insert");
    assert!(id > 0);
    let rows = repo.get_recent_usage_history(10).expect("history");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].prompt_tokens, 50);
    let cache = repo
        .get_prompt_cache_metrics_with_pricing(&UsageWindow::default(), |_, _| Some((3.0, 0.3)))
        .expect("cache metrics");
    assert_eq!(cache.total_requests, 1);
    assert_eq!(cache.total_cached_tokens, 10);
    assert_eq!(cache.total_cache_creation_tokens, 5);
}

#[test]
fn compression_insert_and_summary_price_callback() {
    let (_dir, repo) = setup().expect("schema");
    let price = |provider: &str, model: &str| (provider == "p" && model == "m").then_some(4.0);
    repo.insert_compression_analytics(
        &CompressionAnalyticsRecord {
            provider: "p".into(),
            model: "m".into(),
            original_tokens: 1000,
            compressed_tokens: 500,
            tokens_saved: 500,
            duration_ms: 10,
            ..Default::default()
        },
        &price,
    )
    .expect("insert analytics");
    let summary = repo
        .get_compression_analytics_summary(&UsageWindow::default(), &price)
        .expect("summary");
    assert_eq!(summary.total_requests, 1);
    assert_eq!(summary.total_tokens_saved, 500);
    assert_eq!(summary.by_provider["p"].tokens_saved, 500);
    assert_eq!(summary.top_savers[0].estimated_usd, 0.0);
}

#[test]
fn eval_suite_roundtrip() {
    let (_dir, repo) = setup().expect("schema");
    let suite = EvalSuite {
        id: "suite".into(),
        name: "My suite".into(),
        cases: vec![EvalCase {
            name: "case".into(),
            input: EvalCaseInput {
                messages: vec![EvalMessage {
                    role: "user".into(),
                    content: "hello".into(),
                }],
                ..Default::default()
            },
            expected: EvalCaseExpected {
                strategy: "contains".into(),
                value: "hello".into(),
            },
            ..Default::default()
        }],
        ..Default::default()
    };
    let saved = repo.save_custom_eval_suite(suite).expect("save");
    assert_eq!(saved.cases.len(), 1);
    assert_eq!(
        repo.get_custom_eval_suite("suite")
            .expect("get")
            .expect("suite")
            .cases[0]
            .expected
            .value,
        "hello"
    );
}

// go: internal/handlerutil/handlerutil_test.go::TestMaskAPIKey
#[test]
fn mask_api_key_keeps_head_and_tail_and_trims() {
    assert_eq!(mask_api_key("short"), "***");
    assert_eq!(mask_api_key("12345678"), "***");
    let masked = mask_api_key("sk-machine1234567890abcdef");
    assert!(
        masked.starts_with("sk-machi") && masked.ends_with("cdef") && masked.contains("***"),
        "{masked}"
    );
    assert_eq!(
        mask_api_key("  sk-machine1234567890abcdef  "),
        masked,
        "matches the trimmed key"
    );
}

// go: internal/handlerutil/utf8mask_test.go::TestMaskAPIKeyStaysValidUTF8
#[test]
fn mask_api_key_cuts_on_characters_not_bytes() {
    for (key, want) in [
        ("sk-machineid-abcdef", "sk-machi***cdef"),
        ("short", "***"),
        ("sk-machineid-abcdef😀z", "sk-machi***ef😀z"),
        ("日本語の接続名abcdefghijklmnop", "日本語の接続名a***mnop"),
    ] {
        assert_eq!(mask_api_key(key), want, "{key}");
    }
}

#[test]
fn tags_are_stored_and_a_legacy_table_gains_the_column() {
    let dir = tempdir().expect("dir");
    let db = crate::Db::open(dir.path().join("legacy.sqlite")).expect("open");
    // The Node-era shape: no clientKey, sessionTag or tags columns.
    db.with(|c| {
        c.execute_batch(
            "CREATE TABLE usageHistory(id INTEGER PRIMARY KEY AUTOINCREMENT,timestamp TEXT,provider TEXT,model TEXT,connectionId TEXT,apiKey TEXT,endpoint TEXT,promptTokens INTEGER,completionTokens INTEGER,cost REAL,status TEXT,tokens TEXT,meta TEXT)",
        )
        .expect("legacy table");
        Ok(())
    })
    .expect("with");
    crate::schema::ensure_core_schema(&db).expect("schema");
    let repo = Repo::new(db);
    let row = |tags: &str| UsageHistoryWrite {
        provider: "p".into(),
        model: "m".into(),
        api_key: "k".into(),
        prompt_tokens: 1_000_000,
        cost: 1.0,
        tags: tags.into(),
        ..Default::default()
    };
    repo.insert_usage_history(&row("team-a,prod")).expect("tagged");
    repo.insert_usage_history(&row("")).expect("untagged");
    let spend = repo
        .spend_for_key_tag_since("k", "team-a", "")
        .expect("tag spend");
    assert_eq!(spend.micros, 1_000_000);
    assert_eq!(repo.spend_for_key_tag_since("k", "prod", "").expect("spend").micros, 1_000_000);
    assert_eq!(repo.spend_for_key_tag_since("k", "team", "").expect("spend").micros, 0);
}

#[test]
fn every_usage_row_counts_toward_busbars_lifetime_total() {
    let (_dir, repo) = setup().expect("schema");
    let lifetime = || {
        repo.db()
            .with(|conn| {
                use crate::SqlExt;
                conn.query_row("SELECT value FROM _meta WHERE key='totalRequestsLifetime'", [], |row| row.get::<_, String>(0)).db()
            })
            .ok()
    };
    repo.insert_usage_history(&UsageHistoryWrite::default()).expect("first");
    assert_eq!(lifetime().as_deref(), Some("1"));
    // A database Busbar wrote already holds a total; it carries on from there.
    repo.db()
        .with(|conn| {
            use crate::SqlExt;
            conn.execute("UPDATE _meta SET value='41' WHERE key='totalRequestsLifetime'", []).db().map(|_| ())
        })
        .expect("busbar total");
    repo.write_usage_bundle(&UsageBundleWrite::default()).expect("bundle");
    assert_eq!(lifetime().as_deref(), Some("42"));
}
