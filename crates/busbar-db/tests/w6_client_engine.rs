//! Ports of `internal/db` client and engine tests.

use busbar_db::engine::{Engine, detect_engine};
use busbar_db::{
    CONN_PRAGMAS, Db, SQLITE_CACHE_SIZE_KB, SQLITE_MAX_OPEN_CONNS, SqlExt, engine_of_handle,
};
use rusqlite::Connection;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

fn pragma_i64(conn: &Connection, name: &str) -> i64 {
    conn.query_row(&format!("PRAGMA {name};"), [], |r| r.get(0))
        .expect(name)
}

fn pragma_text(conn: &Connection, name: &str) -> String {
    conn.query_row(&format!("PRAGMA {name};"), [], |r| r.get(0))
        .expect(name)
}

#[test]
// go: internal/db/client_test.go::TestOpenDatabase
fn open_database() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path().join("test_db.sqlite")).expect("open");
    db.with(|c| {
        assert_eq!(pragma_text(c, "journal_mode"), "wal");
        assert_eq!(pragma_i64(c, "synchronous"), 1, "NORMAL");
        assert_eq!(pragma_i64(c, "foreign_keys"), 1);
        assert_eq!(pragma_i64(c, "busy_timeout"), 5000);
        Ok(())
    })
    .unwrap();
}

fn check_nested(db: &Db, depth: usize) {
    if depth == 0 {
        return;
    }
    db.with(|c| {
        assert_eq!(pragma_i64(c, "busy_timeout"), 5000);
        assert_eq!(pragma_i64(c, "synchronous"), 1);
        assert_eq!(pragma_i64(c, "foreign_keys"), 1);
        assert_eq!(pragma_i64(c, "temp_store"), 2, "MEMORY");
        assert_eq!(pragma_i64(c, "cache_size"), SQLITE_CACHE_SIZE_KB);
        assert_eq!(pragma_i64(c, "mmap_size"), if cfg!(windows) { 0 } else { 30_000_000 });
        assert_eq!(pragma_text(c, "journal_mode"), "wal");
        check_nested(db, depth - 1);
        Ok(())
    })
    .unwrap();
}

#[test]
// go: internal/db/client_test.go::TestPooledConnectionsPragma
fn pooled_connections_pragma() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path().join("pool.sqlite")).expect("open");
    // Nesting holds every pooled connection at once, so each one is inspected exactly once.
    check_nested(&db, SQLITE_MAX_OPEN_CONNS);
}

#[test]
// go: internal/db/client_test.go::TestSQLiteDSN
fn sqlite_conn_pragmas_contract() {
    // The pragma list is what reaches every pooled connection; a missing entry silently reverts
    // that connection to SQLite defaults. journal_mode must stay a post-open step.
    let got: Vec<String> = CONN_PRAGMAS
        .iter()
        .map(|(name, value)| format!("{name}({value})"))
        .collect();
    assert_eq!(
        got,
        vec![
            "busy_timeout(5000)".to_string(),
            "synchronous(NORMAL)".into(),
            "temp_store(MEMORY)".into(),
            format!("mmap_size({})", if cfg!(windows) { 0 } else { 30_000_000 }),
            format!("cache_size({SQLITE_CACHE_SIZE_KB})"),
            "foreign_keys(ON)".into(),
        ]
    );
    assert!(CONN_PRAGMAS.iter().all(|(name, _)| *name != "journal_mode"));
}

#[test]
// go: internal/db/client_test.go::TestTimeScanningAsString
fn time_scanning_as_string() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path().join("scan.sqlite")).expect("open");
    let stamp = "2026-07-18T12:34:56.789Z";
    let got: String = db
        .with(|c| {
            c.execute(
                "CREATE TABLE test_dates (id TEXT PRIMARY KEY, created_at TEXT NOT NULL)",
                [],
            )
            .db()?;
            c.execute(
                "INSERT INTO test_dates (id, created_at) VALUES (?, ?)",
                ["123", stamp],
            )
            .db()?;
            c.query_row(
                "SELECT created_at FROM test_dates WHERE id = ?",
                ["123"],
                |r| r.get(0),
            )
            .db()
        })
        .unwrap();
    assert_eq!(got, stamp);
}

#[test]
// go: internal/db/client_test.go::TestSQLiteCacheSizeCeiling
fn sqlite_cache_size_ceiling() {
    const {
        assert!(
            SQLITE_CACHE_SIZE_KB < 0,
            "negative so SQLite reads it as kibibytes"
        );
        assert!(
            SQLITE_CACHE_SIZE_KB > -64000,
            "a per-connection cache that large pins resident memory after the retention prune"
        );
    }
    // SQLite allocates whole pages, so round the per-connection budget up to a megabyte.
    let per_conn_mb = (-SQLITE_CACHE_SIZE_KB + 1023) / 1024;
    let total_mb = per_conn_mb * SQLITE_MAX_OPEN_CONNS as i64;
    assert!(total_mb <= 64, "pooled page cache = {total_mb} MB");
    assert_eq!(total_mb, 32);
    // The pragma list applied to connections carries the same budget.
    assert!(CONN_PRAGMAS.contains(&("cache_size", "-4000")));
    assert_eq!(SQLITE_CACHE_SIZE_KB, -4000);
}

