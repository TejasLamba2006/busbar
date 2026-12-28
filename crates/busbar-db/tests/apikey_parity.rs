use busbar_db::repo::{ApiKey, CreateApiKeyParams, ImportApiKeyParams, Repo};
use busbar_db::{Db, schema};
use tempfile::TempDir;

const IMPORT_KEY: &str = "sk-importtest-0123456789abcdef01";
const OTHER_IMPORT_KEY: &str = "sk-importtest-0123456789abcdef99";

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("api-keys.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

fn create_key(repo: &Repo, id: &str, key: &str) {
    repo.create_api_key(CreateApiKeyParams {
        id: id.into(),
        key: key.into(),
        name: Some(id.into()),
        machine_id: None,
        key_display: None,
        token_quota: 0,
        context_limit: 0,
    })
    .expect("create key");
}

fn must_import(repo: &Repo, key: &str) -> ApiKey {
    repo.import_api_key(ImportApiKeyParams {
        key: key.into(),
        ..Default::default()
    })
    .expect("import key")
    .key
}

#[test]
fn test_find_api_key_by_lookup() {
    let (_dir, repo) = setup();
    create_key(&repo, "k1", "sk-legacy-plaintext");
    repo.hash_api_key_row("k1", "$argon2id$verifier", "lookup-hash-1", "sk-l…text")
        .expect("hash key");

    let found = repo
        .find_api_key_by_lookup("lookup-hash-1")
        .expect("lookup")
        .expect("stored lookup hash");
    assert_eq!(found.id, "k1");
    assert_eq!(found.key_hash.as_deref(), Some("$argon2id$verifier"));
    assert_eq!(found.key_display.as_deref(), Some("sk-l…text"));
    assert!(
        repo.find_api_key_by_lookup("no-such-lookup")
            .expect("missing lookup")
            .is_none()
    );
    assert!(
        repo.find_api_key_by_lookup("")
            .expect("empty lookup")
            .is_none()
    );
}

#[test]
fn test_hash_api_key_row_blanks_plaintext() {
    let (_dir, repo) = setup();
    let secret = "sk-super-secret-value-1234";
    create_key(&repo, "k1", secret);
    assert!(
        repo.get_api_key_by_key(secret)
            .expect("legacy read")
            .is_some()
    );

    repo.hash_api_key_row("k1", "verifier", "lookup1", "sk-s…1234")
        .expect("hash key");
    assert!(
        repo.get_api_key_by_key(secret)
            .expect("plaintext lookup")
            .is_none()
    );
    let by_lookup = repo
        .find_api_key_by_lookup("lookup1")
        .expect("lookup query")
        .expect("hashed row");
    assert!(!by_lookup.key.contains(secret));
}

#[test]
fn test_hash_api_key_row_supports_multiple_keys() {
    let (_dir, repo) = setup();
    for id in ["k1", "k2", "k3"] {
        create_key(&repo, id, &format!("sk-key-number-{id}"));
        repo.hash_api_key_row(
            id,
            &format!("verifier-{id}"),
            &format!("lookup-{id}"),
            "masked",
        )
        .expect("hash key");
        let found = repo
            .find_api_key_by_lookup(&format!("lookup-{id}"))
            .expect("lookup")
            .expect("hashed key");
        assert_eq!(found.id, id);
    }
}

#[test]
fn test_hash_api_key_row_missing_id() {
    let (_dir, repo) = setup();
    let error = repo
        .hash_api_key_row("does-not-exist", "v", "l", "d")
        .expect_err("missing key must fail");
    assert!(error.to_string().contains("does-not-exist"));
}

#[test]
fn test_validate_api_key_legacy_path() {
    let (_dir, repo) = setup();
    create_key(&repo, "k1", "sk-legacy-token");
    assert!(repo.validate_api_key("sk-legacy-token").expect("validate"));
    assert!(!repo.validate_api_key("sk-nope").expect("unknown key"));
}

#[test]
fn test_import_api_key_creates_hashed_row() {
    let (_dir, repo) = setup();
    let imported = repo
        .import_api_key(ImportApiKeyParams {
            key: IMPORT_KEY.into(),
            name: "Imported".into(),
            allowed_models: vec!["gpt-4o".into(), " gpt-4o ".into(), "".into()],
            ..Default::default()
        })
        .expect("import");
    assert!(imported.created);
    assert!(
        imported
            .key
            .key_hash
            .as_deref()
            .is_some_and(|v| v.starts_with("$argon2id$"))
    );
    assert_eq!(
        imported.key.lookup_hash.as_deref(),
        Some(busbar_db::repo::api_key_lookup_hash(IMPORT_KEY).as_str())
    );
    assert!(!imported.key.key.contains(IMPORT_KEY));
    assert!(
        !imported
            .key
            .key_display
            .as_deref()
            .unwrap_or_default()
            .contains("importtest")
    );
    assert_eq!(
        repo.get_allowed_models(&imported.key.id)
            .expect("allowlist"),
        ["gpt-4o"]
    );
}

#[test]
fn test_import_api_key_is_idempotent() {
    let (_dir, repo) = setup();
    let params = ImportApiKeyParams {
        id: "1fd18ac0-f6a5-4ca3-b1ef-29a4e81a0974".into(),
        key: IMPORT_KEY.into(),
        name: "Imported".into(),
        ..Default::default()
    };
    let first = repo.import_api_key(params.clone()).expect("first import");
    let second = repo.import_api_key(params).expect("replay import");
    assert!(first.created);
    assert!(!second.created);
    assert_eq!(second.key.id, first.key.id);
    assert_eq!(second.key.key_hash, first.key.key_hash);
    assert_eq!(repo.get_api_keys().expect("keys").len(), 1);
}

#[test]
fn test_import_api_key_refuses_conflicts() {
    let (_dir, repo) = setup();
    let first = must_import(&repo, IMPORT_KEY);
    assert!(
        repo.import_api_key(ImportApiKeyParams {
            id: first.id.clone(),
            key: OTHER_IMPORT_KEY.into(),
            ..Default::default()
        })
        .is_err()
    );
    assert!(
        repo.import_api_key(ImportApiKeyParams {
            key: "sk-short".into(),
            ..Default::default()
        })
        .is_err()
    );
    assert!(
        repo.import_api_key(ImportApiKeyParams {
            key: "not-prefixed-0123456789abcdef01".into(),
            ..Default::default()
        })
        .is_err()
    );
    assert!(
        repo.import_api_key(ImportApiKeyParams {
            id: "not-a-uuid".into(),
            key: IMPORT_KEY.into(),
            ..Default::default()
        })
        .is_err()
    );
    assert_eq!(repo.get_api_keys().expect("keys").len(), 1);
}

#[test]
fn test_import_api_key_conflict_leaves_no_row_behind() {
    let (_dir, repo) = setup();
    let existing = must_import(&repo, IMPORT_KEY);
    assert!(
        repo.import_api_key(ImportApiKeyParams {
            id: existing.id.clone(),
            key: OTHER_IMPORT_KEY.into(),
            ..Default::default()
        })
        .is_err()
    );
    assert!(
        repo.get_api_key_by_id(&existing.id)
            .expect("existing row")
            .is_some()
    );
    assert_eq!(repo.get_api_keys().expect("keys").len(), 1);
}

#[test]
fn test_import_api_key_same_secret_no_id_is_conflict() {
    let (_dir, repo) = setup();
    let original = must_import(&repo, IMPORT_KEY);
    assert!(
        repo.import_api_key(ImportApiKeyParams {
            key: IMPORT_KEY.into(),
            name: "replacement".into(),
            ..Default::default()
        })
        .is_err()
    );
    assert!(
        repo.get_api_key_by_id(&original.id)
            .expect("existing row")
            .is_some()
    );
    assert_eq!(repo.get_api_keys().expect("keys").len(), 1);
}

#[test]
fn test_import_api_key_explicit_id_duplicate_secret_is_conflict() {
    let (_dir, repo) = setup();
    let original = must_import(&repo, IMPORT_KEY);
    assert!(
        repo.import_api_key(ImportApiKeyParams {
            id: "38db024f-d7e4-4d5e-a12d-931d198641cc".into(),
            key: IMPORT_KEY.into(),
            ..Default::default()
        })
        .is_err()
    );
    assert!(
        repo.get_api_key_by_id(&original.id)
            .expect("existing row")
            .is_some()
    );
    assert_eq!(repo.get_api_keys().expect("keys").len(), 1);
}

#[test]
fn test_import_api_key_allowlist_accepts_group_refs() {
    let (_dir, repo) = setup();
    repo.set_model_access_group("beta", &["gpt-4o".into()])
        .expect("model group");
    let imported = repo
        .import_api_key(ImportApiKeyParams {
            key: IMPORT_KEY.into(),
            name: "Grouped".into(),
            allowed_models: vec!["group:beta".into(), "claude-3".into()],
            ..Default::default()
        })
        .expect("import");
    assert_eq!(
        repo.get_allowed_models(&imported.key.id)
            .expect("allowlist"),
        ["claude-3", "gpt-4o"]
    );
}

#[allow(clippy::too_many_arguments)] // one argument per seeded column keeps each fixture row on one line
fn seed_usage(
    repo: &Repo,
    raw_key: &str,
    ts: &str,
    provider: &str,
    model: &str,
    endpoint: &str,
    prompt: i64,
    completion: i64,
    cost: f64,
) {
    let masked = format!(
        "{}***{}",
        raw_key.chars().take(8).collect::<String>(),
        raw_key
            .chars()
            .rev()
            .take(4)
            .collect::<String>()
            .chars()
            .rev()
            .collect::<String>()
    );
    repo.db()
        .with(|conn| {
            conn.execute(
                "INSERT INTO usageHistory(timestamp,provider,model,connectionId,apiKey,clientKey,endpoint,promptTokens,completionTokens,cost,status,tokens,meta) VALUES(?,?,?,'c1',?,?,?,?,?,?,'success','{}','{}')",
                rusqlite::params![ts, provider, model, masked, masked, endpoint, prompt, completion, cost],
            )
            .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
            Ok(())
        })
        .expect("seed usage row");
}

#[test]
fn test_get_api_keys_legacy_schema_has_no_budget_columns() {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("legacy-api-keys.sqlite")).expect("open DB");
    db.with(|conn| {
        conn.execute_batch("CREATE TABLE apiKeys(id TEXT PRIMARY KEY,key TEXT UNIQUE NOT NULL,name TEXT,machineId TEXT,isActive INTEGER DEFAULT 1,createdAt TEXT NOT NULL,rateLimitRPM INTEGER DEFAULT 0,rateLimitTPM INTEGER DEFAULT 0,rateLimitConcurrency INTEGER DEFAULT 0,tokenQuota INTEGER DEFAULT 0,queueTimeoutMs INTEGER DEFAULT 0,contextLimit INTEGER DEFAULT 0,keyHash TEXT DEFAULT '',lookupHash TEXT DEFAULT '',keyDisplay TEXT DEFAULT '',expiresAt TEXT DEFAULT '',lastUsedAt TEXT DEFAULT '',usedCount INTEGER DEFAULT 0,metadata TEXT DEFAULT '',planId TEXT DEFAULT ''); INSERT INTO apiKeys(id,key,name,isActive,createdAt) VALUES('legacy','sk-legacy-budget-key-0001','legacy key',1,'2026-01-01T00:00:00Z');")
            .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
        Ok(())
    })
    .expect("seed legacy key");
    let repo = Repo::new(db);
    let rows = repo.get_api_keys().expect("list legacy keys");
    assert_eq!(rows.len(), 1);
    assert!(rows[0].extra.get("limitMicros").is_none());
    assert!(
        repo.get_api_key_by_id("legacy")
            .expect("read legacy row")
            .is_some()
    );
}

