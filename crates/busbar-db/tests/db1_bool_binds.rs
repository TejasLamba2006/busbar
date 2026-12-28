use busbar_db::{
    Db,
    repo::{CreateApiKeyParams, Plan, ProxyPoolData, Repo},
    schema,
};
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("db1-bool.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

fn stored(repo: &Repo, table: &str, column: &str, id: &str) -> i64 {
    repo.db()
        .with(|conn| {
            conn.query_row(
                &format!("SELECT {column} FROM {table} WHERE id=?"),
                [id],
                |row| row.get(0),
            )
            .map_err(|error| busbar_db::Error::Db(error.to_string()))
        })
        .expect("read bool value")
}

// go: internal/db/bool_column_binds_test.go::TestBoolColumnBindingsAreBoolOnSQLite
#[test]
fn bool_column_bindings_are_bool_on_sqlite() {
    let (_dir, repo) = setup();
    let connection_data = serde_json::json!({"apiKey":"x"})
        .as_object()
        .expect("connection data")
        .clone();
    repo.create_provider_connection(
        "pc-create",
        "openai",
        "apikey",
        "conn",
        Some(1),
        &connection_data,
    )
    .expect("create connection");
    repo.create_provider_connection(
        "pc-full",
        "openai",
        "apikey",
        "conn",
        Some(2),
        &connection_data,
    )
    .expect("create full connection");
    repo.create_provider_connection(
        "pc-update",
        "openai",
        "apikey",
        "conn",
        Some(3),
        &connection_data,
    )
    .expect("create update connection");
    repo.update_provider_connection("pc-update", "renamed", None, false, &connection_data)
        .expect("deactivate through connection update");
    repo.create_provider_connection(
        "pc-status",
        "openai",
        "apikey",
        "conn",
        Some(4),
        &connection_data,
    )
    .expect("create status connection");
    repo.set_connection_active("pc-status", false)
        .expect("set inactive status");

    for (id, want) in [
        ("pc-create", 1),
        ("pc-full", 1),
        ("pc-update", 0),
        ("pc-status", 0),
    ] {
        assert_eq!(
            stored(&repo, "providerConnections", "isActive", id),
            want,
            "{id}"
        );
    }

    repo.create_api_key(CreateApiKeyParams {
        id: "ak-create".into(),
        key: "sk-ak-create".into(),
        name: Some("key".into()),
        machine_id: Some("machine".into()),
        key_display: None,
        token_quota: 0,
        context_limit: 0,
    })
    .expect("create API key");
    repo.create_api_key(CreateApiKeyParams {
        id: "ak-status".into(),
        key: "sk-ak-status".into(),
        name: Some("key".into()),
        machine_id: Some("machine".into()),
        key_display: None,
        token_quota: 0,
        context_limit: 0,
    })
    .expect("create API key");
    repo.set_api_key_status("ak-status", false)
        .expect("deactivate API key");
    assert_eq!(stored(&repo, "apiKeys", "isActive", "ak-create"), 1);
    assert_eq!(stored(&repo, "apiKeys", "isActive", "ak-status"), 0);

    let inactive = ProxyPoolData {
        name: "inactive".into(),
        proxy_url: "http://127.0.0.1:1".into(),
        no_proxy: String::new(),
        r#type: "http".into(),
        strict_proxy: false,
        last_tested_at: None,
        last_error: None,
        is_active: Some(false),
    };
    let pool = repo
        .insert_proxy_pool_data(&inactive)
        .expect("insert inactive pool");
    let pool_id = pool["id"].as_str().expect("pool id");
    assert_eq!(stored(&repo, "proxyPools", "isActive", pool_id), 0);

    let plan = |id: &str, cutoff| Plan {
        id: id.into(),
        tenant_id: "default".into(),
        name: "plan".into(),
        description: String::new(),
        limit_micros: 0,
        limit_tokens: 0,
        rpm_limit: 0,
        tpm_limit: 0,
        rph_limit: 0,
        rpd_limit: 0,
        concurrency_limit: 0,
        period: "monthly".into(),
        alert_pct: 80,
        hard_cutoff: cutoff,
        allowed_models: Vec::new(),
        created_at: String::new(),
        updated_at: String::new(),
        extra: serde_json::Map::new(),
    };
    repo.create_plan(&plan("plan-create", 0))
        .expect("create plan");
    repo.create_plan(&plan("plan-update", 1))
        .expect("create hard-cutoff plan");
    let mut plan = repo
        .get_plan("plan-update")
        .expect("read plan")
        .expect("plan");
    plan.hard_cutoff = 0;
    repo.update_plan(&plan).expect("update hard cutoff");
    assert_eq!(stored(&repo, "plans", "hard_cutoff", "plan-create"), 0);
    assert_eq!(stored(&repo, "plans", "hard_cutoff", "plan-update"), 0);
}

