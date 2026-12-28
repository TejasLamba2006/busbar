use chrono::{Duration, Utc};
use busbar_db::{Db, repo::Repo, schema};
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("thought-signatures.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

#[test]
fn test_thought_signature_schema_on_fresh_db() {
    let (_dir, repo) = setup();
    let count = repo
        .db()
        .with(|conn| {
            conn.query_row(
            "SELECT COUNT(1) FROM sqlite_master WHERE type='table' AND name='thoughtSignatures'",
            [],
            |row| row.get::<_, i64>(0),
        )
        .map_err(|error| busbar_db::Error::Db(error.to_string()))
        })
        .expect("inspect schema");
    assert_eq!(count, 1, "thoughtSignatures table missing on fresh schema");
}

#[test]
fn test_thought_signature_repo_round_trip() {
    let (_dir, repo) = setup();
    let now = Utc::now();
    let expires_at = now + Duration::hours(1);
    repo.save_thought_signature("k1", "sig-1", "gemini", expires_at)
        .expect("save signature");
    repo.save_thought_signature("k1", "sig-2", "gemini", expires_at)
        .expect("upsert signature");
    repo.save_thought_signature("k_stale", "old", "gemini", now - Duration::minutes(1))
        .expect("save stale signature");

    let rows = repo.load_thought_signatures(10).expect("load signatures");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].signature, "sig-2");
    assert_eq!(rows[0].expires_at.timestamp(), expires_at.timestamp());

    let pruned = repo
        .prune_thought_signatures(now)
        .expect("prune signatures");
    assert_eq!(pruned, 1);
}
