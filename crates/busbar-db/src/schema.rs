//! SQLite schema bootstrap compatible with the Go gateway.

#[cfg(test)]
mod parity_tests;
pub mod postgres;
mod tables;

use crate::repo::now_utc;
use crate::{Db, Result, SqlExt};
use rusqlite::Connection;
use tables::{
    AGENT_SESSIONS, ASSESSMENT, CORE, GO_ONLY_COLUMNS, JOB_REGISTRY, KEI_ROUTER, PROMPT_TEMPLATES,
    SUPERSEDED_INDEXES, TEAMS, THOUGHT_SIGNATURES, Table, USAGE_LEDGER,
};

/// Apply every SQLite table, index and additive column required by the gateway.
pub fn ensure_core_schema(db: &Db) -> Result<()> {
    db.with(|conn| {
        conn.execute_batch("BEGIN IMMEDIATE").db()?;
        match ensure_core_schema_on(conn) {
            Ok(()) => match conn.execute_batch("COMMIT").db() {
                Ok(()) => Ok(()),
                Err(error) => {
                    let _ = conn.execute_batch("ROLLBACK");
                    Err(error)
                }
            },
            Err(error) => {
                let _ = conn.execute_batch("ROLLBACK");
                Err(error)
            }
        }
    })
}

fn ensure_core_schema_on(conn: &Connection) -> Result<()> {
    for table in CORE {
        ensure_table(conn, table)?;
    }
    for sql in SUPERSEDED_INDEXES {
        conn.execute_batch(sql).db()?;
    }
    ensure_policy_on(conn)?;
    ensure_tables(conn, USAGE_LEDGER)?;
    ensure_tables(conn, TEAMS)?;
    ensure_tables(conn, THOUGHT_SIGNATURES)?;
    ensure_tables(conn, JOB_REGISTRY)?;
    ensure_tables(conn, AGENT_SESSIONS)?;
    ensure_tables(conn, PROMPT_TEMPLATES)?;
    ensure_tables(conn, ASSESSMENT)?;
    ensure_upstream_leases_on(conn)?;
    ensure_additive_columns_on(conn)?;
    conn.execute_batch(&crate::usage::key_hour_triggers_sql()).db()?;
    let now = now_utc();
    conn.execute(
        "INSERT OR IGNORE INTO plans (id, tenant_id, name, description, limit_micros, limit_tokens, rpm_limit, tpm_limit, concurrency_limit, period, alert_pct, hard_cutoff, allowed_models, created_at, updated_at) VALUES ('default', 'default', 'Default', 'Default plan for existing keys', 0, 0, 0, 0, 0, 'monthly', 80, 0, '', ?1, ?1)",
        [&now],
    ).db()?;
    conn.execute("INSERT OR IGNORE INTO _meta(key, value) VALUES('schemaVersion', '1')", []).db()?;
    conn.execute("INSERT OR IGNORE INTO settings(id, data) VALUES(1, '{}')", []).db()?;
    Ok(())
}

/// Apply the complete schema; fixture entry point equivalent to `ensure_core_schema`.
pub fn ensure_all(db: &Db) -> Result<()> {
    ensure_core_schema(db)
}

/// Ensure plan, model-access, guardrail, audit and key-template tables.
pub fn ensure_policy_tables(db: &Db) -> Result<()> {
    db.with(ensure_policy_on)
}

/// Ensure background-job registry tables.
pub fn ensure_job_registry_tables(db: &Db) -> Result<()> {
    db.with(|conn| ensure_tables(conn, JOB_REGISTRY))
}

/// Ensure connection-assessment table.
pub fn ensure_assessment_tables(db: &Db) -> Result<()> {
    db.with(|conn| ensure_tables(conn, ASSESSMENT))
}

/// Ensure the cross-process upstream lease table.
pub fn ensure_upstream_leases(db: &Db) -> Result<()> {
    db.with(ensure_upstream_leases_on)
}

fn ensure_policy_on(conn: &Connection) -> Result<()> {
    ensure_tables(conn, KEI_ROUTER)?;
    let now = now_utc();
    conn.execute(
        "INSERT OR IGNORE INTO plans (id, tenant_id, name, description, limit_micros, limit_tokens, rpm_limit, tpm_limit, concurrency_limit, period, alert_pct, hard_cutoff, allowed_models, created_at, updated_at) VALUES ('default', 'default', 'Default', 'Default plan for existing keys', 0, 0, 0, 0, 0, 'monthly', 80, 0, '', ?1, ?1)",
        [&now],
    ).db()?;
    Ok(())
}

fn ensure_tables(conn: &Connection, tables: &[Table]) -> Result<()> {
    for table in tables {
        ensure_table(conn, table)?;
    }
    Ok(())
}

