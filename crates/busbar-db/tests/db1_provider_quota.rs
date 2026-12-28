use busbar_db::{Db, repo::Repo, schema};
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::Duration;
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("db1-quota.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

fn node(repo: &Repo, id: &str) {
    repo.create_provider_node(id, Some("custom"), Some(id), &serde_json::Map::new())
        .expect("create node");
}

fn ledger(repo: &Repo, _id: i64, provider: &str, prompt: i64, completion: i64, timestamp: &str) {
    repo.db().with(|conn| conn.execute("INSERT INTO usageHistory(timestamp,provider,model,connectionId,apiKey,clientKey,endpoint,promptTokens,completionTokens,cost,status,tokens,meta) VALUES(?,?,'glm-5.3','conn','upstream','unrelated','/v1',?,?,0.01,'success','{}','')", rusqlite::params![timestamp,provider,prompt,completion]).map_err(|error| busbar_db::Error::Db(error.to_string())).map(|_| ())).expect("seed ledger");
}

fn carry(repo: &Repo, id: &str) -> i64 {
    repo.db().with(|conn| conn.query_row("SELECT COALESCE((SELECT tokens FROM providerLedgerCarryover WHERE providerId=?),0)", [id], |row| row.get(0)).map_err(|error| busbar_db::Error::Db(error.to_string()))).expect("read carryover")
}

// go: internal/db/provider_quota_test.go::TestProviderTokenUsage_SumsOnlyThisNode
#[test]
fn provider_token_usage_sums_only_node() {
    let (_dir, repo) = setup();
    node(&repo, "node-a");
    node(&repo, "node-b");
    ledger(&repo, 0, "node-a", 300, 50, "2026-01-01T00:00:00Z");
    ledger(&repo, 0, "node-a", 100, 25, "2026-01-02T00:00:00Z");
    ledger(&repo, 0, "node-b", 1000, 500, "2026-01-03T00:00:00Z");
    assert_eq!(repo.provider_token_usage("node-a").expect("usage"), 475);
}

// go: internal/db/provider_quota_test.go::TestProviderTokenUsage_RespectsTheResetMark
#[test]
fn provider_token_usage_respects_reset_mark() {
    let (_dir, repo) = setup();
    node(&repo, "node-a");
    ledger(&repo, 1, "node-a", 300, 50, "2026-01-01T00:00:00Z");
    ledger(&repo, 2, "node-a", 100, 25, "2026-01-02T00:00:00Z");
    repo.reset_provider_quota("node-a").expect("reset quota");
    ledger(&repo, 3, "node-a", 40, 10, "2026-01-03T00:00:00Z");
    assert_eq!(
        repo.provider_token_usage("node-a")
            .expect("usage after reset"),
        50
    );
}

// go: internal/db/provider_quota_test.go::TestProviderTokenUsage_AddsTheCarryover
#[test]
fn provider_token_usage_adds_carryover() {
    let (_dir, repo) = setup();
    node(&repo, "node-a");
    repo.db().with(|conn| conn.execute("INSERT INTO providerLedgerCarryover(providerId,tokens,updatedAt) VALUES('node-a',900,'2026-01-01')", []).map_err(|error| busbar_db::Error::Db(error.to_string())).map(|_| ())).expect("seed carryover");
    ledger(&repo, 0, "node-a", 100, 0, "2026-01-02T00:00:00Z");
    assert_eq!(repo.provider_token_usage("node-a").expect("usage"), 1000);
}

// go: internal/db/provider_quota_test.go::TestResetProviderQuota_UnknownNode
#[test]
fn reset_provider_quota_unknown_node() {
    let (_dir, repo) = setup();
    assert!(repo.reset_provider_quota("node-missing").is_err());
    assert!(repo.reset_provider_quota("").is_err());
}

// go: internal/db/provider_quota_test.go::TestResetProviderQuota_ClearsCarryover
#[test]
fn reset_provider_quota_clears_carryover() {
    let (_dir, repo) = setup();
    node(&repo, "node-a");
    repo.db().with(|conn| conn.execute("INSERT INTO providerLedgerCarryover(providerId,tokens,updatedAt) VALUES('node-a',900,'2026-01-01')", []).map_err(|error| busbar_db::Error::Db(error.to_string())).map(|_| ())).expect("seed carryover");
    repo.reset_provider_quota("node-a").expect("reset");
    assert_eq!(carry(&repo, "node-a"), 0);
    assert_eq!(repo.provider_token_usage("node-a").expect("usage"), 0);
}

// go: internal/db/provider_quota_test.go::TestPruneUsageHistory_ProviderSpendInvariant
#[test]
fn prune_usage_history_preserves_provider_spend() {
    let (_dir, repo) = setup();
    node(&repo, "node-a");
    node(&repo, "node-b");
    let now = chrono::Utc::now();
    ledger(
        &repo,
        1,
        "node-a",
        300,
        50,
        &(now - chrono::Duration::days(100)).to_rfc3339(),
    );
    ledger(
        &repo,
        2,
        "node-a",
        100,
        25,
        &(now - chrono::Duration::days(40)).to_rfc3339(),
    );
    ledger(
        &repo,
        3,
        "node-a",
        40,
        10,
        &(now - chrono::Duration::days(2)).to_rfc3339(),
    );
    ledger(
        &repo,
        4,
        "node-b",
        1000,
        500,
        &(now - chrono::Duration::days(50)).to_rfc3339(),
    );
    let before = repo.provider_token_usage("node-a").expect("before");
    let result = repo
        .prune_usage_history(Duration::from_secs(30 * 24 * 3600))
        .expect("prune");
    assert_eq!(result.rows, 3);
    assert_eq!(result.carried_tokens, 1975);
    assert_eq!(repo.provider_token_usage("node-a").expect("after"), before);
    assert_eq!(carry(&repo, "node-a"), 475);
    assert_eq!(carry(&repo, "node-b"), 1500);
}

// go: internal/db/provider_quota_test.go::TestPruneUsageHistory_ProviderResetIsNotReBanked
#[test]
fn prune_after_provider_reset_does_not_rebank_spend() {
    let (_dir, repo) = setup();
    node(&repo, "node-a");
    let now = chrono::Utc::now();
    ledger(
        &repo,
        1,
        "node-a",
        300,
        50,
        &(now - chrono::Duration::days(100)).to_rfc3339(),
    );
    ledger(
        &repo,
        2,
        "node-a",
        100,
        25,
        &(now - chrono::Duration::days(40)).to_rfc3339(),
    );
    repo.reset_provider_quota("node-a").expect("reset");
    repo.prune_usage_history(Duration::from_secs(30 * 24 * 3600))
        .expect("prune");
    assert_eq!(carry(&repo, "node-a"), 0);
    assert_eq!(
        repo.provider_token_usage("node-a")
            .expect("usage after reset/prune"),
        0
    );
}

// go: internal/db/provider_quota_spend_test.go::TestProviderTokenUsage_IncrementalBaseMatchesLedger
#[test]
fn provider_token_usage_incremental_base_matches_ledger() {
    let (_dir, repo) = setup();
    node(&repo, "node-a");
    ledger(&repo, 0, "node-a", 300, 50, "2026-01-01T00:00:00Z");
    assert_eq!(
        repo.provider_token_usage("node-a").expect("first read"),
        350
    );
    ledger(&repo, 0, "node-a", 10, 5, "2026-01-02T00:00:00Z");
    assert_eq!(
        repo.provider_token_usage("node-a").expect("delta read"),
        365
    );
    repo.reset_provider_quota("node-a").expect("reset");
    ledger(&repo, 0, "node-a", 12, 3, "2026-01-03T00:00:00Z");
    assert_eq!(
        repo.provider_token_usage("node-a")
            .expect("post-reset read"),
        15
    );
}

// go: internal/db/provider_quota_spend_test.go::TestProviderTokenUsage_WarmPathIsUsed
#[test]
fn provider_token_usage_warm_path_is_used() {
    let (_dir, repo) = setup();
    node(&repo, "node-a");
    ledger(&repo, 0, "node-a", 10, 5, "2026-01-01T00:00:00Z");
    assert_eq!(repo.provider_token_usage("node-a").expect("cold"), 15);
    assert_eq!(repo.provider_token_usage("node-a").expect("warm"), 15);
    ledger(&repo, 0, "node-a", 7, 3, "2026-01-02T00:00:00Z");
    assert_eq!(repo.provider_token_usage("node-a").expect("warm delta"), 25);
}

// go: internal/db/provider_quota_spend_test.go::TestProviderTokenUsage_ConcurrentReadersAndWriters
#[test]
fn provider_token_usage_concurrent_readers_and_writers() {
    let (_dir, repo) = setup();
    node(&repo, "node-a");
    ledger(&repo, 0, "node-a", 100, 0, "2026-01-01T00:00:00Z");
    let barrier = Arc::new(Barrier::new(8));
    let readings = thread::scope(|scope| {
        let handles = (0..8)
            .map(|_| {
                let barrier = barrier.clone();
                let repo = &repo;
                scope.spawn(move || {
                    barrier.wait();
                    repo.provider_token_usage("node-a")
                        .expect("concurrent read")
                })
            })
            .collect::<Vec<_>>();
        handles
            .into_iter()
            .map(|handle| handle.join().expect("reader thread"))
            .collect::<Vec<_>>()
    });
    assert!(readings.iter().all(|tokens| *tokens >= 100));
    for _ in 0..8 {
        ledger(&repo, 0, "node-a", 2, 1, "2026-01-02T00:00:00Z");
    }
    assert_eq!(
        repo.provider_token_usage("node-a").expect("final read"),
        124
    );
}

// go: internal/db/provider_quota_spend_test.go::TestProviderTokenUsage_NullResetMarkReadsAsNeverReset
#[test]
fn provider_token_usage_null_reset_mark_reads_as_never_reset() {
    let (_dir, repo) = setup();
    node(&repo, "node-a");
    ledger(&repo, 0, "node-a", 100, 25, "2026-01-01T00:00:00Z");
    repo.db()
        .with(|conn| {
            conn.execute(
                "UPDATE providerNodes SET quotaResetId=NULL WHERE id='node-a'",
                [],
            )
            .map_err(|error| busbar_db::Error::Db(error.to_string()))
            .map(|_| ())
        })
        .expect("null reset mark");
    assert_eq!(repo.provider_token_usage("node-a").expect("usage"), 125);
}