#[test]
fn test_get_api_key_token_usage_sums_matched_forms() {
    let (_dir, repo) = setup();
    let key = "sk-quota-test-abcdefghijklmnop";
    create_key(&repo, "quota", key);
    assert_eq!(repo.get_api_key_token_usage(key).expect("empty history"), 0);
    seed_usage(
        &repo,
        key,
        "2026-11-01T10:00:00Z",
        "openai",
        "gpt-4o",
        "/v1/chat/completions",
        100,
        50,
        0.0,
    );
    seed_usage(
        &repo,
        key,
        "2026-11-02T10:00:00Z",
        "openai",
        "gpt-4o",
        "/v1/chat/completions",
        200,
        25,
        0.0,
    );
    seed_usage(
        &repo,
        "sk-other-key-000000000000",
        "2026-11-03T10:00:00Z",
        "openai",
        "gpt-4o",
        "/v1/chat/completions",
        999,
        999,
        0.0,
    );
    assert_eq!(repo.get_api_key_token_usage(key).expect("usage"), 375);
    assert_eq!(repo.get_api_key_token_usage("").expect("empty key"), 0);
}

#[test]
fn test_quota_reset_marks_the_end_of_history() {
    let (_dir, repo) = setup();
    let raw_key = "sk-quota-reset-key";
    create_key(&repo, "kr", raw_key);
    repo.set_api_key_budget("kr", 1_000, 0).expect("set budget");
    assert_eq!(
        repo.get_api_key_token_usage_by_id("kr")
            .expect("fresh spend"),
        0
    );
    for (prompt, completion) in [(100, 50), (200, 25)] {
        seed_usage(
            &repo,
            raw_key,
            "2026-11-01T10:00:00Z",
            "openai",
            "gpt-4o",
            "/v1/chat/completions",
            prompt,
            completion,
            0.0,
        );
    }
    assert_eq!(
        repo.get_api_key_token_usage_by_id("kr")
            .expect("spend before reset"),
        375
    );
    let mark = repo.reset_api_key_quota("kr").expect("reset quota");
    assert!(mark > 0);
    assert_eq!(
        repo.get_api_key_token_usage(raw_key)
            .expect("spend after reset"),
        0
    );
    assert_eq!(
        repo.get_api_key_token_usage_by_id("kr")
            .expect("spend by ID after reset"),
        0
    );
    seed_usage(
        &repo,
        raw_key,
        "2026-11-02T10:00:00Z",
        "openai",
        "gpt-4o",
        "/v1/chat/completions",
        10,
        5,
        0.0,
    );
    assert_eq!(
        repo.get_api_key_token_usage_by_id("kr")
            .expect("post reset spend"),
        15
    );
    let later = repo.reset_api_key_quota("kr").expect("second reset");
    assert!(later > mark);
    assert_eq!(
        repo.get_api_key_token_usage_by_id("kr")
            .expect("fresh after second reset"),
        0
    );
}

