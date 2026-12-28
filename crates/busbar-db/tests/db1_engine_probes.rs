use busbar_db::{
    Db,
    repo::{AuditFilter, CreateApiKeyParams, Repo},
    schema,
};
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("db1-engine-probes.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

// go: internal/db/engine_probes_differential_test.go::TestRenameProviderNodeCarriesReferences
#[test]
fn rename_provider_node_carries_references() {
    let (_dir, repo) = setup();
    let node = serde_json::json!({"prefix":"nara","apiType":"openai-compatible","baseUrl":"https://nara.test"}).as_object().expect("node data").clone();
    repo.create_provider_node("node-a", Some("openai-compatible"), Some("Node A"), &node)
        .expect("create node");
    repo.create_provider_connection(
        "conn-a",
        "node-a",
        "apikey",
        "conn",
        Some(1),
        &serde_json::Map::new(),
    )
    .expect("create connection");
    repo.set_kv(
        "customModels",
        "node-a|model|llm",
        r#"{"providerAlias":"node-a","id":"model","type":"llm"}"#,
    )
    .expect("seed custom model reference");
    repo.save_combo("combo-a", "combo-a", None, r#"["node-a/model"]"#, "")
        .expect("seed combo reference");
    let history_timestamp = chrono::Utc::now().to_rfc3339();
    repo.db().with(|conn| {
        conn.execute("INSERT INTO usageHistory(timestamp,provider,model,connectionId,apiKey,clientKey,endpoint,promptTokens,completionTokens,cost,status,tokens,meta) VALUES(?, 'node-a','model','conn-a','key','key','/v1',1,2,0,'success','{}','')", [&history_timestamp])
            .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
        conn.execute("INSERT INTO requestDetails(id,timestamp,provider,model,connectionId,status,data) VALUES('req-a',?,'node-a','model','conn-a','success','{}')", [&history_timestamp])
            .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
        Ok(())
    }).expect("seed history and detail references");
    repo.rename_provider_node("node-a", "node-renamed")
        .expect("rename node");
    assert!(
        repo.get_provider_node_by_id("node-renamed")
            .expect("read renamed node")
            .is_some()
    );
    assert!(
        repo.get_provider_connection_by_id("conn-a")
            .expect("read connection")
            .is_some()
    );
    let usage_provider: String = repo
        .db()
        .with(|conn| {
            conn.query_row(
                "SELECT provider FROM usageHistory WHERE model='model'",
                [],
                |row| row.get(0),
            )
            .map_err(|error| busbar_db::Error::Db(error.to_string()))
        })
        .expect("read usage provider");
    let detail_provider: String = repo
        .db()
        .with(|conn| {
            conn.query_row(
                "SELECT provider FROM requestDetails WHERE id='req-a'",
                [],
                |row| row.get(0),
            )
            .map_err(|error| busbar_db::Error::Db(error.to_string()))
        })
        .expect("read detail provider");
    assert_eq!(usage_provider, "node-renamed");
    assert_eq!(detail_provider, "node-renamed");
    let custom = repo
        .get_kv("customModels", "node-renamed|model|llm")
        .expect("read renamed custom model");
    assert!(custom.contains("node-renamed"));
    assert_eq!(
        repo.get_combo_by_id("combo-a")
            .expect("read combo")
            .expect("combo")
            .models,
        r#"["node-renamed/model"]"#
    );
}

// go: internal/db/engine_probes_differential_test.go::TestPlansTableProbeAnswersOnBothEngines
#[test]
fn plans_table_probe_answers_on_both_engines() {
    let (_dir, repo) = setup();
    let exists: bool = repo
        .db()
        .with(|conn| {
            conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='plans')",
                [],
                |row| row.get(0),
            )
            .map_err(|error| busbar_db::Error::Db(error.to_string()))
        })
        .expect("probe plans table");
    assert!(exists);
}

// go: internal/db/engine_probes_differential_test.go::TestDefaultPlanResolvesForKeyOnBothEngines
#[test]
fn default_plan_resolves_for_key_on_both_engines() {
    let (_dir, repo) = setup();
    repo.create_api_key(CreateApiKeyParams {
        id: "key-plan".into(),
        key: "sk-plan".into(),
        name: None,
        machine_id: None,
        key_display: None,
        token_quota: 0,
        context_limit: 0,
    })
    .expect("create key");
    let plan = repo
        .get_plan("default")
        .expect("read default plan")
        .expect("default seeded");
    assert_eq!(plan.id, "default");
}

// go: internal/db/engine_probes_differential_test.go::TestRequestDetailLoopWarningArrayPath
#[test]
fn request_detail_loop_warning_array_path() {
    let (_dir, repo) = setup();
    repo.insert_request_detail(
        "loop-warning",
        "p",
        "m",
        "c",
        "success",
        r#"{"loopWarning":["warn"]}"#,
    )
    .expect("insert detail");
    let (rows, total) = repo
        .get_request_details_paged(10, 0, None)
        .expect("read details");
    assert_eq!(total, 1);
    assert_eq!(rows[0].loop_warning, r#"["warn"]"#);
}

// go: internal/db/engine_probes_differential_test.go::TestAuditQueryCaseFoldsOnBothEngines
#[test]
fn audit_query_case_folds_on_both_engines() {
    let (_dir, repo) = setup();
    let result = repo.audit().list(&AuditFilter {
        action: "LOGIN".into(),
        ..Default::default()
    });
    assert!(result.expect("case-folded audit query").is_empty());
}

// go: internal/db/engine_probes_differential_test.go::TestPruneUsageHistoryRunsOnBothEngines
#[test]
fn prune_usage_history_runs_on_both_engines() {
    let (_dir, repo) = setup();
    let result = repo
        .prune_usage_history(std::time::Duration::from_secs(60 * 60 * 24 * 30))
        .expect("prune empty history");
    assert_eq!(result.rows, 0);
}

// go: internal/db/engine_probes_differential_test.go::TestPostgresBootstrapWithoutRebind
#[test]
fn postgres_bootstrap_without_rebind_sqlite_leg() {
    let (_dir, repo) = setup();
    let exists: bool = repo.db().with(|conn| conn.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='agent_sessions')", [], |row| row.get(0)).map_err(|error| busbar_db::Error::Db(error.to_string()))).expect("probe bootstrapped table");
    assert!(exists);
}