#[cfg(unix)]
fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[cfg(unix)]
fn assert_mode(label: &str, path: &Path, want: u32) {
    assert_eq!(mode(path), want, "{label} mode = {:#o}", mode(path));
}

#[cfg(unix)]
fn sidecar(path: &Path, suffix: &str) -> std::path::PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(suffix);
    s.into()
}

#[cfg(unix)]
fn first_write(db: &Db) {
    db.with(|c| {
        c.execute("CREATE TABLE IF NOT EXISTS probe_t (id INTEGER)", [])
            .db()
    })
    .unwrap();
}

#[cfg(unix)]
#[test]
// go: internal/db/client_permissions_test.go::TestOpenDatabaseRestrictsFileAndDirPermissions
fn open_database_restricts_file_and_dir_permissions() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data.sqlite");
    let _db = Db::open(&path).expect("open");
    assert_mode("db file", &path, 0o600);
    assert_mode("db dir", dir.path(), 0o700);
}

#[cfg(unix)]
#[test]
// go: internal/db/client_permissions_test.go::TestRestrictSQLiteModesCoversSidecars
fn restrict_sqlite_modes_covers_sidecars() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data.sqlite");
    let db = Db::open(&path).expect("open");
    first_write(&db);
    // The sidecars must exist or the assertions below would prove nothing.
    for suffix in ["-wal", "-shm"] {
        assert!(
            sidecar(&path, suffix).exists(),
            "{suffix} after first write"
        );
    }
    db.restrict_modes();
    assert_mode("db file", &path, 0o600);
    assert_mode("db wal", &sidecar(&path, "-wal"), 0o600);
    assert_mode("db shm", &sidecar(&path, "-shm"), 0o600);
}

#[cfg(unix)]
#[test]
// go: internal/db/client_permissions_test.go::TestRestrictSQLiteModesTightensLooseSidecars
fn restrict_sqlite_modes_tightens_loose_sidecars() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data.sqlite");
    let db = Db::open(&path).expect("open");
    first_write(&db);
    for suffix in ["-wal", "-shm"] {
        let sibling = sidecar(&path, suffix);
        assert!(sibling.exists(), "{suffix}");
        std::fs::set_permissions(&sibling, std::fs::Permissions::from_mode(0o644)).unwrap();
    }
    db.restrict_modes();
    assert_mode("db wal after tighten", &sidecar(&path, "-wal"), 0o600);
    assert_mode("db shm after tighten", &sidecar(&path, "-shm"), 0o600);
}

#[cfg(unix)]
#[test]
// go: internal/db/client_permissions_test.go::TestOpenDatabaseTightensLoosePermissions
fn open_database_tightens_loose_permissions() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data.sqlite");
    drop(Db::open(&path).expect("open"));
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    let _db2 = Db::open(&path).expect("reopen");
    assert_mode("db file after reopen", &path, 0o600);
    assert_mode("db dir after reopen", dir.path(), 0o700);
}

#[cfg(unix)]
#[test]
// go: internal/db/client_permissions_test.go::TestOpenDatabaseMkdirAllCreatesPrivateDir
fn open_database_mkdir_all_creates_private_dir() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("fresh").join("nested");
    let path = dir.join("data.sqlite");
    let _db = Db::open(&path).expect("open");
    assert_mode("fresh db dir", &dir, 0o700);
    assert_mode("fresh db file", &path, 0o600);
}

#[cfg(unix)]
#[test]
// go: internal/db/client_engine_test.go::TestDetectEngine
fn detect_engine_by_dsn_shape() {
    let cases = [
        ("postgres://router:pw@db:5432/router", Engine::Postgres),
        ("postgresql://router:pw@db:5432/router", Engine::Postgres),
        (
            "postgres://router:pw@db:5432/router?sslmode=disable",
            Engine::Postgres,
        ),
        ("data.sqlite", Engine::Sqlite),
        ("/root/.9router/db/data.sqlite", Engine::Sqlite),
        (
            "/root/.9router/db/data.sqlite?_pragma=busy_timeout(5000)",
            Engine::Sqlite,
        ),
        ("", Engine::Sqlite),
        ("/data/postgres://backup", Engine::Sqlite),
    ];
    for (dsn, want) in cases {
        assert_eq!(detect_engine(dsn), want, "{dsn:?}");
    }
}

#[test]
// go: internal/db/client_engine_test.go::TestEngineOfHandle
fn engine_of_handle_sniffs_the_driver() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path().join("e.sqlite")).expect("open");
    assert_eq!(engine_of_handle(Some(&db)), Engine::Sqlite);
    assert_eq!(engine_of_handle(None), Engine::Sqlite);
}
