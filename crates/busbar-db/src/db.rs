use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use busbar_core::{Error, Result};
use parking_lot::{Condvar, Mutex};
use rusqlite::{Connection, TransactionBehavior};

/// Map `rusqlite::Result` into the gateway error type (orphan rules forbid a `From` impl).
pub trait SqlExt<T> {
    fn db(self) -> Result<T>;
}
impl<T> SqlExt<T> for rusqlite::Result<T> {
    fn db(self) -> Result<T> {
        self.map_err(|e| Error::Db(e.to_string()))
    }
}

/// The statements every request runs, kept prepared on the connection: preparing one costs more
/// than running it.
pub(crate) trait CachedSql {
    fn execute_cached(&self, sql: &str, params: impl rusqlite::Params) -> rusqlite::Result<usize>;
    fn query_row_cached<T>(
        &self,
        sql: &str,
        params: impl rusqlite::Params,
        read: impl FnOnce(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
    ) -> rusqlite::Result<T>;
}
impl CachedSql for Connection {
    fn execute_cached(&self, sql: &str, params: impl rusqlite::Params) -> rusqlite::Result<usize> {
        self.prepare_cached(sql)?.execute(params)
    }
    fn query_row_cached<T>(
        &self,
        sql: &str,
        params: impl rusqlite::Params,
        read: impl FnOnce(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
    ) -> rusqlite::Result<T> {
        self.prepare_cached(sql)?.query_row(params, read)
    }
}

/// Pooled connections per database file.
pub const SQLITE_MAX_OPEN_CONNS: usize = 8;
const POOL_SIZE: usize = SQLITE_MAX_OPEN_CONNS;

/// Page-cache budget per connection in kibibytes (a negative `cache_size`). The pool multiplies it
/// out to a 32 MB process-wide ceiling: a larger cache pins a high resident-memory mark after the
/// retention prune, and the dashboard window fold does not measurably benefit from more.
pub const SQLITE_CACHE_SIZE_KB: i64 = -4000;

/// Per-connection pragmas applied to every pooled connection, in this order. `journal_mode` is
/// deliberately absent: it is a file-header property set once after opening.
pub const CONN_PRAGMAS: &[(&str, &str)] = &[
    ("busy_timeout", "5000"),
    ("synchronous", "NORMAL"),
    ("temp_store", "MEMORY"),
    // Windows cannot shrink a file that a connection has mapped, and SQLite does not report it:
    // compacting would seem to work and give nothing back.
    ("mmap_size", if cfg!(windows) { "0" } else { "30000000" }),
    ("cache_size", "-4000"),
    ("foreign_keys", "ON"),
];

/// The row reads a request path would otherwise repeat; [`Db::reads`] says how many this handle ran.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadKind {
    SettingsRow,
    ProviderNodes,
    ProviderConnections,
    ProviderAvailability,
    GuardrailPolicies,
}

struct Inner {
    path: PathBuf,
    idle: Mutex<Vec<Connection>>,
    cv: Condvar,
    reads: [AtomicU64; 5],
}

/// Cheap-to-clone handle over a small pool of WAL-mode SQLite connections.
///
/// * [`Db::with`] — synchronous; use from blocking contexts.
/// * [`Db::run`] — async; runs the closure on the tokio blocking pool. Prefer this in handlers.
#[derive(Clone)]
pub struct Db(Arc<Inner>);

impl Db {
    /// Open (creating parent dirs; chmod 0700 dir / 0600 file on unix) and apply pragmas:
    /// WAL, foreign_keys=ON, busy_timeout=5000, synchronous=NORMAL, temp_store=MEMORY.
    pub fn open(path: impl AsRef<Path>) -> Result<Db> {
        let path = path.as_ref().to_path_buf();
        // Taken as a file name, a DSN would silently start an empty database. The DSN carries a
        // password, so the message must not repeat it.
        if path.to_str().map(crate::engine::detect_engine) == Some(crate::engine::Engine::Postgres) {
            return Err(Error::Db(
                "PostgreSQL is not supported in this build; unset DATABASE_URL/DB_PATH or point it at a SQLite file".into(),
            ));
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
            // The database and its sidecars inherit this; a bare file name has no parent.
            if !parent.as_os_str().is_empty() {
                busbar_core::platform::restrict_to_user(parent);
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
            }
        }
        let mut conns = Vec::with_capacity(POOL_SIZE);
        for _ in 0..POOL_SIZE {
            conns.push(Self::connect(&path)?);
        }
        restrict_sqlite_modes(&path);
        Ok(Db(Arc::new(Inner {
            path,
            idle: Mutex::new(conns),
            cv: Condvar::new(),
            reads: Default::default(),
        })))
    }

    /// Counts one database read of `kind` (called by the reader itself, once per statement run).
    pub fn note_read(&self, kind: ReadKind) {
        self.0.reads[kind as usize].fetch_add(1, Ordering::Relaxed);
    }

    /// How many reads of `kind` ran through this database handle.
    pub fn reads(&self, kind: ReadKind) -> u64 {
        self.0.reads[kind as usize].load(Ordering::Relaxed)
    }

    fn connect(path: &Path) -> Result<Connection> {
        let mut c = Connection::open(path).db()?;
        // A deferred transaction that reads first cannot wait for another writer once it writes:
        // SQLite fails it at once, whatever the busy timeout.
        c.set_transaction_behavior(TransactionBehavior::Immediate);
        c.busy_timeout(Duration::from_millis(5000)).db()?;
        let mut pragmas = String::from("PRAGMA journal_mode=WAL;");
        for (name, value) in CONN_PRAGMAS {
            pragmas.push_str(&format!(" PRAGMA {name}={value};"));
        }
        c.execute_batch(&pragmas).db()?;
        c.set_prepared_statement_cache_capacity(MAX_CACHED_STMTS);
        Ok(c)
    }