fn ensure_table(conn: &Connection, table: &Table) -> Result<()> {
    let mut definitions = Vec::with_capacity(table.columns.len() + 1);
    definitions.extend(
        table
            .columns
            .iter()
            .map(|(name, definition)| format!("{name} {definition}")),
    );
    if !table.constraint.is_empty() {
        definitions.push(table.constraint.to_owned());
    }
    conn.execute_batch(&format!(
        "CREATE TABLE IF NOT EXISTS {} ({})",
        table.name,
        definitions.join(", ")
    ))
    .db()?;
    for &(name, definition) in table.columns {
        add_column_if_missing(conn, table.name, name, definition)?;
    }
    for sql in table.indexes {
        conn.execute_batch(sql).db()?;
    }
    Ok(())
}

fn ensure_additive_columns_on(conn: &Connection) -> Result<()> {
    for &(table, column, definition) in GO_ONLY_COLUMNS {
        let exists: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
                [table],
                |row| row.get(0),
            )
            .db()?;
        if exists {
            add_column_if_missing(conn, table, column, definition)?;
        }
    }
    Ok(())
}

fn add_column_if_missing(
    conn: &Connection,
    table: &str,
    column: &str,
    definition: &str,
) -> Result<()> {
    let mut statement = conn.prepare(&format!("PRAGMA table_info({table})")).db()?;
    let mut rows = statement.query([]).db()?;
    while let Some(row) = rows.next().db()? {
        let name: String = row.get(1).db()?;
        if name == column {
            return Ok(());
        }
    }
    drop(rows);
    drop(statement);
    let safe = definition
        .replace("PRIMARY KEY AUTOINCREMENT", "")
        .replace("PRIMARY KEY", "")
        .replace("UNIQUE", "")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    conn.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} {safe}"))
        .db()
}

fn ensure_upstream_leases_on(conn: &Connection) -> Result<()> {
    conn.execute_batch("CREATE TABLE IF NOT EXISTS upstream_leases (scope TEXT NOT NULL, key TEXT NOT NULL, value TEXT NOT NULL, expires_at TEXT NOT NULL, updated_at TEXT NOT NULL, PRIMARY KEY (scope, key))").db()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn memory_db() -> (tempfile::TempDir, Db) {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(dir.path().join("schema.sqlite")).unwrap();
        (dir, db)
    }

    #[test]
    fn bootstrap_twice_is_idempotent_and_seeds_rows() {
        let (_dir, db) = memory_db();
        ensure_core_schema(&db).unwrap();
        ensure_core_schema(&db).unwrap();
        db.with(|conn| {
            let version: String = conn
                .query_row(
                    "SELECT value FROM _meta WHERE key='schemaVersion'",
                    [],
                    |r| r.get(0),
                )
                .db()?;
            let settings: String = conn
                .query_row("SELECT data FROM settings WHERE id=1", [], |r| r.get(0))
                .db()?;
            assert_eq!(version, "1");
            assert_eq!(settings, "{}");
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn concurrent_bootstraps_serialize_across_connections() {
        use std::sync::{Arc, Barrier};
        use std::thread;

        let dir = tempfile::tempdir().unwrap();
        for round in 0..5 {
            let path = dir.path().join(format!("bootstrap-{round}.sqlite"));
            drop(Db::open(&path).unwrap());
            let databases = (0..4).map(|_| Db::open(&path).unwrap()).collect::<Vec<_>>();
            let barrier = Arc::new(Barrier::new(databases.len()));
            let workers = databases
                .into_iter()
                .map(|db| {
                    let barrier = Arc::clone(&barrier);
                    thread::spawn(move || {
                        barrier.wait();
                        ensure_core_schema(&db).unwrap();
                    })
                })
                .collect::<Vec<_>>();
            for worker in workers {
                worker.join().unwrap();
            }
        }
    }

    #[test]
    fn schema_contains_all_declared_tables_and_columns() {
        let (_dir, db) = memory_db();
        ensure_all(&db).unwrap();
        db.with(|conn| {
            for table in CORE.iter().chain(KEI_ROUTER).chain(USAGE_LEDGER).chain(TEAMS).chain(THOUGHT_SIGNATURES).chain(JOB_REGISTRY).chain(AGENT_SESSIONS).chain(PROMPT_TEMPLATES).chain(ASSESSMENT) {
                let mut statement = conn.prepare(&format!("PRAGMA table_info({})", table.name)).db()?;
                let names = statement.query_map([], |row| row.get::<_, String>(1)).db()?.collect::<rusqlite::Result<Vec<_>>>().db()?;
                for (name, _) in table.columns {
                    assert!(names.iter().any(|actual| actual == name), "{}.{} missing", table.name, name);
                }
            }
            for (table, column, _) in GO_ONLY_COLUMNS {
                let mut statement = conn.prepare(&format!("PRAGMA table_info({table})")).db()?;
                let names = statement.query_map([], |row| row.get::<_, String>(1)).db()?.collect::<rusqlite::Result<Vec<_>>>().db()?;
                assert!(names.iter().any(|actual| actual == column), "{table}.{column} missing");
            }
            let lease_table: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='upstream_leases')", [], |row| row.get(0)).db()?;
            assert!(lease_table);
            Ok(())
        }).unwrap();
    }
}
