//! Statement-cache behaviour over rusqlite's per-connection `prepare_cached` LRU, which is what
//! `Db::open` sizes (`MAX_CACHED_STMTS`). The Go driver wrapper's prepare counters have no
//! rusqlite counterpart and are waived in `docs/waivers/db.json`.

use busbar_db::{Db, SqlExt};
use rusqlite::params;

fn open() -> (tempfile::TempDir, Db) {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path().join("data.sqlite")).expect("open");
    (dir, db)
}

#[test]
// go: internal/db/stmt_cache_test.go::TestStmtCacheResultsCorrect
fn stmt_cache_results_correct() {
    let (_dir, db) = open();
    db.with(|c| {
        c.execute(
            "CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT NOT NULL, n INTEGER)",
            [],
        )
        .db()?;
        for i in 1..=5i64 {
            c.prepare_cached("INSERT INTO t (id, name, n) VALUES (?, ?, ?)")
                .db()?
                .execute(params![i, format!("row{i}"), i * 10])
                .db()?;
        }
        // Repeat the reads so they hit the cache, not just the first prepare.
        for _ in 0..3 {
            let (name, n): (String, i64) = c
                .prepare_cached("SELECT name, n FROM t WHERE id = ?")
                .db()?
                .query_row([3], |r| Ok((r.get(0)?, r.get(1)?)))
                .db()?;
            assert_eq!((name.as_str(), n), ("row3", 30));
            let mut stmt = c
                .prepare_cached("SELECT id, name FROM t ORDER BY id")
                .db()?;
            let ids = stmt
                .query_map([], |r| r.get::<_, i64>(0))
                .db()?
                .collect::<rusqlite::Result<Vec<_>>>()
                .db()?;
            assert_eq!(ids.len(), 5);
        }
        Ok(())
    })
    .unwrap();
}

#[test]
// go: internal/db/stmt_cache_test.go::TestStmtCacheEvictionKeepsLivePreparedStmt
// go: internal/db/stmt_cache_test.go::TestStmtCachePreparedStmtPath
fn stmt_cache_eviction_keeps_live_prepared_stmt() {
    let (_dir, db) = open();
    db.with(|c| {
        c.set_prepared_statement_cache_capacity(4);
        c.execute("CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT)", [])
            .db()?;
        c.execute("INSERT INTO t (id, v) VALUES (1, 'one')", [])
            .db()?;
        let mut live = c.prepare("SELECT v FROM t WHERE id = ?").db()?;

        // More distinct one-shot queries than the cap, forcing eviction passes.
        for i in 0..10i64 {
            let n: i64 = c
                .prepare_cached(&format!("SELECT {i} AS n"))
                .db()?
                .query_row([], |r| r.get(0))
                .db()?;
            assert_eq!(n, i);
        }

        let v: String = live.query_row([1], |r| r.get(0)).db()?;
        assert_eq!(v, "one", "live statement after forced eviction");
        let v: String = c
            .prepare_cached("SELECT v FROM t WHERE id = ?")
            .db()?
            .query_row([1], |r| r.get(0))
            .db()?;
        assert_eq!(v, "one", "one-shot after eviction");
        Ok(())
    })
    .unwrap();
}

#[test]
// go: internal/db/stmt_cache_test.go::TestStmtCacheTransaction
fn stmt_cache_transaction() {
    let (_dir, db) = open();
    db.with(|c| {
        c.execute("CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT)", [])
            .db()?;
        const INSERT: &str = "INSERT INTO t (id, v) VALUES (?, ?)";
        let tx = c.unchecked_transaction().db()?;
        for i in 1..=3i64 {
            tx.prepare_cached(INSERT)
                .db()?
                .execute(params![i, "tx"])
                .db()?;
        }
        tx.commit().db()?;
        // Cached handles are connection-scoped, so they stay valid across commit.
        c.prepare_cached(INSERT)
            .db()?
            .execute(params![4, "post"])
            .db()?;
        let count: i64 = c
            .query_row("SELECT COUNT(*) FROM t", [], |r| r.get(0))
            .db()?;
        assert_eq!(count, 4);
        Ok(())
    })
    .unwrap();
}

#[test]
// go: internal/db/stmt_cache_test.go::TestStmtCacheCapBounded
fn stmt_cache_cap_bounded() {
    let (_dir, db) = open();
    db.with(|c| {
        c.set_prepared_statement_cache_capacity(4);
        c.execute("CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT)", [])
            .db()?;
        for i in 0..10i64 {
            // Distinct text per iteration (row count varies), like the IN (...) lists the batched
            // readers build.
            let rows = vec!["(?, ?)"; (i + 1) as usize].join(",");
            let sql = format!("INSERT INTO t (id, v) VALUES {rows} ON CONFLICT(id) DO UPDATE SET v=excluded.v");
            let args: Vec<rusqlite::types::Value> = (0..=i)
                .flat_map(|r| [r.into(), "v".to_owned().into()])
                .collect();
            c.prepare_cached(&sql)
                .db()?
                .execute(rusqlite::params_from_iter(args))
                .db()?;
        }
        let count: i64 = c
            .query_row("SELECT COUNT(*) FROM t", [], |r| r.get(0))
            .db()?;
        assert_eq!(count, 10);
        Ok(())
    })
    .unwrap();
}

#[test]
// go: internal/db/stmt_cache_test.go::TestStmtCachePing
fn stmt_cache_ping() {
    let (_dir, db) = open();
    db.with(|c| {
        let one: i64 = c.query_row("SELECT 1", [], |r| r.get(0)).db()?;
        assert_eq!(one, 1);
        Ok(())
    })
    .unwrap();
}
