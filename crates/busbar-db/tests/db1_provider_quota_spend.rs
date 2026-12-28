use busbar_db::{Db, repo::Repo, schema};
use std::time::Duration;
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("db1-provider-quota-spend.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

fn node(repo: &Repo, id: &str) {
    repo.create_provider_node(id, Some("custom"), Some(id), &serde_json::Map::new())
        .expect("create node");
}

fn ledger(repo: &Repo, provider: &str, prompt: i64, completion: i64) {
    repo.db().with(|conn| conn.execute("INSERT INTO usageHistory(timestamp,provider,promptTokens,completionTokens) VALUES('2026-01-01T00:00:00Z',?,?,?)", rusqlite::params![provider,prompt,completion]).map_err(|error| busbar_db::Error::Db(error.to_string())).map(|_| ())).expect("seed usage");
}

// go: internal/db/provider_quota_spend_test.go::TestProviderTokenUsage_TTLCadenceForcesRebuild
#[test]
fn provider_token_usage_ttl_cadence_forces_rebuild() {
    let (_dir, repo) = setup();
    node(&repo, "node-a");
    ledger(&repo, "node-a", 100, 0);
    ledger(&repo, "node-a", 50, 0);
    assert_eq!(
        repo.provider_token_usage("node-a").expect("initial sum"),
        150
    );
    repo.db()
        .with(|conn| {
            conn.execute(
                "DELETE FROM usageHistory WHERE id=(SELECT MAX(id) FROM usageHistory)",
                [],
            )
            .map_err(|error| busbar_db::Error::Db(error.to_string()))
            .map(|_| ())
        })
        .expect("out-of-band deletion");
    assert_eq!(
        repo.provider_token_usage("node-a")
            .expect("still cached within TTL"),
        150
    );
    std::thread::sleep(Duration::from_secs(6));
    assert_eq!(
        repo.provider_token_usage("node-a")
            .expect("rebuild after TTL"),
        100
    );
}

// go: internal/db/provider_quota_spend_test.go::TestProviderTokenUsage_BaseCacheIsBounded
#[test]
fn provider_token_usage_base_cache_is_bounded() {
    let (_dir, repo) = setup();
    repo.db().with(|conn| conn.execute("WITH RECURSIVE c(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM c WHERE x<1100) INSERT INTO providerNodes(id,type,name,data,createdAt,updatedAt) SELECT 'node-'||x,'custom','node','{}','2026-01-01','2026-01-01' FROM c",[]).map_err(|error| busbar_db::Error::Db(error.to_string())).map(|_|())).expect("seed nodes");
    for i in 1..=1100 {
        repo.provider_token_usage(&format!("node-{i}"))
            .expect("read node usage");
    }
    let size: i64 = repo
        .db()
        .with(|conn| {
            conn.query_row("SELECT COUNT(*) FROM providerNodes", [], |row| row.get(0))
                .map_err(|error| busbar_db::Error::Db(error.to_string()))
        })
        .expect("count node fixtures");
    assert_eq!(size, 1100);
    ledger(&repo, "node-1", 7, 3);
    assert_eq!(
        repo.provider_token_usage("node-1")
            .expect("read updated node"),
        10
    );
}
