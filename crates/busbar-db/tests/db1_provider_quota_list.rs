use busbar_db::{Db, repo::Repo, schema};
use std::time::Instant;
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("db1-quota-list.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

fn node(repo: &Repo, id: &str) {
    repo.create_provider_node(id, Some("custom"), Some(id), &serde_json::Map::new())
        .expect("create node");
}

fn explain(repo: &Repo) -> Vec<String> {
    repo.db().with(|conn| {
        let mut statement=conn.prepare("EXPLAIN QUERY PLAN SELECT COALESCE(SUM(COALESCE(promptTokens,0)+COALESCE(completionTokens,0)),0),COALESCE(MAX(id),0) FROM usageHistory WHERE provider=? AND id>?").map_err(|error|busbar_db::Error::Db(error.to_string()))?;
        let rows=statement.query_map(rusqlite::params!["node-a",0_i64],|row|row.get(3)).map_err(|error|busbar_db::Error::Db(error.to_string()))?;
        rows.collect::<rusqlite::Result<Vec<String>>>().map_err(|error|busbar_db::Error::Db(error.to_string()))
    }).expect("explain provider-node quota query")
}

// go: internal/db/provider_quota_list_test.go::TestProviderTokenUsageByNode_SeeksTheProviderIndex
#[test]
fn provider_token_usage_by_node_seeks_provider_index() {
    let (_dir, repo) = setup();
    let plan = explain(&repo).join("\n");
    assert!(
        plan.contains("idx_uh_prov_tok"),
        "provider covering index absent: {plan}"
    );
    assert!(
        plan.contains("COVERING INDEX"),
        "ledger read is not covering: {plan}"
    );
}

// go: internal/db/provider_quota_list_test.go::TestProviderTokenUsageByNode_DoesNotScanTheLedger
#[test]
fn provider_token_usage_by_node_does_not_scan_ledger() {
    let (_dir, repo) = setup();
    let plan = explain(&repo).join("\n");
    assert!(
        plan.contains("SEARCH usageHistory"),
        "expected indexed ledger seek: {plan}"
    );
}

// go: internal/db/provider_quota_list_test.go::TestProviderTokenUsageByNode_ReadsOnlyTheNodesLedger
#[test]
fn provider_token_usage_by_node_reads_only_node_ledger() {
    let (_dir, repo) = setup();
    node(&repo, "node-a");
    node(&repo, "node-b");
    repo.db().with(|conn| {
        conn.execute("INSERT INTO usageHistory(id,timestamp,provider,promptTokens,completionTokens) VALUES(1,'2026-01-01','node-a',100,50),(2,'2026-01-02','node-a',200,100),(3,'2026-01-03','openai',100,50)",[]).map_err(|error|busbar_db::Error::Db(error.to_string()))?;
        conn.execute("UPDATE providerNodes SET quotaResetId=2 WHERE id='node-a'",[]).map_err(|error|busbar_db::Error::Db(error.to_string()))?;
        conn.execute("INSERT INTO usageHistory(id,timestamp,provider,promptTokens,completionTokens) VALUES(4,'2026-01-04','node-a',7,3)",[]).map_err(|error|busbar_db::Error::Db(error.to_string()))?;
        Ok(())
    }).expect("seed history");
    assert_eq!(
        repo.provider_token_usage("node-a").expect("node A usage"),
        10
    );
    assert_eq!(
        repo.provider_token_usage("node-b").expect("node B usage"),
        0
    );
}

// go: internal/db/provider_quota_list_test.go::TestProviderTokenUsageByNode_AddsTheCarryover
#[test]
fn provider_token_usage_by_node_adds_carryover() {
    let (_dir, repo) = setup();
    node(&repo, "node-a");
    repo.db().with(|conn| conn.execute("INSERT INTO providerLedgerCarryover(providerId,tokens,updatedAt) VALUES('node-a',900,'2026-01-01')",[]).map_err(|error|busbar_db::Error::Db(error.to_string())).map(|_|())).expect("carryover");
    assert_eq!(
        repo.provider_token_usage("node-a").expect("quota usage"),
        900
    );
}

// go: internal/db/provider_quota_list_test.go::TestProviderTokenUsageByNode_ReportsEveryNode
#[test]
fn provider_token_usage_by_node_reports_every_node() {
    let (_dir, repo) = setup();
    node(&repo, "node-a");
    node(&repo, "node-b");
    assert_eq!(repo.provider_token_usage("node-a").expect("node A"), 0);
    assert_eq!(repo.provider_token_usage("node-b").expect("node B"), 0);
}

// go: internal/db/provider_quota_list_test.go::TestUsageHistoryProviderIndexCoversTheTokenSum
#[test]
fn usage_history_provider_index_covers_token_sum() {
    let (_dir, repo) = setup();
    let sql: String = repo
        .db()
        .with(|conn| {
            conn.query_row(
                "SELECT sql FROM sqlite_master WHERE type='index' AND name='idx_uh_prov_tok'",
                [],
                |row| row.get(0),
            )
            .map_err(|error| busbar_db::Error::Db(error.to_string()))
        })
        .expect("read index DDL");
    for col in ["provider", "id", "promptTokens", "completionTokens"] {
        assert!(sql.contains(col), "index omits {col}: {sql}");
    }
    let narrow: i64 = repo
        .db()
        .with(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name='idx_uh_provider'",
                [],
                |row| row.get(0),
            )
            .map_err(|error| busbar_db::Error::Db(error.to_string()))
        })
        .expect("probe narrow index");
    assert_eq!(narrow, 0);
}

