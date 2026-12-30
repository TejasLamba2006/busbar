use chrono::Utc;
use busbar_db::repo::{GuardrailPolicy, GuardrailPolicyStore, Repo, SemanticCacheBackend};
use busbar_db::{Db, schema};
use busbar_policy::guardrails::PolicyStore;
use busbar_policy::semanticcache::{Entry, PersistentLruStore, Store};
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;

fn db() -> (TempDir, Db) {
    let dir = tempfile::tempdir().expect("temp dir");
    let db = Db::open(dir.path().join("policy.sqlite")).expect("open");
    schema::ensure_all(&db).expect("schema");
    (dir, db)
}

fn raw<T>(db: &Db, f: impl FnOnce(&rusqlite::Connection) -> rusqlite::Result<T>) -> T {
    db.with(|c| f(c).map_err(|e| busbar_db::Error::Db(e.to_string())))
        .expect("raw query")
}

fn store_of(db: &Db) -> Arc<PersistentLruStore> {
    Arc::new(PersistentLruStore::new(
        Some(Arc::new(SemanticCacheBackend(db.clone()))),
        10,
        Duration::from_secs(3600),
    ))
}

fn entry(key: &str, model: &str) -> Entry {
    Entry {
        key: key.into(),
        model: model.into(),
        response_body: b"{}".to_vec(),
        content_type: "application/json".into(),
        stored_at: Some(Utc::now()),
        ..Entry::default()
    }
}

// go: internal/guardrails/sql_policy_store_test.go::TestSQLPolicyStoreFiltersOnTheBoundBool
#[test]
fn sql_policy_store_filters_on_the_bound_bool() {
    let (_dir, db) = db();
    let repo = Arc::new(Repo::new(db));
    for (scope_id, enabled) in [("", 1), ("model:disabled-twin", 0)] {
        repo.create_guardrail_policy(&GuardrailPolicy {
            id: uuid::Uuid::new_v4().to_string(),
            tenant_id: String::new(),
            scope: "provider".into(),
            scope_id: scope_id.into(),
            name: "policy".into(),
            enabled,
            config: serde_json::json!({}),
            created_at: String::new(),
            updated_at: String::new(),
            extra: Default::default(),
        })
        .expect("seed policy");
    }
    let store = GuardrailPolicyStore(repo);
    let policies = store.list_guardrail_policies("provider", "").unwrap();
    assert_eq!(policies.len(), 1, "want exactly the enabled one");
    let all = store
        .list_all_guardrail_policies()
        .expect("bulk capability")
        .unwrap();
    assert_eq!(
        all.get(&("provider".to_owned(), String::new()))
            .map_or(0, Vec::len),
        1
    );
    assert_eq!(
        all.get(&("provider".to_owned(), "model:disabled-twin".to_owned()))
            .map_or(0, Vec::len),
        0,
        "the disabled twin leaked into the bulk read"
    );
}

/// The dashboard sends the rules as text. Betas up to 8 stored that text encoded twice, which no
/// check could read, so a saved policy did nothing.
#[test]
fn a_policy_saved_as_text_is_enforced() {
    use busbar_policy::guardrails::{Target, resolve};
    let (_dir, db) = db();
    let repo = Arc::new(Repo::new(db.clone()));
    let rules = r#"{"detectors":["secrets"],"action":"block"}"#;
    repo.create_guardrail_policy(&GuardrailPolicy {
        id: "p".into(),
        tenant_id: String::new(),
        scope: "global".into(),
        scope_id: String::new(),
        name: "policy".into(),
        enabled: 1,
        config: rules.into(),
        created_at: String::new(),
        updated_at: String::new(),
        extra: Default::default(),
    })
    .expect("save policy");
    let stored: String = raw(&db, |c| c.query_row("SELECT config FROM guardrail_policies", [], |r| r.get(0)));
    assert_eq!(stored, rules);
    let store = GuardrailPolicyStore(repo);
    assert!(resolve(Some(&store), &Target::default()).unwrap().is_some());

    let twice = serde_json::to_string(rules).unwrap();
    raw(&db, |c| c.execute("UPDATE guardrail_policies SET config=?", [&twice]));
    assert!(resolve(Some(&store), &Target::default()).unwrap().is_some(), "a policy saved by an older beta");
}

