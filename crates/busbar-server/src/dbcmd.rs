//! `db export|import`: SQLite → PostgreSQL migration tooling (Go `db_cmd.go`).

use std::{io::Write, path::Path};

use busbar_db::SqlExt;

/// Exports every table of a SQLite database to `<out>/<table>.jsonl` and returns
/// one summary line per table (`<table>: <n> rows`).
pub fn export(from: &Path, out: &Path) -> anyhow::Result<Vec<String>> {
    let db = busbar_db::Db::open(from)?;
    std::fs::create_dir_all(out)?;
    let tables = db.with(|conn| {
        let mut statement = conn
            .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name")
            .db()?;
        let names = statement
            .query_map([], |row| row.get::<_, String>(0))
            .db()?
            .collect::<rusqlite::Result<Vec<_>>>()
            .db()?;
        Ok(names)
    })?;
    let mut summaries = Vec::new();
    for table in &tables {
        let records = db.with(|conn| {
            let sql = format!("SELECT * FROM \"{}\"", table.replace('"', "\"\""));
            let mut statement = conn.prepare(&sql).db()?;
            let columns = statement
                .column_names()
                .map(str::to_owned)
                .collect::<Vec<_>>();
            let rows = statement
                .query_map([], |row| {
                    let mut object = serde_json::Map::new();
                    for (index, name) in columns.iter().enumerate() {
                        object.insert(name.clone(), value_json(row.get_ref(index)?));
                    }
                    Ok(serde_json::Value::Object(object))
                })
                .db()?
                .collect::<rusqlite::Result<Vec<_>>>()
                .db()?;
            Ok(rows)
        })?;
        let mut file = std::fs::File::create(out.join(format!("{table}.jsonl")))?;
        for row in &records {
            serde_json::to_writer(&mut file, row)?;
            file.write_all(b"\n")?;
        }
        summaries.push(format!("{table}: {} rows", records.len()));
    }
    Ok(summaries)
}

fn value_json(value: rusqlite::types::ValueRef<'_>) -> serde_json::Value {
    use rusqlite::types::ValueRef;
    match value {
        ValueRef::Null => serde_json::Value::Null,
        ValueRef::Integer(v) => v.into(),
        ValueRef::Real(v) => serde_json::json!(v),
        ValueRef::Text(v) => serde_json::Value::String(String::from_utf8_lossy(v).into_owned()),
        ValueRef::Blob(v) => serde_json::Value::String(base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            v,
        )),
    }
}

/// Replays a JSONL dump into PostgreSQL. The PostgreSQL engine is not part of this
/// build (`busbar-db` has no PG backend), so this fails with a clear message instead of
/// touching anything.
pub fn import(to: &str, _from: &Path) -> anyhow::Result<Vec<String>> {
    if !busbar_core::config::is_postgres_dsn(to) {
        anyhow::bail!("dbmigrate: --to must be a postgres:// or postgresql:// DSN");
    }
    anyhow::bail!("dbmigrate: the PostgreSQL engine is not available in this build")
}
