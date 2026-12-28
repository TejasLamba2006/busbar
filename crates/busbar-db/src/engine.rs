//! SQL engine selection. The gateway runs on SQLite; a `postgres://` DSN is recognised only so
//! `Db::open` can refuse it.

/// Backend a DSN selects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Engine {
    Sqlite,
    Postgres,
}

/// A `postgres://` or `postgresql://` prefix selects PostgreSQL; anything else is a SQLite path.
pub fn detect_engine(dsn: &str) -> Engine {
    if dsn.starts_with("postgres://") || dsn.starts_with("postgresql://") {
        Engine::Postgres
    } else {
        Engine::Sqlite
    }
}
