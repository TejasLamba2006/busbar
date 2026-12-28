use busbar_db::{
    Db,
    repo::{ApiKey, CreateApiKeyParams, Repo},
    schema,
};
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("api-key-batch.sqlite")).expect("open DB");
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

fn insert(repo: &Repo, raw_key: &str, prompt: i64, completion: i64) {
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
    repo.db().with(|conn| {
        conn.execute("INSERT INTO usageHistory(timestamp,provider,model,connectionId,apiKey,clientKey,endpoint,promptTokens,completionTokens,cost,status,tokens) VALUES('2026-12-24T10:00:00Z','openai','gpt-4o','c1',?1,?2,'/v1/chat/completions',?3,?4,0,'success','{}')", rusqlite::params![masked, masked, prompt, completion])
            .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
        Ok(())
    }).expect("insert usage");
}

fn legacy_repo() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("legacy-api-key-batch.sqlite")).expect("open DB");
    db.with(|conn| {
        conn.execute_batch("CREATE TABLE apiKeys(id TEXT PRIMARY KEY,key TEXT UNIQUE NOT NULL,name TEXT,machineId TEXT,isActive INTEGER DEFAULT 1,createdAt TEXT NOT NULL,rateLimitRPM INTEGER DEFAULT 0,rateLimitTPM INTEGER DEFAULT 0,rateLimitConcurrency INTEGER DEFAULT 0,tokenQuota INTEGER DEFAULT 0,queueTimeoutMs INTEGER DEFAULT 0,contextLimit INTEGER DEFAULT 0,keyHash TEXT DEFAULT '',lookupHash TEXT DEFAULT '',keyDisplay TEXT DEFAULT '',expiresAt TEXT DEFAULT '',lastUsedAt TEXT DEFAULT '',usedCount INTEGER DEFAULT 0,metadata TEXT DEFAULT '',planId TEXT DEFAULT ''); CREATE TABLE usageHistory(id INTEGER PRIMARY KEY AUTOINCREMENT,provider TEXT,model TEXT,connectionId TEXT,apiKey TEXT,endpoint TEXT,promptTokens INTEGER DEFAULT 0,completionTokens INTEGER DEFAULT 0,cost REAL DEFAULT 0,status TEXT,tokens TEXT,meta TEXT,clientKey TEXT DEFAULT '',timestamp TEXT); CREATE TABLE usageLedgerCarryover(keyId TEXT PRIMARY KEY,tokens INTEGER NOT NULL DEFAULT 0,updatedAt TEXT NOT NULL); INSERT INTO apiKeys(id,key,name,isActive,createdAt) VALUES('kl','sk-legacy-batch-key-00000001','legacy',1,'2026-01-01T00:00:00Z'); INSERT INTO usageHistory(provider,model,connectionId,apiKey,endpoint,promptTokens,completionTokens,status,timestamp) VALUES('openai','gpt-4o','c1','sk-legacy-batch-key-00000001','/v1/chat/completions',10,5,'success','2026-01-01T00:00:01Z');")
            .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
        Ok(())
    }).expect("seed legacy database");
    (dir, Repo::new(db))
}

