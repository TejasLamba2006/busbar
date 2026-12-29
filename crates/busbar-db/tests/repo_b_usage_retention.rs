use busbar_db::{Db, repo::Repo, schema};
use std::time::Duration;
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("usage-retention.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

#[test]
fn test_count_expired_usage_history_matches_actual_prune() {
    let (_dir, repo) = setup();
    let old = "2000-01-01T00:00:00Z";
    repo.db().with(|conn| {
        for (index, timestamp) in [old, old, "2099-01-01T00:00:00Z"].into_iter().enumerate() {
            conn.execute("INSERT INTO usageHistory(timestamp,provider,model,promptTokens,completionTokens,cost,status) VALUES(?1,'p','m',10,5,0.25,'success')", [timestamp])
                .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
            let _ = index;
        }
        Ok(())
    }).expect("seed ledger");
    let (count, _) = repo
        .count_expired_usage_history(Duration::from_secs(60))
        .expect("count expired");
    let pruned = repo
        .prune_usage_history(Duration::from_secs(60))
        .expect("prune history");
    assert_eq!(pruned.rows as i64, count);
    assert_eq!(pruned.rows, 2);
}

#[test]
fn old_agent_sessions_go_with_the_usage_they_belong_to() {
    let (_dir, repo) = setup();
    let left = repo
        .db()
        .with(|conn| {
            for (id, seen) in [("old", "2000-01-01T00:00:00Z"), ("new", "2099-01-01T00:00:00Z")] {
                conn.execute(
                    "INSERT INTO agent_sessions(id,client_key,first_seen_at,last_seen_at) VALUES(?1,'k',?2,?2)",
                    [id, seen],
                )
                .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
            }
            Ok(())
        })
        .and_then(|()| repo.prune_usage_history(Duration::from_secs(60)))
        .and_then(|_| {
            repo.db().with(|conn| {
                conn.query_row("SELECT group_concat(id) FROM agent_sessions", [], |row| row.get::<_, String>(0))
                    .map_err(|error| busbar_db::Error::Db(error.to_string()))
            })
        })
        .expect("prune");
    assert_eq!(left, "new");
}

#[test]
fn test_usage_by_model_since_sums_per_model_in_window() {
    let (_dir, repo) = setup();
    let insert = |provider: &str,
                  model: &str,
                  timestamp: &str,
                  prompt: i64,
                  completion: i64,
                  cost: f64| {
        repo.db().with(|conn| conn.execute("INSERT INTO usageHistory(timestamp,provider,model,endpoint,promptTokens,completionTokens,cost,status,tokens) VALUES(?1,?2,?3,'/v1/chat/completions',?4,?5,?6,'success','{}')", rusqlite::params![timestamp, provider, model, prompt, completion, cost]).map_err(|error| busbar_db::Error::Db(error.to_string())).map(|_| ())).expect("seed usage");
    };
    insert("p", "a", "2026-12-18T11:50:00Z", 100, 50, 0.20);
    insert("p", "a", "2026-12-18T11:40:00Z", 100, 0, 0.10);
    insert("p", "b", "2026-12-18T11:30:00Z", 10, 0, 0.01);
    insert("p", "old", "2026-12-18T10:00:00Z", 5000, 0, 5.0);
    insert("q", "a", "2026-12-18T11:55:00Z", 7, 0, 0.0);
    let usage = repo
        .usage_by_model_since("2026-12-18T11:00:00Z")
        .expect("usage by model");
    let pa = usage.get("p\0a").expect("provider/model p/a");
    assert_eq!(pa.tokens, 250);
    assert!((pa.cost - 0.30).abs() < 0.0001);
    assert_eq!(usage.get("p\0b").expect("provider/model p/b").tokens, 10);
    assert_eq!(usage.get("q\0a").expect("provider/model q/a").tokens, 7);
    assert!(!usage.contains_key("p\0old"));
}