#[test]
fn test_quota_reset_rejects_an_unknown_key() {
    let (_dir, repo) = setup();
    assert!(repo.reset_api_key_quota("does-not-exist").is_err());
    assert!(repo.reset_api_key_quota("").is_err());
    assert_eq!(
        repo.get_api_key_token_usage_by_id("does-not-exist")
            .expect("missing spend"),
        0
    );
}
#[test]
fn test_get_api_key_token_usage_for_keys_matches_per_key_read() {
    let (_dir, repo) = setup();
    let key_values = [
        ("ks", "sk-batch-sum-key-000000000001"),
        ("kr", "sk-batch-reset-key-00000000002"),
        ("kc", "sk-batch-carry-key-00000000003"),
        ("ki", "sk-batch-idle-key-000000000004"),
        ("ku", "sk-batch-unseen-key-000000005"),
    ];
    for (id, key) in key_values {
        create_key(&repo, id, key);
    }
    for (key, prompt, completion) in [
        ("sk-batch-sum-key-000000000001", 100, 50),
        ("sk-batch-sum-key-000000000001", 200, 25),
        ("sk-batch-sum-key-000000000001", 10, 5),
        ("sk-batch-unseen-key-000000005", 999, 999),
        ("sk-batch-reset-key-00000000002", 400, 100),
    ] {
        seed_usage(
            &repo,
            key,
            "2026-11-01T10:00:00Z",
            "openai",
            "gpt-4o",
            "/v1/chat/completions",
            prompt,
            completion,
            0.0,
        );
    }
    let reset = repo.reset_api_key_quota("kr").expect("reset quota");
    assert!(reset > 0);
    seed_usage(
        &repo,
        "sk-batch-reset-key-00000000002",
        "2026-11-02T10:00:00Z",
        "openai",
        "gpt-4o",
        "/v1/chat/completions",
        7,
        3,
        0.0,
    );
    repo.db().with(|conn| {
        conn.execute("INSERT INTO usageLedgerCarryover(keyId,tokens,updatedAt) VALUES('kc',1234,'2026-10-01T00:00:00Z')", [])
            .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
        Ok(())
    }).expect("seed carryover");
    let keys = repo.get_api_keys().expect("keys");
    let batch = repo
        .get_api_key_token_usage_for_keys(&keys)
        .expect("batch usage");
    for key in &keys {
        assert_eq!(
            batch[&key.id],
            repo.get_api_key_token_usage_by_id(&key.id)
                .expect("single key usage")
        );
    }
    assert_eq!(batch["ks"], 390);
    assert_eq!(batch["kr"], 10);
    assert_eq!(batch["kc"], 1234);
    assert_eq!(batch["ki"], 0);
    assert_eq!(batch["ku"], 1998);
}

