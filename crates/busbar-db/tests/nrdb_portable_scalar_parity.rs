use busbar_db::{Db, repo::Repo, schema};
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("portable-scalars.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

fn exec(repo: &Repo, sql: &str, params: impl rusqlite::Params) {
    repo.db()
        .with(|conn| {
            conn.execute(sql, params)
                .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
            Ok(())
        })
        .expect("execute fixture SQL");
}

// go: internal/db/pg_portable_scalar_sqlite_test.go::TestResolveConnectionRoutingByPrefixCaseInsensitiveName
// go: internal/db/pg_portable_scalar_sqlite_test.go::TestProviderActiveStatusInactiveProviderOnly
#[test]
fn connection_name_routing_and_provider_active_status_are_case_insensitive() {
    let (_dir, repo) = setup();
    for (id, provider, name, active) in [
        ("conn-1", "openai", "OpenAI Main", 1),
        ("conn-2", "openai", "openai backup", 0),
        ("conn-3", "anthropic", "Anthropic Prod", 1),
        ("conn-4", "gemini", "Gemini Only", 0),
        ("conn-5", "deepseek", "Mixed Case Node", 1),
    ] {
        exec(
            &repo,
            "INSERT INTO providerConnections(id,provider,authType,name,email,priority,isActive,data,createdAt,updatedAt) VALUES(?1,?2,'api_key',?3,'',1,?4,'{}','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z')",
            rusqlite::params![id, provider, name, active],
        );
    }
    for prefix in [
        "openai main",
        "OpenAI Main",
        "anthropic prod",
        "MIXED CASE NODE",
        "Mixed-Case-Node",
    ] {
        let (provider, id) = repo
            .resolve_connection_routing_by_prefix(prefix, None)
            .expect("routing");
        assert!(!provider.is_empty() && !id.is_empty(), "prefix {prefix}");
    }
    let (provider, id) = repo
        .resolve_connection_routing_by_prefix("mixed-case-NODE", None)
        .expect("normalized name routing");
    assert_eq!(provider, "deepseek");
    assert!(!id.is_empty());
    assert!(
        repo.resolve_connection_routing_by_prefix("openai backup", None)
            .is_none()
    );
    assert_eq!(
        repo.resolve_connection_routing_by_prefix("conn-3", None),
        Some(("anthropic".into(), "conn-3".into()))
    );
    let status = repo.provider_active_status().expect("provider status");
    assert_eq!(status.get("openai"), Some(&true));
    assert_eq!(status.get("anthropic"), Some(&true));
    assert_eq!(status.get("gemini"), Some(&false));
    assert!(!status.contains_key("nosuchprovider"));
}

// go: internal/db/pg_portable_scalar_sqlite_test.go::TestGetUsageCacheHitTotalsSinceCacheHitRate
// go: internal/db/pg_portable_scalar_sqlite_test.go::TestGetUsageCacheHitTotalsSinceDenominatorTakesLarger
#[test]
fn usage_cache_hit_denominator_handles_cache_writes_and_cache_only_row() {
    let (_dir, repo) = setup();
    exec(
        &repo,
        "INSERT INTO usageHistory(timestamp,provider,model,promptTokens,tokens) VALUES('2026-01-02T03:04:05Z','openai','gpt-4',100,'{\"cached_tokens\":40,\"cache_creation_input_tokens\":0}')",
        [],
    );
    exec(
        &repo,
        "INSERT INTO usageHistory(timestamp,provider,model,promptTokens,tokens) VALUES('2026-01-02T03:04:05Z','openai','gpt-4',0,'{\"cached_tokens\":30,\"prompt_tokens\":30}')",
        [],
    );
    let (hit, total) = repo
        .get_usage_cache_hit_totals_since("2000-01-01T00:00:00Z")
        .expect("cache KPI");
    assert_eq!((hit, total), (40, 100));

    let (_dir, larger) = setup();
    exec(
        &larger,
        "INSERT INTO usageHistory(timestamp,provider,model,promptTokens,tokens) VALUES('2026-01-02T03:04:05Z','openai','gpt-4',20,'{\"cached_tokens\":40,\"cache_creation_input_tokens\":5}')",
        [],
    );
    let (hit, total) = larger
        .get_usage_cache_hit_totals_since("2000-01-01T00:00:00Z")
        .expect("cache KPI denominator");
    assert_eq!((hit, total), (40, 45));
}

// go: internal/db/pg_portable_scalar_sqlite_test.go::TestCachedTokensShapesCoerceWithoutError
#[test]
fn cached_token_shapes_coerce_without_error() {
    let (_dir, repo) = setup();
    let shapes = [
        (r#"{"cached_tokens":40}"#, 40),
        (r#"{"cache_read_input_tokens":40}"#, 80),
        (r#"{"prompt_tokens_details":{"cached_tokens":12}}"#, 92),
        (r#"{"input_tokens_details":{"cached_tokens":7}}"#, 99),
        (r#"{"prompt_eval_cached_count":9}"#, 108),
        (r#"{"cached_tokens":true}"#, 109),
        (r#"{"cached_tokens":"38abc"}"#, 147),
        (r#"{"cached_tokens":"junk"}"#, 147),
        ("not json at all", 147),
    ];
    for (index, (tokens, expected)) in shapes.iter().enumerate() {
        exec(
            &repo,
            "INSERT INTO usageHistory(timestamp,provider,model,promptTokens,tokens,apiKey) VALUES('2026-01-02T03:04:05Z','openai','gpt-4',100,?1,?2)",
            rusqlite::params![tokens, format!("k{index}")],
        );
        let rows = repo
            .get_usage_group_by_client_key_since("2000-01-01T00:00:00Z")
            .expect("client usage group");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].cached_tokens, *expected);
    }
}

// go: internal/db/pg_portable_scalar_sqlite_test.go::TestRequestDetailsCoerceJSONScalarShapes
#[test]
fn request_detail_json_scalars_coerce_for_listing_and_latency() {
    let (_dir, repo) = setup();
    exec(
        &repo,
        "INSERT INTO requestDetails(id,timestamp,provider,model,status,data) VALUES('rd-1','2026-01-02T03:04:05Z','openai','gpt-4','success','{\"latency\":{\"ttft\":120,\"total\":800},\"tokens\":{\"completion_tokens\":40},\"cost\":0.5}')",
        [],
    );
    exec(
        &repo,
        "INSERT INTO requestDetails(id,timestamp,provider,model,status,data) VALUES('rd-2','2026-01-02T03:05:05Z','openai','gpt-4','success','{\"latency\":{\"ttft\":true,\"total\":\"38abc\"},\"tokens\":{\"completion_tokens\":\"junk\"},\"cost\":\"bad\"}')",
        [],
    );
    let (page, total) = repo
        .get_request_details_paged(50, 0, None)
        .expect("detail page");
    assert_eq!(total, 2);
    assert_eq!(page.len(), 2);
    assert_eq!(
        page.iter()
            .find(|row| row.id == "rd-1")
            .expect("rd-1")
            .latency_total,
        800
    );
    assert_eq!(
        page.iter()
            .find(|row| row.id == "rd-2")
            .expect("rd-2")
            .latency_total,
        38
    );
    assert_eq!(
        repo.get_request_detail_perf()
            .expect("detail performance")
            .len(),
        2
    );
    assert!(repo.get_model_tps_since(None).is_ok());
}

// go: internal/db/pg_portable_scalar_sqlite_test.go::TestBackfillCompressionAnalyticsCoercesJunkCounters
#[test]
fn compression_backfill_coerces_legacy_json_counters() {
    let (_dir, repo) = setup();
    exec(
        &repo,
        "INSERT INTO usageHistory(timestamp,provider,model,promptTokens,tokens) VALUES('2026-01-02T03:04:05Z','openai','gpt-4',100,'{\"saved_tokens\":40,\"saved_percent\":12.5,\"original_input_tokens\":100,\"compressed_input_tokens\":60}')",
        [],
    );
    exec(
        &repo,
        "INSERT INTO usageHistory(timestamp,provider,model,promptTokens,tokens) VALUES('2026-01-02T03:05:05Z','openai','gpt-4',50,'{\"saved_tokens\":true,\"saved_percent\":\"junk\",\"original_input_tokens\":\"80abc\",\"compressed_input_tokens\":10}')",
        [],
    );
    exec(
        &repo,
        "DELETE FROM _meta WHERE key='migration_compression_backfill_done'",
        [],
    );
    busbar_db::usage::backfill_compression_analytics(&repo, &|_, _| None)
        .expect("backfill compression analytics");
    let total = repo.db().with(|conn| conn.query_row("SELECT COALESCE(SUM(actualTotalTokens),0) FROM compressionAnalytics WHERE provider='openai'", [], |row| row.get::<_, i64>(0)).map_err(|error| busbar_db::Error::Db(error.to_string()))).expect("read total");
    assert_eq!(total, 150);
}

// go: internal/db/pg_portable_scalar_sqlite_test.go::TestCompressionAnalyticsSummaryTopSaversRequestID
#[test]
fn compression_analytics_top_saver_includes_numeric_request_id() {
    let (_dir, repo) = setup();
    exec(
        &repo,
        "INSERT INTO usageHistory(timestamp,provider,model,promptTokens,tokens) VALUES('2026-01-02T03:04:05Z','openai','gpt-4',100,'{\"saved_tokens\":40,\"saved_percent\":12.5,\"original_input_tokens\":100,\"compressed_input_tokens\":60}')",
        [],
    );
    let summary = repo
        .get_compression_analytics_summary(&busbar_db::usage::UsageWindow::default(), &|_, _| None)
        .expect("compression summary");
    assert_eq!(summary.top_savers.len(), 1);
    assert!(!summary.top_savers[0].request_id.is_empty());
    assert_eq!(summary.top_savers[0].tokens_saved, 40);
}
