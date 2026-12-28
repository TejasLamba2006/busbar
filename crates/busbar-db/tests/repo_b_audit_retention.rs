use chrono::{Duration, Utc};
use busbar_db::{
    Db,
    repo::{AUDIT_TENANT, Repo},
    schema,
};
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("audit-retention.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

#[test]
fn test_audit_delete_older_than_chunks_and_removes_all() {
    let (_dir, repo) = setup();
    let now = Utc::now();
    let old = now - Duration::hours(2);
    repo.db()
        .with(|conn| {
            for index in 0..7 {
                conn.execute(
                    "INSERT INTO audit_log(id,tenant_id,created_at) VALUES(?1,?2,?3)",
                    rusqlite::params![
                        format!("audit-old-{index}"),
                        AUDIT_TENANT,
                        old.timestamp_micros()
                    ],
                )
                .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
            }
            conn.execute(
                "INSERT INTO audit_log(id,tenant_id,created_at) VALUES('audit-new',?1,?2)",
                rusqlite::params![AUDIT_TENANT, now.timestamp_micros()],
            )
            .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
            Ok(())
        })
        .expect("seed audit rows");
    let removed = repo
        .audit()
        .delete_older_than(now - Duration::hours(1))
        .expect("delete expired audit rows");
    assert_eq!(removed, 7);
    let remaining = repo
        .db()
        .with(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM audit_log WHERE created_at<?1",
                [old.timestamp_micros()],
                |row| row.get::<_, i64>(0),
            )
            .map_err(|error| busbar_db::Error::Db(error.to_string()))
        })
        .expect("count remaining");
    assert_eq!(remaining, 0);
}