#[test]
fn test_get_api_key_token_usage_for_keys_query_plan() {
    let (_dir, repo) = setup();
    let key = "sk-plan-key-0000000000000001";
    create_key(&repo, "kp", key);
    let plan = repo.db().with(|conn| {
        let mut stmt = conn.prepare("EXPLAIN QUERY PLAN WITH k(keyId,rawKey,maskedKey,mark) AS (VALUES (?,?,?,?)) SELECT k.keyId,(SELECT COALESCE(SUM(COALESCE(u.promptTokens,0)+COALESCE(u.completionTokens,0)),0) FROM usageHistory u WHERE (u.clientKey=k.maskedKey OR u.apiKey=k.rawKey OR u.apiKey=k.maskedKey) AND u.id>k.mark) FROM k")
            .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
        let rows = stmt.query_map(rusqlite::params!["kp", key, "sk-plan-***0001", 0], |row| row.get::<_, String>(3))
            .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|error| busbar_db::Error::Db(error.to_string()))
    }).expect("query plan");
    let plan = plan.join("\n");
    assert!(!plan.contains("SCAN usageHistory"), "{plan}");
    assert!(plan.contains("idx_uh_apikey_tok"), "{plan}");
    assert!(plan.contains("idx_uh_clientkey_tok"), "{plan}");
}

