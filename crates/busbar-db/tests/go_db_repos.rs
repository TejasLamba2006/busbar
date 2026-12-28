use busbar_db::{
    Db,
    repo::{ProxyPool, Repo},
    schema,
};
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("repos.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

#[test]
// go: internal/db/repos_test.go::TestGetString
fn test_get_string() {
    let value =
        serde_json::json!({"name":"pool-1","strategy":"round-robin","count":3,"active":true});
    assert_eq!(
        value.get("name").and_then(serde_json::Value::as_str),
        Some("pool-1")
    );
    assert_eq!(
        value.get("strategy").and_then(serde_json::Value::as_str),
        Some("round-robin")
    );
    assert_eq!(
        value.get("missing").and_then(serde_json::Value::as_str),
        None
    );
    assert_eq!(value.get("count").and_then(serde_json::Value::as_str), None);
    assert_eq!(
        value.get("active").and_then(serde_json::Value::as_str),
        None
    );
}

#[test]
// go: internal/db/repos_test.go::TestNextURL_Empty
fn test_next_url_empty() {
    assert_eq!(
        serde_json::from_str::<ProxyPool>(r#"{"urls":[]}"#)
            .expect("empty pool")
            .next_url(),
        ""
    );
}

#[test]
// go: internal/db/repos_test.go::TestNextURL_SingleURL
fn test_next_url_single_url() {
    let pool: ProxyPool = serde_json::from_str(r#"{"urls":["http://proxy1:8080"]}"#).expect("pool");
    for _ in 0..3 {
        assert_eq!(pool.next_url(), "http://proxy1:8080");
    }
}

#[test]
// go: internal/db/repos_test.go::TestNextURL_RoundRobin
fn test_next_url_round_robin() {
    let pool: ProxyPool =
        serde_json::from_str(r#"{"urls":["http://a:8080","http://b:8080","http://c:8080"]}"#)
            .expect("pool");
    for expected in [
        "http://b:8080",
        "http://c:8080",
        "http://a:8080",
        "http://b:8080",
    ] {
        assert_eq!(pool.next_url(), expected);
    }
}

#[test]
// go: internal/db/repos_test.go::TestGetProxyPool_DefaultStrategy
fn test_get_proxy_pool_default_strategy() {
    let (_dir, repo) = setup();
    repo.db()
        .with(|conn| {
            conn.execute(
                "INSERT INTO proxyPools(id,data,isActive,createdAt,updatedAt) VALUES('pool-2',?,1,?,?)",
                rusqlite::params![r#"{"name":"No Strategy Pool","urls":["http://p1:8080"]}"#, "2026-01-01T00:00:00Z", "2026-01-01T00:00:00Z"],
            )
            .map_err(|error| busbar_db::Error::Db(error.to_string()))
            .map(|_| ())
        })
        .expect("seed pool");
    let pool = repo
        .get_proxy_pool("pool-2")
        .expect("get pool")
        .expect("pool");
    assert_eq!(pool.strategy, "round-robin");
}

#[test]
// go: internal/db/repos_test.go::TestGetProxyPool_Inactive
fn test_get_proxy_pool_inactive() {
    let (_dir, repo) = setup();
    repo.db()
        .with(|conn| {
            conn.execute(
                "INSERT INTO proxyPools(id,data,isActive,createdAt,updatedAt) VALUES('pool-3',?,0,?,?)",
                rusqlite::params![r#"{"name":"Inactive Pool","urls":["http://p1:8080"]}"#, "2026-01-01T00:00:00Z", "2026-01-01T00:00:00Z"],
            )
            .map_err(|error| busbar_db::Error::Db(error.to_string()))
            .map(|_| ())
        })
        .expect("seed pool");
    assert!(
        !repo
            .get_proxy_pool("pool-3")
            .expect("get pool")
            .expect("pool")
            .is_active
    );
}

#[test]
// go: internal/db/repos_test.go::TestGetProxyPool_NotFound
fn test_get_proxy_pool_not_found() {
    let (_dir, repo) = setup();
    assert!(
        repo.get_proxy_pool("nonexistent")
            .expect("get missing pool")
            .is_none()
    );
}

#[test]
// go: internal/db/repos_test.go::TestGetUsageDaily_Exists
fn test_get_usage_daily_exists() {
    let (_dir, repo) = setup();
    repo.upsert_usage_daily("2026-07-18", r#"{"requests":10,"tokens":5000}"#)
        .expect("seed usage");
    assert_eq!(
        repo.get_usage_daily("2026-07-18")
            .expect("read daily usage")
            .as_deref(),
        Some(r#"{"requests":10,"tokens":5000}"#)
    );
}

#[test]
// go: internal/db/repos_test.go::TestGetUsageDaily_NotFound
fn test_get_usage_daily_not_found() {
    let (_dir, repo) = setup();
    assert!(
        repo.get_usage_daily("2099-01-01")
            .expect("read absent date")
            .is_none()
    );
}

#[test]
// go: internal/db/repos_test.go::TestUpsertUsageDaily_Insert
fn test_upsert_usage_daily_insert() {
    let (_dir, repo) = setup();
    repo.upsert_usage_daily("2026-07-18", r#"{"requests":5}"#)
        .expect("insert daily usage");
    assert_eq!(
        repo.get_usage_daily("2026-07-18").expect("read").as_deref(),
        Some(r#"{"requests":5}"#)
    );
}

#[test]
// go: internal/db/repos_test.go::TestUpsertUsageDaily_Update
fn test_upsert_usage_daily_update() {
    let (_dir, repo) = setup();
    repo.upsert_usage_daily("2026-07-18", r#"{"requests":5}"#)
        .expect("first upsert");
    repo.upsert_usage_daily("2026-07-18", r#"{"requests":15,"tokens":1000}"#)
        .expect("replacement upsert");
    assert_eq!(
        repo.get_usage_daily("2026-07-18").expect("read").as_deref(),
        Some(r#"{"requests":15,"tokens":1000}"#)
    );
}

#[test]
// go: internal/db/repos_test.go::TestInsertRequestDetail_Duplicate
fn test_insert_request_detail_duplicate() {
    let (_dir, repo) = setup();
    repo.insert_request_detail(
        "req-1",
        "openai",
        "gpt-4",
        "conn-1",
        "success",
        r#"{"a":1}"#,
    )
    .expect("first insert");
    repo.insert_request_detail(
        "req-1",
        "anthropic",
        "claude-3",
        "conn-2",
        "error",
        r#"{"a":2}"#,
    )
    .expect("duplicate ignored");
    assert_eq!(
        repo.get_request_detail_by_id("req-1")
            .expect("read detail")
            .as_deref(),
        Some(r#"{"a":1}"#)
    );
}

#[test]
// go: internal/db/repos_test.go::TestUpdateConnectionLastUsed_Increment
fn test_update_connection_last_used_increment() {
    let (_dir, repo) = setup();
    repo.create_provider_connection(
        "conn-upd-2",
        "anthropic",
        "apikey",
        "Test Conn 2",
        None,
        &Default::default(),
    )
    .expect("seed connection");
    for _ in 0..3 {
        repo.update_connection_last_used("conn-upd-2")
            .expect("touch connection");
    }
    let result = repo
        .db()
        .with(|conn| {
            conn.query_row(
                "SELECT consecutiveUseCount FROM providerConnections WHERE id='conn-upd-2'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .map_err(|error| busbar_db::Error::Db(error.to_string()))
        })
        .expect("read rotation count");
    assert_eq!(result, 3);
}

#[test]
// go: internal/db/repos_test.go::TestUpdateConnectionLastUsed_NonExistent
fn test_update_connection_last_used_non_existent() {
    let (_dir, repo) = setup();
    repo.update_connection_last_used("no-such-connection")
        .expect("missing update is a no-op");
}

#[test]
// go: internal/db/repos_test.go::TestGetCustomModels_KeyFallbackAndNonLLM
fn test_get_custom_models_key_fallback_and_non_llm() {
    let (_dir, repo) = setup();
    repo.set_kv(
        "customModels",
        "node-oa|deepseek-v4|llm",
        r#"{"providerAlias":"node-oa","id":"deepseek-v4","type":"llm","caps":{"vision":true}}"#,
    )
    .expect("seed full model");
    repo.set_kv("customModels", "node-cc|glm-5.3|chat", "{}")
        .expect("seed key fallback");
    repo.set_kv(
        "customModels",
        "node-ar/qwen-2.5/custom",
        r#"{"caps":{"reasoning":true}}"#,
    )
    .expect("seed slash fallback");
    let models = repo.get_custom_models().expect("custom models");
    assert_eq!(models.len(), 3);
    let find = |provider: &str, id: &str| {
        models
            .iter()
            .find(|model| model.provider_alias == provider && model.id == id)
    };
    assert!(
        find("node-oa", "deepseek-v4")
            .expect("full model")
            .caps
            .as_ref()
            .expect("caps")["vision"]
    );
    assert_eq!(
        find("node-cc", "glm-5.3").expect("chat model").model_type,
        "chat"
    );
    assert!(
        find("node-ar", "qwen-2.5")
            .expect("slash model")
            .caps
            .as_ref()
            .expect("caps")["reasoning"]
    );
}

#[test]
// go: internal/db/repos_test.go::TestGetCustomModels_SurvivesNonBooleanCaps
fn test_get_custom_models_survives_non_boolean_caps() {
    let (_dir, repo) = setup();
    let raw = r#"{"id":"gemini-argon","providerAlias":"openai-compatible-chat-gsb","type":"llm","name":"gemini-argon","caps":{"vision":true,"reasoning":true,"search":true,"tools":true,"thinkingEffortSupported":true,"thinkingCanDisable":false,"thinkingFormat":"effort"},"contextWindow":1048576,"maxOutput":65536}"#;
    repo.set_kv(
        "customModels",
        "openai-compatible-chat-gsb|gemini-argon|llm",
        raw,
    )
    .expect("seed custom model");
    let models = repo.get_custom_models().expect("read custom model");
    assert_eq!(models.len(), 1);
    let model = &models[0];
    assert_eq!(
        (model.id.as_str(), model.provider_alias.as_str()),
        ("gemini-argon", "openai-compatible-chat-gsb")
    );
    assert_eq!(
        (model.context_window, model.max_output),
        (1_048_576, 65_536)
    );
    let caps = model.caps.as_ref().expect("boolean caps");
    for flag in [
        "vision",
        "reasoning",
        "search",
        "tools",
        "thinkingEffortSupported",
    ] {
        assert!(caps[flag]);
    }
    assert_eq!(caps.get("thinkingCanDisable"), Some(&false));
    assert!(!caps.contains_key("thinkingFormat"));
}

#[test]
// go: internal/db/repos_test.go::TestGetCustomModels_NilAndNonObjectCaps
fn test_get_custom_models_nil_and_non_object_caps() {
    let (_dir, repo) = setup();
    for (key, value) in [
        (
            "node-a|no-caps|llm",
            r#"{"providerAlias":"node-a","id":"no-caps","type":"llm"}"#,
        ),
        (
            "node-a|null-caps|llm",
            r#"{"providerAlias":"node-a","id":"null-caps","type":"llm","caps":null,"contextWindow":256000}"#,
        ),
        (
            "node-a|odd-caps|llm",
            r#"{"providerAlias":"node-a","id":"odd-caps","type":"llm","caps":"nope","maxOutput":16000}"#,
        ),
    ] {
        repo.set_kv("customModels", key, value).expect("seed model");
    }
    let models = repo.get_custom_models().expect("read custom models");
    let find = |id: &str| models.iter().find(|model| model.id == id);
    assert!(find("no-caps").expect("no caps").caps.is_none());
    let null = find("null-caps").expect("null caps");
    assert!(null.caps.is_none());
    assert_eq!(null.context_window, 256_000);
    let odd = find("odd-caps").expect("non-object caps");
    assert!(odd.caps.is_none());
    assert_eq!(odd.max_output, 16_000);
}