    /// Re-assert the private modes on the database file, its `-wal`/`-shm`/`-journal` sidecars and
    /// its directory. SQLite creates the sidecars on the first write, after [`Db::open`] returns.
    pub fn restrict_modes(&self) {
        restrict_sqlite_modes(&self.0.path);
    }

    pub fn path(&self) -> &Path {
        &self.0.path
    }

    /// Borrow a pooled connection for the duration of `f`.
    pub fn with<R>(&self, f: impl FnOnce(&Connection) -> Result<R>) -> Result<R> {
        let conn = {
            let mut idle = self.0.idle.lock();
            loop {
                if let Some(c) = idle.pop() {
                    break c;
                }
                self.0.cv.wait(&mut idle);
            }
        };
        let guard = Returner {
            db: &self.0,
            conn: Some(conn),
        };
        f(guard.conn.as_ref().expect("connection present until drop"))
    }

    /// Async wrapper: runs `f` on the blocking pool.
    pub async fn run<R: Send + 'static>(
        &self,
        f: impl FnOnce(&Connection) -> Result<R> + Send + 'static,
    ) -> Result<R> {
        let db = self.clone();
        tokio::task::spawn_blocking(move || db.with(f))
            .await
            .map_err(|e| Error::Internal(format!("db task: {e}")))?
    }
}

/// Statements each connection keeps prepared for `prepare_cached` callers.
const MAX_CACHED_STMTS: usize = 256;

/// Tighten the directory holding `path` to 0700 and the file plus every sidecar SQLite may have
/// created to 0600. Best-effort: a sidecar that does not exist yet is skipped.
pub fn restrict_sqlite_modes(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Some(dir) = path.parent() {
            let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        }
        for suffix in ["", "-wal", "-shm", "-journal"] {
            let mut sibling = path.as_os_str().to_owned();
            sibling.push(suffix);
            let _ = std::fs::set_permissions(
                std::path::PathBuf::from(sibling),
                std::fs::Permissions::from_mode(0o600),
            );
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

static GLOBAL: Mutex<Option<Db>> = Mutex::new(None);

/// Open the process-wide database once. Later calls are no-ops that keep the first handle, so a
/// second boot never puts two pools on one file.
pub fn init_global_database(path: impl AsRef<Path>) -> Result<()> {
    let mut slot = GLOBAL.lock();
    if slot.is_none() {
        *slot = Some(Db::open(path)?);
    }
    Ok(())
}

/// The process-wide handle opened by [`init_global_database`].
pub fn get_connection() -> Result<Db> {
    GLOBAL.lock().clone().ok_or_else(|| {
        Error::Internal("database not initialized, call init_global_database first".into())
    })
}

/// Forget the process-wide handle so the next [`init_global_database`] opens a fresh one.
pub fn reset_global_database() {
    *GLOBAL.lock() = None;
}

/// Backend the process-wide handle talks to; SQLite when none is open.
pub fn current_engine() -> crate::engine::Engine {
    engine_of_handle(GLOBAL.lock().as_ref())
}

/// Engine of a handle. Every [`Db`] is SQLite; `None` reports the default engine.
pub fn engine_of_handle(_db: Option<&Db>) -> crate::engine::Engine {
    crate::engine::Engine::Sqlite
}

struct Returner<'a> {
    db: &'a Inner,
    conn: Option<Connection>,
}
impl Drop for Returner<'_> {
    fn drop(&mut self) {
        if let Some(c) = self.conn.take() {
            self.db.idle.lock().push(c);
            self.db.cv.notify_one();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pool_roundtrip_and_wal() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(dir.path().join("db").join("data.sqlite")).unwrap();
        db.with(|c| {
            c.execute("CREATE TABLE t(a)", []).db()?;
            c.execute("INSERT INTO t VALUES (1)", []).db()?;
            Ok(())
        })
        .unwrap();
        let (n, mode): (i64, String) = db
            .with(|c| {
                let n = c
                    .query_row("SELECT count(*) FROM t", [], |r| r.get(0))
                    .db()?;
                let m = c.query_row("PRAGMA journal_mode", [], |r| r.get(0)).db()?;
                Ok((n, m))
            })
            .unwrap();
        assert_eq!((n, mode.as_str()), (1, "wal"));
    }

    #[test]
    fn a_kept_statement_follows_a_schema_change_and_holds_no_lock() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(dir.path().join("data.sqlite")).unwrap();
        let read = |c: &Connection| c.query_row_cached("SELECT a FROM t WHERE a=?", [1], |r| r.get::<_, i64>(0)).db();
        db.with(|c| {
            c.execute_batch("CREATE TABLE t(b); INSERT INTO t VALUES(1); ALTER TABLE t ADD COLUMN a DEFAULT 1").db()?;
            assert_eq!(read(c)?, 1);
            // Another program changes the table and its index while the statement is kept.
            let other = Connection::open(dir.path().join("data.sqlite")).db()?;
            other.execute_batch("ALTER TABLE t DROP COLUMN b; CREATE INDEX i ON t(a); INSERT INTO t VALUES(2)").db()?;
            assert_eq!(read(c)?, 1);
            c.execute_cached("UPDATE t SET a=? WHERE a=?", [3, 2]).db()?;
            c.execute_batch("DROP TABLE t").db()?;
            assert!(read(c).is_err());
            Ok(())
        })
        .unwrap();
    }
}