#[test]
fn test_get_api_key_token_usage_for_keys_legacy_schema() {
    let dir = tempfile::tempdir().expect("temp directory");
    let db = Db::open(dir.path().join("legacy.sqlite")).expect("open DB");
    db.with(|conn| {
        conn.execute_batch("CREATE TABLE apiKeys(id TEXT PRIMARY KEY,key TEXT UNIQUE NOT NULL,name TEXT,machineId TEXT,isActive INTEGER DEFAULT 1,createdAt TEXT NOT NULL,rateLimitRPM INTEGER DEFAULT 0,rateLimitTPM INTEGER DEFAULT 0,rateLimitConcurrency INTEGER DEFAULT 0,tokenQuota INTEGER DEFAULT 0,queueTimeoutMs INTEGER DEFAULT 0,contextLimit INTEGER DEFAULT 0,keyHash TEXT DEFAULT '',lookupHash TEXT DEFAULT '',keyDisplay TEXT DEFAULT '',expiresAt TEXT DEFAULT '',lastUsedAt TEXT DEFAULT '',usedCount INTEGER DEFAULT 0,metadata TEXT DEFAULT '',planId TEXT DEFAULT ''); CREATE TABLE usageHistory(id INTEGER PRIMARY KEY AUTOINCREMENT,provider TEXT,model TEXT,connectionId TEXT,apiKey TEXT,endpoint TEXT,promptTokens INTEGER DEFAULT 0,completionTokens INTEGER DEFAULT 0,cost REAL DEFAULT 0,status TEXT,tokens TEXT,meta TEXT,clientKey TEXT DEFAULT '',timestamp TEXT); CREATE TABLE usageLedgerCarryover(keyId TEXT PRIMARY KEY,tokens INTEGER NOT NULL DEFAULT 0,updatedAt TEXT NOT NULL); INSERT INTO apiKeys(id,key,name,isActive,createdAt) VALUES('legacy','sk-legacy-batch-key-00000001','legacy',1,'2026-01-01T00:00:00Z'); INSERT INTO usageHistory(provider,model,connectionId,apiKey,endpoint,promptTokens,completionTokens,status,timestamp) VALUES('openai','gpt-4o','c1','sk-legacy-batch-key-00000001','/v1/chat/completions',10,5,'success','2026-01-01T00:00:01Z');")
            .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
        Ok(())
    }).expect("legacy schema");
    let repo = Repo::new(db);
    let keys = repo.get_api_keys().expect("read legacy keys");
    assert_eq!(keys.len(), 1);
    let usage = repo
        .get_api_key_token_usage_for_keys(&keys)
        .expect("legacy batch fallback");
    assert_eq!(usage["legacy"], 15);
}