// go: internal/semanticcache/persistent_store_test.go::TestPersistentLRUStore_WriteThroughAndHydrate
#[test]
fn write_through_and_hydrate() {
    let (_dir, db) = db();
    let store1 = store_of(&db);
    store1.put("key-1", entry("key-1", "gpt-4o")).unwrap();
    store1.put("key-2", entry("key-2", "claude-3-5")).unwrap();
    assert_eq!((store1.len(), store1.db_len()), (2, 2));

    store1.record_hit("key-1", 50);
    let got = store1.get("key-1").expect("present");
    assert_eq!(
        (got.hit_count, got.tokens_saved),
        (1, 50),
        "hit updated in RAM"
    );
    let (hits, saved): (i64, i64) = raw(&db, |c| {
        c.query_row(
            "SELECT hitCount, tokensSaved FROM semanticCacheEntries WHERE key = 'key-1'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
    });
    assert_eq!((hits, saved), (1, 50), "hit in DB");

    let store2 = store_of(&db);
    assert_eq!(store2.len(), 2, "hydrated");
    let hydrated = store2.get("key-1").expect("key-1 present after hydration");
    assert_eq!((hydrated.model.as_str(), hydrated.hit_count), ("gpt-4o", 1));

    assert!(store2.delete("key-1"));
    assert_eq!(store2.db_len(), 1);
    store2.clear();
    assert_eq!((store2.len(), store2.db_len()), (0, 0));
}

// go: internal/semanticcache/persistent_store_test.go::TestPersistentLRUStore_Janitor
#[test]
fn janitor_prunes_expired_db_entries() {
    let (_dir, db) = db();
    let ttl = Duration::from_millis(20);
    let store = Arc::new(PersistentLruStore::new(
        Some(Arc::new(SemanticCacheBackend(db.clone()))),
        10,
        ttl,
    ));
    let mut old = entry("expired-key", "gpt-4o");
    old.stored_at = Some(Utc::now() - chrono::Duration::milliseconds(50));
    store.put("expired-key", old).unwrap();
    store.start_janitor_every(Duration::from_millis(10));
    std::thread::sleep(Duration::from_millis(60));
    assert_eq!(store.db_len(), 0, "janitor must prune expired DB entries");
    store.close();
}

// go: internal/semanticcache/persistent_store_test.go::TestPersistentLRUStore_InvalidateByModelAndPrefix_PrefixOnlyRealDB
#[test]
fn invalidate_prefix_only_real_db() {
    let (_dir, db) = db();
    let store = store_of(&db);
    for (k, m) in [
        ("prefixA-model1", "model-1"),
        ("prefixA-model2", "model-2"),
        ("prefixB-model1", "model-1"),
    ] {
        store.put(k, entry(k, m)).unwrap();
    }
    assert_eq!(store.db_len(), 3);
    assert_eq!(store.invalidate_by_model_and_prefix("", "prefixA"), 2);
    assert_eq!(store.len(), 1);
    assert_eq!(store.db_len(), 1);
    let keys: Vec<String> = raw(&db, |c| {
        let mut s = c.prepare("SELECT key FROM semanticCacheEntries")?;
        s.query_map([], |r| r.get(0))?.collect()
    });
    assert_eq!(keys, ["prefixB-model1"]);
    let store2 = store_of(&db);
    assert!(
        store2.get("prefixA-model1").is_none(),
        "prefixA-model1 reappeared after hydration"
    );
    assert!(
        store2.get("prefixB-model1").is_some(),
        "prefixB-model1 missing after hydration"
    );
}

// go: internal/semanticcache/persistent_store_test.go::TestPersistentLRUStore_InvalidateByModelAndPrefix_CaseInsensitiveRealDB
#[test]
fn invalidate_case_insensitive_real_db() {
    let (_dir, db) = db();
    let store = store_of(&db);
    store.put("caseA", entry("caseA", "GPT-4o")).unwrap();
    store.put("caseB", entry("caseB", "gpt-4o-mini")).unwrap();
    assert_eq!(store.invalidate_by_model_and_prefix("gpt-4o", ""), 1);
    assert_eq!((store.len(), store.db_len()), (1, 1));
    let store2 = store_of(&db);
    assert!(
        store2.get("caseA").is_none(),
        "the invalidated case-mismatched row reappeared after hydration"
    );
    assert!(
        store2.get("caseB").is_some(),
        "the unrelated row disappeared"
    );
}

// go: internal/semanticcache/persistent_store_test.go::TestPersistentLRUStore_HydrateSurfacesScanError
#[test]
fn hydrate_surfaces_scan_error() {
    let (_dir, db) = db();
    let store = store_of(&db);
    store.put("healthy", entry("healthy", "gpt-4o")).unwrap();
    raw(&db, |c| {
        c.execute(
            "INSERT INTO semanticCacheEntries (key, model, responseBody, contentType, storedAt, hitCount, tokensSaved) \
             VALUES ('corrupt', 'gpt-4o', x'7b7d', 'application/json', ?, 'not-a-number', 0)",
            [busbar_policy::semanticcache::format_stored_at(Utc::now())],
        )
    });
    let fresh = store_of(&db);
    assert!(
        fresh.hydrate().is_err(),
        "a nil error means the cache silently dropped every entry after the corrupt one"
    );
}

// go: internal/semanticcache/persistent_store_like_prefix_test.go::TestPersistentLRUStore_InvalidateByPrefixTreatsWildcardsLiterally
#[test]
fn invalidate_by_prefix_treats_wildcards_literally() {
    let (_dir, db) = db();
    let store = store_of(&db);
    store.put("abc1", entry("abc1", "gpt-4o")).unwrap();
    assert_eq!(store.db_len(), 1);
    assert_eq!(
        store.invalidate_by_model_and_prefix("", "ab_"),
        0,
        "no key starts with the literal prefix"
    );
    assert_eq!(
        store.db_len(),
        1,
        "the wildcard prefix over-deleted a cache row"
    );
}

#[test]
fn an_entry_that_leaves_the_full_cache_leaves_the_database_too() {
    let (_dir, db) = db();
    let store = store_of(&db);
    for i in 0..25 {
        store.put(&format!("k{i}"), entry(&format!("k{i}"), "m")).expect("put");
    }
    assert_eq!((store.len(), store.db_len()), (10, 10));
    let kept: Vec<String> = raw(&db, |c| {
        let mut rows = c.prepare("SELECT key FROM semanticCacheEntries ORDER BY rowid")?;
        rows.query_map([], |row| row.get(0))?.collect()
    });
    assert_eq!(kept, (15..25).map(|i| format!("k{i}")).collect::<Vec<_>>());
}
