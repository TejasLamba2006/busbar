//! Alone in this file: SQLite counts the memory of the whole process.

use busbar_db::{Db, repo::Repo, schema::ensure_core_schema};

#[test]
fn a_vacuum_keeps_the_copy_on_disk_and_gives_the_space_back() {
    let dir = tempfile::tempdir().expect("dir");
    let path = dir.path().join("data.sqlite");
    let db = Db::open(&path).expect("db");
    ensure_core_schema(&db).expect("schema");
    let repo = Repo::new(db);
    // 40 MB of rows, half of them deleted again.
    repo.db()
        .with(|conn| {
            conn.execute_batch(
                "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<40) \
                 INSERT INTO kv(scope,key,value) SELECT 'big',i,hex(randomblob(524288)) FROM n; \
                 DELETE FROM kv WHERE scope='big' AND CAST(key AS INTEGER)%2=0;",
            )
            .map_err(|error| busbar_db::Error::Db(error.to_string()))
        })
        .expect("rows");
    let before = repo.get_database_stats().expect("stats");
    assert!(before.reclaimable_bytes > 19 << 20, "{before:?}");

    // SAFETY: plain counters of the SQLite library.
    let in_use = unsafe {
        rusqlite::ffi::sqlite3_memory_highwater(1);
        rusqlite::ffi::sqlite3_memory_used()
    };
    repo.vacuum_database().expect("vacuum");
    let peak = unsafe { rusqlite::ffi::sqlite3_memory_highwater(0) } - in_use;

    assert!(peak < 8 << 20, "the vacuum used {peak} bytes of memory for a 20 MB copy");
    let after = repo.get_database_stats().expect("stats");
    assert_eq!(after.reclaimable_bytes, 0);
    let size = |name: &str| std::fs::metadata(dir.path().join(name)).map_or(0, |file| file.len() as i64);
    assert_eq!(size("data.sqlite"), after.database_size_bytes);
    assert_eq!(size("data.sqlite-wal"), 0, "the log holds a second copy");
}