#[test]
fn test_get_api_key_token_usage_for_keys_empty_and_nil() {
    let (_dir, repo) = setup();
    assert!(
        repo.get_api_key_token_usage_for_keys(&[])
            .expect("empty keys")
            .is_empty()
    );
}
#[test]
fn test_get_api_key_usage_window() {
    let (_dir, repo) = setup();
    let key = "sk-self-window-0000000001";
    let other = "sk-self-other-00000000002";
    create_key(&repo, "kw", key);
    create_key(&repo, "ko", other);
    seed_usage(
        &repo,
        key,
        "2026-11-01T10:00:00Z",
        "openai",
        "gpt-4o",
        "/v1/chat/completions",
        100,
        50,
        0.5,
    );
    seed_usage(
        &repo,
        key,
        "2026-11-20T10:00:00Z",
        "openai",
        "gpt-4o",
        "/v1/chat/completions",
        200,
        25,
        1.25,
    );
    seed_usage(
        &repo,
        other,
        "2026-11-21T10:00:00Z",
        "openai",
        "gpt-4o",
        "/v1/chat/completions",
        999,
        999,
        99.0,
    );

    assert_eq!(
        repo.get_api_key_usage_window(key, "").expect("lifetime"),
        busbar_db::repo::UsageWindowTotals {
            requests: 2,
            prompt_tokens: 300,
            completion_tokens: 75,
            total_tokens: 375,
            cost_usd: 1.75,
        }
    );
    assert_eq!(
        repo.get_api_key_usage_window(key, "2026-11-15T00:00:00Z")
            .expect("windowed"),
        busbar_db::repo::UsageWindowTotals {
            requests: 1,
            prompt_tokens: 200,
            completion_tokens: 25,
            total_tokens: 225,
            cost_usd: 1.25,
        }
    );
    assert_eq!(
        repo.get_api_key_usage_window("", "").expect("empty key"),
        busbar_db::repo::UsageWindowTotals::default()
    );
}

