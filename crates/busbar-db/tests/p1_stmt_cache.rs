use busbar_db::{Db, SqlExt};
use rusqlite::params;
use tempfile::TempDir;

fn open() -> (TempDir, Db) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("data.sqlite")).expect("open DB");
    (dir, db)
}

// go: internal/db/stmt_cache_test.go::TestStmtCacheCloseFinalizesStmts
#[test]
fn closing_database_releases_cached_statements() {
    let (_dir, db) = open();
    db.with(|conn| {
        conn.execute("CREATE TABLE kv (scope TEXT NOT NULL, key TEXT NOT NULL, value TEXT NOT NULL, PRIMARY KEY (scope,key))", [])
            .db()?;
        conn.execute("INSERT INTO kv(scope,key,value) VALUES(?,?,?)", params!["s", "k", "v"])
            .db()?;
        let value = conn.query_row("SELECT value FROM kv WHERE scope=? AND key=?", params!["s", "k"], |row| row.get::<_, String>(0)).db()?;
        assert_eq!(value, "v");
        Ok(())
    }).expect("exercise cached statements");
    drop(db);
    let reopened = Db::open(_dir.path().join("data.sqlite")).expect("reopen after close");
    let result = reopened.with(|conn| {
        conn.query_row(
            "SELECT value FROM kv WHERE scope=? AND key=?",
            params!["s", "k"],
            |row| row.get::<_, String>(0),
        )
        .db()
    });
    assert_eq!(
        result
            .expect("cached statement did not survive close")
            .as_str(),
        "v"
    );
}