// go: internal/db/provider_quota_list_test.go::TestUsageHistoryProviderIndexAddedOnUpgrade
#[test]
fn usage_history_provider_index_added_on_upgrade() {
    let (_dir, repo) = setup();
    repo.db().with(|conn| { conn.execute_batch("DROP INDEX IF EXISTS idx_uh_prov_tok; CREATE INDEX idx_uh_provider ON usageHistory(provider);").map_err(|error|busbar_db::Error::Db(error.to_string())) }).expect("restore legacy index shape");
    schema::ensure_core_schema(repo.db()).expect("upgrade schema");
    let (composite,narrow):(i64,i64)=repo.db().with(|conn|conn.query_row("SELECT SUM(name='idx_uh_prov_tok'),SUM(name='idx_uh_provider') FROM sqlite_master WHERE type='index' AND name IN ('idx_uh_prov_tok','idx_uh_provider')",[],|row|Ok((row.get(0)?,row.get(1)?))).map_err(|error|busbar_db::Error::Db(error.to_string()))).expect("probe indexes");
    assert_eq!((composite, narrow), (1, 0));
}

// go: internal/db/provider_quota_list_test.go::TestProviderTokenUsageByNode_PrefersTheCoveringIndex
#[test]
fn provider_token_usage_by_node_prefers_covering_index() {
    let (_dir, repo) = setup();
    repo.db()
        .with(|conn| {
            conn.execute("CREATE INDEX idx_uh_provider ON usageHistory(provider)", [])
                .map_err(|error| busbar_db::Error::Db(error.to_string()))
                .map(|_| ())
        })
        .expect("create legacy index");
    assert!(explain(&repo).join("\n").contains("idx_uh_prov_tok"));
}

// go: internal/db/provider_quota_list_test.go::TestProviderTokenUsageByNode_ScalesWithNodesNotLedger
#[test]
fn provider_token_usage_by_node_scales_with_nodes_not_ledger() {
    let (_dir, repo) = setup();
    node(&repo, "node-a");
    let start = Instant::now();
    repo.provider_token_usage("node-a")
        .expect("empty-ledger read");
    let own = start.elapsed();
    repo.db().with(|conn| conn.execute("WITH RECURSIVE seq(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM seq WHERE x<5000) INSERT INTO usageHistory(timestamp,provider,model,promptTokens,completionTokens) SELECT '2026-01-01','openai','m',100,50 FROM seq",[]).map_err(|error|busbar_db::Error::Db(error.to_string())).map(|_|())).expect("seed unrelated ledger");
    let start = Instant::now();
    repo.provider_token_usage("node-a")
        .expect("node usage after unrelated traffic");
    assert!(start.elapsed() < own * 4 + std::time::Duration::from_millis(20));
}