#[test]
fn test_get_api_key_usage_windows() {
    let (_dir, repo) = setup();
    let key = "sk-self-4win-00000000001";
    let other = "sk-self-4win-00000000002";
    create_key(&repo, "k4win", key);
    create_key(&repo, "ko4win", other);
    seed_usage(
        &repo,
        key,
        "2026-11-01T10:00:00Z",
        "openai",
        "gpt-4o",
        "/v1/chat/completions",
        100,
        50,
        0.5,
    );
    seed_usage(
        &repo,
        key,
        "2026-11-20T10:00:00Z",
        "openai",
        "gpt-4o",
        "/v1/chat/completions",
        200,
        25,
        1.25,
    );
    seed_usage(
        &repo,
        other,
        "2026-11-21T10:00:00Z",
        "openai",
        "gpt-4o",
        "/v1/chat/completions",
        999,
        999,
        99.0,
    );

    let windows = repo
        .get_api_key_usage_windows(
            key,
            "2026-11-20T00:00:00Z",
            "2026-11-15T00:00:00Z",
            "2026-11-01T00:00:00Z",
        )
        .expect("usage windows");
    assert_eq!(windows[0].requests, 1);
    assert_eq!(windows[0].total_tokens, 225);
    assert_eq!(windows[1].requests, 1);
    assert_eq!(windows[2].requests, 2);
    assert_eq!(windows[3].total_tokens, 375);
}

#[test]
fn test_get_api_key_sessions() {
    let (_dir, repo) = setup();
    let key = "sk-self-sessions-000001";
    let other = "sk-self-sessions-000002";
    create_key(&repo, "ks", key);
    create_key(&repo, "kx", other);
    for (ts, provider, model, endpoint, prompt, completion, cost) in [
        (
            "2026-11-01T10:00:00Z",
            "openai",
            "gpt-4o",
            "/v1/chat/completions",
            10,
            5,
            0.10,
        ),
        (
            "2026-11-02T10:00:00Z",
            "openai",
            "gpt-4o",
            "/v1/chat/completions",
            20,
            10,
            0.20,
        ),
        (
            "2026-11-03T10:00:00Z",
            "anthropic",
            "claude-sonnet-4",
            "/v1/messages",
            30,
            15,
            0.30,
        ),
        (
            "2026-11-04T10:00:00Z",
            "gemini",
            "gemini-2.5-pro",
            "/v1beta/models",
            40,
            20,
            0.40,
        ),
    ] {
        seed_usage(
            &repo, key, ts, provider, model, endpoint, prompt, completion, cost,
        );
    }
    seed_usage(
        &repo,
        other,
        "2026-11-05T10:00:00Z",
        "openai",
        "gpt-4o",
        "/v1/chat/completions",
        999,
        999,
        9.99,
    );

    let query = busbar_db::repo::SelfServiceSessionQuery {
        sort: "lastSeen".into(),
        order: "desc".into(),
        limit: 50,
        ..Default::default()
    };
    let (rows, total) = repo.get_api_key_sessions(key, &query).expect("sessions");
    assert_eq!(total, 3);
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].provider, "gemini");
    let openai = rows
        .iter()
        .find(|row| row.provider == "openai")
        .expect("openai group");
    assert_eq!(openai.requests, 2);
    assert_eq!(openai.total_tokens, 45);
    assert!((openai.cost_usd - 0.30).abs() < 1e-9);
    assert_eq!(openai.first_seen, "2026-11-01T10:00:00Z");
    assert_eq!(openai.last_seen, "2026-11-02T10:00:00Z");

    let (page, page_total) = repo
        .get_api_key_sessions(
            key,
            &busbar_db::repo::SelfServiceSessionQuery {
                sort: "lastSeen".into(),
                order: "desc".into(),
                limit: 1,
                offset: 1,
                ..Default::default()
            },
        )
        .expect("session page");
    assert_eq!(page_total, 3);
    assert_eq!(page.len(), 1);
    assert_eq!(page[0].provider, "anthropic");

    let (windowed, window_total) = repo
        .get_api_key_sessions(
            key,
            &busbar_db::repo::SelfServiceSessionQuery {
                from: "2026-11-02T00:00:00Z".into(),
                to: "2026-11-03T23:59:59Z".into(),
                sort: "lastSeen".into(),
                order: "asc".into(),
                ..Default::default()
            },
        )
        .expect("windowed sessions");
    assert_eq!(window_total, 2);
    assert_eq!(windowed[0].provider, "openai");
    assert_eq!(windowed[1].provider, "anthropic");

    let (empty, empty_total) = repo
        .get_api_key_sessions("", &busbar_db::repo::SelfServiceSessionQuery::default())
        .expect("empty key sessions");
    assert!(empty.is_empty());
    assert_eq!(empty_total, 0);
}
#[test]
fn test_api_key_budget_round_trip() {
    let (_dir, repo) = setup();
    create_key(&repo, "budget", "sk-budget-key-0001");
    repo.set_api_key_budget("budget", 250_000, 30_000)
        .expect("set key budget");
    let key = repo
        .get_api_key_by_id("budget")
        .expect("get key")
        .expect("row");
    assert_eq!(key.extra["tokenQuota"].as_i64(), Some(250_000));
    assert_eq!(key.extra["queueTimeoutMs"].as_i64(), Some(30_000));
    assert_eq!(
        repo.get_api_keys().expect("list keys")[0].extra["tokenQuota"].as_i64(),
        Some(250_000)
    );
}

