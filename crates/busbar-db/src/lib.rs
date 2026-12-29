//! SQLite persistence compatible with the Node builds' `data.sqlite`.
//! Port of `internal/db` (9router-go). Schema, JSON `data` columns and camelCase
//! column names are a compatibility contract — never rename.

mod db;
pub mod engine;
pub mod repo; // slice DB2: connections, nodes, proxy pools, api keys, combos, models access, teams, files, ...
pub mod schema; // slice DB1: DDL for core + Go-only tables, additive columns, bootstrap
pub mod settings; // slice DB1: settings row (JSON), parse/defaults/writes, kv scope store, leases
pub mod usage; // slice DB3: usageHistory/usageDaily/requestDetails/compression/ledger/analytics queries

pub use db::{
    CONN_PRAGMAS, Db, ReadKind, SQLITE_CACHE_SIZE_KB, SQLITE_MAX_OPEN_CONNS, SqlExt, current_engine,
    engine_of_handle, get_connection, init_global_database, reset_global_database,
    restrict_sqlite_modes,
};
pub(crate) use db::CachedSql;
pub use busbar_core::{Error, Result};