// go: internal/db/apikeys_usage_batch_test.go::TestGetApiKeyTokenUsageForKeysMatchesPerKeyRead
#[test]
fn batch_api_key_usage_matches_per_key_read() {
    let (_dir, repo) = setup();
    let key_values = [
        ("ks", "sk-batch-sum-key-000000000001"),
        ("kr", "sk-batch-reset-key-00000000002"),
        ("kc", "sk-batch-carry-key-00000000003"),
        ("ki", "sk-batch-idle-key-000000000004"),
        ("ku", "sk-batch-unseen-key-000000005"),
    ];
    for (id, secret) in key_values {
        create_key(&repo, id, secret);
    }
    for (key, prompt, completion) in [
        ("sk-batch-sum-key-000000000001", 100, 50),
        ("sk-batch-sum-key-000000000001", 200, 25),
        ("sk-batch-sum-key-000000000001", 10, 5),
        ("sk-batch-unseen-key-000000005", 999, 999),
        ("sk-batch-reset-key-00000000002", 400, 100),
    ] {
        insert(&repo, key, prompt, completion);
    }
    repo.reset_api_key_quota("kr").expect("reset key");
    insert(&repo, "sk-batch-reset-key-00000000002", 7, 3);
    repo.db().with(|conn| {
        conn.execute("INSERT INTO usageLedgerCarryover(keyId,tokens,updatedAt) VALUES('kc',1234,'2026-10-01T00:00:00Z')", [])
            .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
        Ok(())
    }).expect("seed carryover");
    let keys = repo.get_api_keys().expect("read keys");
    let batch = repo
        .get_api_key_token_usage_for_keys(&keys)
        .expect("batch usage");
    for key in &keys {
        assert_eq!(
            batch[&key.id],
            repo.get_api_key_token_usage_by_id(&key.id)
                .expect("single key read")
        );
    }
    assert_eq!(batch["ks"], 390);
    assert_eq!(batch["kr"], 10);
    assert_eq!(batch["kc"], 1234);
    assert_eq!(batch["ki"], 0);
    assert_eq!(batch["ku"], 1998);
}

// go: internal/db/apikeys_usage_batch_test.go::TestGetApiKeyTokenUsageForKeysLegacySchema
#[test]
fn batch_api_key_usage_handles_legacy_schema() {
    let (_dir, repo) = legacy_repo();
    let keys = repo.get_api_keys().expect("read legacy keys");
    assert_eq!(keys.len(), 1);
    let batch = repo
        .get_api_key_token_usage_for_keys(&keys)
        .expect("legacy fallback");
    assert_eq!(batch["kl"], 15);
}

// go: internal/db/apikeys_usage_batch_test.go::TestGetApiKeyTokenUsageForKeysEmptyAndNil
#[test]
fn batch_api_key_usage_empty_and_degenerate() {
    let (_dir, repo) = setup();
    assert!(
        repo.get_api_key_token_usage_for_keys(&[])
            .expect("empty page")
            .is_empty()
    );
    let degenerate = [ApiKey {
        id: "".into(),
        key: "sk-x".into(),
        name: None,
        machine_id: None,
        is_active: 1,
        created_at: String::new(),
        key_hash: None,
        lookup_hash: None,
        key_display: None,
        extra: Default::default(),
    }];
    assert!(
        repo.get_api_key_token_usage_for_keys(&degenerate)
            .expect("degenerate page")
            .is_empty()
    );
}

// go: internal/db/apikeys_usage_batch_test.go::TestGetApiKeyTokenUsageForKeysQueryPlan
#[test]
fn batch_api_key_usage_uses_both_ledger_indexes() {
    let (_dir, repo) = setup();
    let key = "sk-plan-key-0000000000000001";
    create_key(&repo, "kp", key);
    let plan = repo.db().with(|conn| {
        let mut statement = conn.prepare("EXPLAIN QUERY PLAN WITH k(keyId,rawKey,maskedKey,mark) AS (VALUES (?,?,?,?)) SELECT k.keyId,(SELECT COALESCE(SUM(COALESCE(u.promptTokens,0)+COALESCE(u.completionTokens,0)),0) FROM usageHistory u WHERE (u.clientKey=k.maskedKey OR u.apiKey=k.rawKey OR u.apiKey=k.maskedKey) AND u.id>k.mark) FROM k")
            .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
        let rows = statement.query_map(rusqlite::params!["kp", key, "sk-plan-***0001", 0], |row| row.get::<_, String>(3))
            .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(|error| busbar_db::Error::Db(error.to_string()))
    }).expect("explain batch quota query").join("\n");
    assert!(
        !plan.contains("SCAN usageHistory"),
        "batch query scans ledger: {plan}"
    );
    assert!(
        plan.contains("idx_uh_apikey_tok"),
        "batch query misses api key index: {plan}"
    );
    assert!(
        plan.contains("idx_uh_clientkey_tok"),
        "batch query misses client key index: {plan}"
    );
}
