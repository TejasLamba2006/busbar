use super::*;
use crate::repo::Repo;
use tempfile::tempdir;

fn setup() -> busbar_core::Result<(tempfile::TempDir, Repo)> {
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
    let mut streamed = Vec::new();
    repo.for_each_usage_history_chart_since("", |row| streamed.push(row))
        .expect("streamed chart query");
    assert_eq!(streamed.len(), 1);
    assert_eq!(streamed[0].model, "m");
    assert_eq!((streamed[0].prompt_tokens, streamed[0].completion_tokens), (50, 20));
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

#[test]
fn speed_numbers_are_read_once_and_follow_the_stored_requests() {
    let dir = tempfile::tempdir().unwrap();
    let db = crate::Db::open(dir.path().join("perf.sqlite")).unwrap();
    crate::schema::ensure_core_schema(&db).unwrap();
    let repo = Repo::new(db);
    let insert = |id: &str, data: &str| {
        repo.insert_request_detail(id, "openai", "gpt", "c", "success", data).unwrap();
    };
    for i in 0..60 {
        insert(&format!("r{i}"), r#"{"latency":{"ttft":100,"total":1100},"tokens":{"completion_tokens":50}}"#);
    }
    insert("broken", "{not json");
    insert("bare", "{}");
    assert_eq!(repo.get_model_tps_since(None).unwrap()["gpt (openai)"], 50.0);
    let latency = repo.get_model_latency().unwrap();
    assert_eq!((latency[0].ttft_ms, latency[0].total_ms, latency[0].samples), (100, 1100, 60));
    assert_eq!(repo.get_request_detail_perf().unwrap().len(), 62);

    // Once stored, the large JSON is not read again.
    repo.db().with(|c| c.execute("UPDATE requestDetails SET data='{}' WHERE id<>'r0'", []).db()).unwrap();
    assert_eq!(repo.get_model_latency().unwrap()[0].samples, 60);

    // A row Node Busbar adds is picked up, a deleted one no longer counts.
    insert("late", r#"{"latency":{"total":2000},"tokens":{"output_tokens":100}}"#);
    repo.db().with(|c| c.execute("DELETE FROM requestDetails WHERE id<>'late'", []).db()).unwrap();
    assert_eq!(repo.get_model_tps_since(None).unwrap()["gpt (openai)"], 50.0);
    assert_eq!(repo.get_model_latency().unwrap()[0].samples, 1);
    let kept: i64 = repo.db().with(|c| c.query_row("SELECT COUNT(*) FROM requestPerf", [], |r| r.get(0)).db()).unwrap();
    assert_eq!(kept, 1);
}

/// The query `get_usage_by_client_key_and_model_since` ran before `usageKeyHourly` existed.
fn key_usage_from_ledger(repo: &Repo, since: &str) -> Vec<UsageClientKeyModelRow> {
    const CACHED: &str = "CASE WHEN json_valid(tokens) THEN COALESCE(CAST(json_extract(tokens,'$.cached_tokens') AS INTEGER),CAST(json_extract(tokens,'$.cache_read_input_tokens') AS INTEGER),CAST(json_extract(tokens,'$.prompt_tokens_details.cached_tokens') AS INTEGER),CAST(json_extract(tokens,'$.input_tokens_details.cached_tokens') AS INTEGER),CAST(json_extract(tokens,'$.prompt_eval_cached_count') AS INTEGER),0) ELSE 0 END";
    const GROUP: &str = "COALESCE(apiKeyId,''),COALESCE(NULLIF(clientKey,''),apiKey,''),CASE WHEN COALESCE(clientKey,'')='' THEN 1 ELSE 0 END,COALESCE(provider,''),COALESCE(model,'')";
    repo.db().with(|c| {
        c.prepare(&format!("SELECT {GROUP},COUNT(*),SUM(CASE WHEN status NOT IN ('ok','success') AND status <> 'canceled' THEN 1 ELSE 0 END),COALESCE(SUM(promptTokens),0),COALESCE(SUM(completionTokens),0),COALESCE(SUM({CACHED}),0),COALESCE(SUM(cost),0),MAX(timestamp) FROM usageHistory WHERE timestamp >= ? GROUP BY {GROUP}")).db()?
            .query_map([since], |r| Ok(UsageClientKeyModelRow {
                api_key_id: r.get(0)?, caller_key: r.get(1)?, legacy: r.get::<_, i64>(2)? == 1, provider: r.get(3)?, model: r.get(4)?,
                requests: r.get(5)?, errors: r.get(6)?, prompt_tokens: r.get(7)?, completion_tokens: r.get(8)?, cached_tokens: r.get(9)?,
                cost: r.get(10)?, last_used: r.get(11)?,
            })).db()?
            .collect::<rusqlite::Result<Vec<_>>>().db()
    }).expect("ledger query")
}

/// `count` rows of every kind the ledger holds, three minutes apart from 2026-01-01T00:00Z on.
fn add_mixed_usage(repo: &Repo, start: usize, count: usize) {
    const TOKENS: [Option<&str>; 11] = [
        Some(r#"{"cached_tokens":7}"#), Some(r#"{"cache_read_input_tokens":11}"#), Some(r#"{"prompt_tokens_details":{"cached_tokens":13}}"#),
        Some(r#"{"input_tokens_details":{"cached_tokens":17}}"#), Some(r#"{"prompt_eval_cached_count":19}"#), Some(r#"{"cached_tokens":"23"}"#),
        Some(r#"{"cached_tokens":null,"cache_read_input_tokens":29}"#), Some("{}"), Some(""), Some("not json"), None,
    ];
    const STATUS: [Option<&str>; 5] = [Some("ok"), Some("success"), Some("error"), Some("canceled"), None];
    // apiKey, clientKey, apiKeyId: this version's rows, then the older ones without a client key.
    const KEYS: [(Option<&str>, Option<&str>, Option<&str>); 5] = [
        (Some("sk-ant-a***wxyz"), Some("sk-live1***aaaa"), Some("key-a")), (Some("sk-ant-a***wxyz"), Some("sk-live2***bbbb"), Some("")),
        (Some("sk-node-full-secret"), Some(""), Some("")), (Some("gsk_abcd***wxyz"), None, None), (None, None, None),
    ];
    let first = "2026-01-01T00:00:00Z".parse::<chrono::DateTime<Utc>>().unwrap();
    repo.db().with(|c| {
        let tx = c.unchecked_transaction().db()?;
        for i in start..start + count {
            let at = first + chrono::Duration::minutes(3 * i as i64);
            let form = if i % 3 == 0 { SecondsFormat::Millis } else { SecondsFormat::Secs };
            let (api_key, client_key, key_id) = KEYS[i % 5];
            tx.execute(
                "INSERT INTO usageHistory(timestamp,provider,model,apiKey,clientKey,apiKeyId,promptTokens,completionTokens,cost,status,tokens) VALUES(?,?,?,?,?,?,?,?,?,?,?)",
                rusqlite::params![at.to_rfc3339_opts(form, true), [Some("old-node"), Some("openai"), None][i % 3], [Some("a"), Some("b"), None, Some("")][i / 7 % 4],
                    api_key, client_key, key_id, (i % 13 != 0).then_some(i as i64 * 31 % 977), i as i64 % 41, (i % 17 != 0).then_some(i as f64 * 0.000_137 + 0.1), STATUS[i / 3 % 5], TOKENS[i % 11]],
            ).db()?;
        }
        tx.commit().db()
    }).expect("mixed usage");
}

#[test]
fn key_usage_equals_the_ledger_query_on_mixed_rows() {
    let (_dir, repo) = setup().expect("schema");
    let folded = || -> i64 { repo.db().with(|c| c.query_row("SELECT COALESCE(SUM(requests),0) FROM usageKeyHourly", [], |r| r.get(0)).db()).unwrap() };
    let check = |state: &str| {
        for since in ["", "2025", "2026-01-01T00:00:00Z", "2026-01-03T05:00:00Z", "2026-01-03T05:31:07Z", "2026-01-05T23:59:59Z", "2027-01-01T00:00:00Z"] {
            assert_eq!(repo.get_usage_by_client_key_and_model_since(since).unwrap(), key_usage_from_ledger(&repo, since), "{state}, since {since:?}");
        }
    };
    check("no rows");
    add_mixed_usage(&repo, 0, 2_300);
    check("nothing folded");
    assert!(!repo.fold_usage_key_hours().unwrap(), "less than a batch is left");
    assert_eq!(folded(), 2_000);
    check("partly folded");
    while folded() < 2_300 {
        repo.fold_usage_key_hours().unwrap();
    }
    check("folded");
    add_mixed_usage(&repo, 2_300, 40);
    // An hour that already has sums gets more rows.
    add_mixed_usage(&repo, 1_990, 15);
    check("new rows");
    repo.fold_usage_key_hours().unwrap();
    check("new rows folded");

    // Retention, cutting through an hour; a row that is not folded yet goes too.
    add_mixed_usage(&repo, 100, 1);
    repo.db().with(|c| c.execute("DELETE FROM usageHistory WHERE timestamp < '2026-01-02T03:20:00Z'", []).db()).unwrap();
    assert_eq!(folded(), 2_355 - 547);
    check("old rows pruned");

    let rename = |from: &str, to: &str| {
        repo.create_provider_node(from, Some("openai"), Some("Node"), &Default::default()).unwrap();
        repo.rename_provider_node(from, to).unwrap();
    };
    rename("old-node", "new-node");
    check("provider renamed");
    while repo.fold_usage_key_hours().unwrap() {}
    check("folded after the rename");
    assert!(repo.get_usage_by_client_key_and_model_since("").unwrap().iter().any(|row| row.provider == "new-node"));

    // The newest rows go: their sums must not hide the rows that get added next.
    repo.db().with(|c| c.execute("DELETE FROM usageHistory WHERE timestamp >= '2026-01-05T00:00:00Z'", []).db()).unwrap();
    check("new rows deleted");
    add_mixed_usage(&repo, 2_400, 60);
    repo.fold_usage_key_hours().unwrap();
    check("folded after the delete");
}
