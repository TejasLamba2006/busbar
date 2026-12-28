use busbar_db::{Db, repo::Repo, schema};
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("db1-budget-plan.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

// go: internal/db/budget_spend_test.go::TestSpendForKeySinceQueryPlan
#[test]
fn spend_for_key_since_query_plan_uses_ledger_indexes() {
    let (_dir, repo) = setup();
    let raw_key = "sk-plan-budget-0000000000000001";
    let masked = "sk-plan-b***0001";
    for floor in [None, Some("2026-11-01T00:00:00Z")] {
        let mut query = String::from(
            "EXPLAIN QUERY PLAN SELECT COALESCE(SUM(CAST(ROUND(COALESCE(cost,0.0)*1000000) AS INTEGER)),0),COALESCE(SUM(COALESCE(promptTokens,0)+COALESCE(completionTokens,0)),0) FROM usageHistory WHERE (clientKey=? OR apiKey=? OR apiKey=?)",
        );
        let plans = repo
            .db()
            .with(|conn| {
                if let Some(cutoff) = floor {
                    query.push_str(" AND timestamp>=?");
                    let mut stmt = conn
                        .prepare(&query)
                        .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
                    let rows = stmt
                        .query_map(rusqlite::params![masked, raw_key, masked, cutoff], |row| {
                            row.get::<_, String>(3)
                        })
                        .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
                    rows.collect::<rusqlite::Result<Vec<_>>>()
                        .map_err(|error| busbar_db::Error::Db(error.to_string()))
                } else {
                    let mut stmt = conn
                        .prepare(&query)
                        .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
                    let rows = stmt
                        .query_map(rusqlite::params![masked, raw_key, masked], |row| {
                            row.get::<_, String>(3)
                        })
                        .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
                    rows.collect::<rusqlite::Result<Vec<_>>>()
                        .map_err(|error| busbar_db::Error::Db(error.to_string()))
                }
            })
            .expect("explain spend query")
            .join("\n");
        assert!(
            !plans.contains("SCAN usageHistory"),
            "query plan scans ledger: {plans}"
        );
        assert!(
            plans.contains("idx_uh_clientkey_tok"),
            "client-key index absent from plan: {plans}"
        );
        assert!(
            plans.contains("idx_uh_apikey_tok"),
            "API-key index absent from plan: {plans}"
        );
    }
}