#[test]
fn test_rate_limit_and_budget_are_independent_columns() {
    let (_dir, repo) = setup();
    create_key(&repo, "independent", "sk-independent-abcdefghijkl");
    repo.set_api_key_rate_windows("independent", 11, 22, 33, 44, 55)
        .expect("set rate limits");
    repo.set_api_key_budget("independent", 66, 77)
        .expect("set budget");
    repo.set_api_key_rate_windows("independent", 1, 2, 3, 4, 5)
        .expect("rewrite rate limits");
    let key = repo
        .get_api_key_by_id("independent")
        .expect("get key")
        .expect("row");
    assert_eq!(key.extra["rateLimitRPM"].as_i64(), Some(1));
    assert_eq!(key.extra["rateLimitTPM"].as_i64(), Some(2));
    assert_eq!(key.extra["rateLimitConcurrency"].as_i64(), Some(5));
    assert_eq!(key.extra["tokenQuota"].as_i64(), Some(66));
    assert_eq!(key.extra["queueTimeoutMs"].as_i64(), Some(77));
}

#[test]
fn test_set_api_key_period_budget_round_trip() {
    let (_dir, repo) = setup();
    create_key(&repo, "period", "sk-period-budget-key-001");
    repo.set_api_key_period_budget("period", 2_500_000, 500_000, "daily", 90, true)
        .expect("set period budget");
    let key = repo
        .get_api_key_by_id("period")
        .expect("get key")
        .expect("row");
    assert_eq!(key.extra["limitMicros"].as_i64(), Some(2_500_000));
    assert_eq!(key.extra["limitTokens"].as_i64(), Some(500_000));
    assert_eq!(key.extra["budgetPeriod"].as_str(), Some("daily"));
    assert_eq!(key.extra["alertPct"].as_i64(), Some(90));
    assert_eq!(key.extra["hardCutoff"].as_bool(), Some(true));
    assert_eq!(
        repo.get_api_keys().expect("list keys")[0].extra["limitMicros"].as_i64(),
        Some(2_500_000)
    );
}
