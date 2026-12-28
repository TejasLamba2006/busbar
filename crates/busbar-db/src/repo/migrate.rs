use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::Path;

use base64::Engine as _;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, params_from_iter};
use serde_json::{Map, Value};

use crate::{Result, SqlExt};

/// Rows per import transaction batch.
pub const BATCH_SIZE: usize = 1000;

type JsonlRows = (Vec<String>, Vec<Map<String, Value>>);

/// Tables in dependency-safe order (logical FK parents first), matched case-insensitively.
/// Anything else on disk follows alphabetically.
const IMPORT_ORDER: &[&str] = &[
    "providerconnections",
    "accounts",
    "providernodes",
    "proxypools",
    "aliases",
    "apikeys",
    "api_key_budgets",
    "teams",
    "api_key_billing_team_history",
    "rate_limits",
    "settings",
    "vault",
    "usage_history",
    "usage_windows",
    "requestdetails",
    "cache_analytics",
    "model_assessments",
    "schema_migrations",
];

/// Table names of the `*.jsonl` files in `dir`, ordered by [`IMPORT_ORDER`] first and
/// alphabetically afterwards, so an import is deterministic.
pub fn migration_files(dir: impl AsRef<Path>) -> Result<Vec<String>> {
    let mut tables = Vec::new();
    for entry in fs::read_dir(dir.as_ref())? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            continue;
        }
        if let Some(table) = entry
            .file_name()
            .to_str()
            .and_then(|n| n.strip_suffix(".jsonl"))
        {
            tables.push(table.to_owned());
        }
    }
    let rank = |table: &str| {
        let lower = table.to_lowercase();
        IMPORT_ORDER
            .iter()
            .position(|name| *name == lower)
            .map_or(IMPORT_ORDER.len() + 1, |i| i + 1)
    };
    tables.sort_by(|a, b| rank(a).cmp(&rank(b)).then_with(|| a.cmp(b)));
    Ok(tables)
}

/// Export every non-internal SQLite table as `<table>.jsonl`, in table-name order.
pub fn export(db: &crate::Db, out_dir: impl AsRef<Path>) -> Result<Vec<String>> {
    let out_dir = out_dir.as_ref();
    fs::create_dir_all(out_dir)?;
    db.with(|conn| {
        let mut stmt=conn.prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name").db()?;
        let names=stmt.query_map([],|r|r.get::<_,String>(0)).db()?.collect::<rusqlite::Result<Vec<_>>>().db()?;
        let mut exported=Vec::with_capacity(names.len());
        for table in names {
            let count = export_table(conn, &table, &out_dir.join(format!("{table}.jsonl")))?;
            exported.push(format!("{table}: {count} rows"));
        }
        Ok(exported)
    })
}

fn export_table(conn: &Connection, table: &str, path: &Path) -> Result<usize> {
    let quoted = quote_ident(table);
    let mut stmt = conn.prepare(&format!("SELECT * FROM {quoted}")).db()?;
    let columns = stmt.column_names().map(str::to_owned).collect::<Vec<_>>();
    let file = File::create(path)?;
    let mut writer = BufWriter::new(file);
    let mut rows = stmt.query([]).db()?;
    let mut count = 0;
    while let Some(row) = rows.next().db()? {
        let mut object = Map::with_capacity(columns.len());
        for (index, name) in columns.iter().enumerate() {
            let value = match row.get_ref(index).db()? {
                ValueRef::Null => Value::Null,
                ValueRef::Integer(n) => Value::from(n),
                ValueRef::Real(n) => Value::from(n),
                ValueRef::Text(s) => Value::String(String::from_utf8_lossy(s).into_owned()),
                // Go's encoding/json writes a []byte as base64 text.
                ValueRef::Blob(b) => {
                    Value::String(base64::engine::general_purpose::STANDARD.encode(b))
                }
            };
            object.insert(name.clone(), value);
        }
        serde_json::to_writer(&mut writer, &object)?;
        writer.write_all(b"\n")?;
        count += 1;
    }
    writer.flush()?;
    Ok(count)
}

/// Read one JSONL dump and import rows into existing SQLite tables idempotently.
pub fn import(db: &crate::Db, dir: impl AsRef<Path>) -> Result<Vec<String>> {
    let dir = dir.as_ref();
    let tables = migration_files(dir)?;
    let mut imported = Vec::with_capacity(tables.len());
    for table in tables {
        let (columns, rows) = read_jsonl(&dir.join(format!("{table}.jsonl")))?;
        db.with(|conn| import_table(conn, &table, &columns, &rows))?;
        // Imported usage rows can carry ids the hourly sums count as added already.
        if table.eq_ignore_ascii_case("usageHistory") || table.eq_ignore_ascii_case("usageKeyHourly") {
            db.with(|conn| conn.execute_batch("DELETE FROM usageKeyHourly").db())?;
        }
        imported.push(table);
    }
    Ok(imported)
}

/// Read one export file into its sorted column set plus rows. Later records may omit keys but
/// may not introduce new ones.
pub fn read_jsonl(path: &Path) -> Result<JsonlRows> {
    let reader = BufReader::new(File::open(path)?);
    let mut columns = Vec::<String>::new();
    let mut rows = Vec::new();
    for line in reader.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let value: Value = serde_json::from_str(&line)?;
        let object = value
            .as_object()
            .ok_or_else(|| crate::Error::BadRequest("JSONL row must be object".into()))?;
        if columns.is_empty() {
            columns.extend(object.keys().cloned());
            columns.sort();
        }
        if object.keys().any(|key| !columns.contains(key)) {
            return Err(crate::Error::BadRequest(
                "later JSONL row adds columns".into(),
            ));
        }
        rows.push(object.clone());
    }
    Ok((columns, rows))
}

fn import_table(
    conn: &Connection,
    table: &str,
    columns: &[String],
    rows: &[Map<String, Value>],
) -> Result<()> {
    if columns.is_empty() {
        return Ok(());
    }
    let table_sql = quote_ident(table);
    let tx = conn.unchecked_transaction().db()?;
    for chunk in rows.chunks(BATCH_SIZE) {
        for row in chunk {
            // A key the record omits keeps the column default: SQLite cannot spell DEFAULT inside
            // VALUES, so the column is left out of the statement instead of bound as NULL.
            let present = columns
                .iter()
                .filter(|column| row.contains_key(*column))
                .collect::<Vec<_>>();
            if present.is_empty() {
                continue;
            }
            let columns_sql = present
                .iter()
                .map(|c| quote_ident(c))
                .collect::<Vec<_>>()
                .join(",");
            let placeholders = vec!["?"; present.len()].join(",");
            let sql = format!(
                "INSERT INTO {table_sql} ({columns_sql}) VALUES ({placeholders}) ON CONFLICT DO NOTHING"
            );
            let values = present.iter().map(|column| sqlite_value(row.get(*column)));
            tx.prepare_cached(&sql)
                .db()?
                .execute(params_from_iter(values))
                .db()?;
        }
    }
    tx.commit().db()
}

/// One multi-row `INSERT ... ON CONFLICT DO NOTHING` for a chunk of JSONL rows, as the PostgreSQL
/// importer issues it, plus its bind values.
///
/// A key a record omits asks the engine for the column default and takes no placeholder. `legacy`
/// marks the all-JSONB fallback table: every value is serialised to JSON and cast to `::jsonb`.
/// Otherwise values bind natively, with 0/1 integers turned into booleans for `bool_columns`
/// (lowercase names) and NUL bytes stripped from text (PostgreSQL rejects 0x00).
pub fn insert_chunk_sql(
    table: &str,
    columns: &[String],
    rows: &[Map<String, Value>],
    legacy: bool,
    bool_columns: &HashSet<String>,
) -> Result<(String, Vec<Value>)> {
    let mut sql = format!("INSERT INTO {} (", quote_ident(table));
    sql.push_str(
        &columns
            .iter()
            .map(|c| quote_ident(c))
            .collect::<Vec<_>>()
            .join(", "),
    );
    sql.push_str(") VALUES ");
    let mut args = Vec::with_capacity(rows.len() * columns.len());
    for (r, row) in rows.iter().enumerate() {
        if r > 0 {
            sql.push_str(", ");
        }
        sql.push('(');
        for (i, column) in columns.iter().enumerate() {
            if i > 0 {
                sql.push_str(", ");
            }
            let Some(value) = row.get(column) else {
                sql.push_str("DEFAULT");
                continue;
            };
            let n = args.len() + 1;
            if legacy {
                sql.push_str(&format!("${n}::jsonb"));
                args.push(Value::String(serde_json::to_string(value)?));
            } else {
                sql.push_str(&format!("${n}"));
                args.push(normalize_value(
                    value,
                    bool_columns.contains(&column.to_lowercase()),
                ));
            }
        }
        sql.push(')');
    }
    sql.push_str(" ON CONFLICT DO NOTHING");
    Ok((sql, args))
}

/// Adapt a SQLite value for PostgreSQL: 0/1 integers become booleans for BOOLEAN columns and NUL
/// bytes are stripped from text.
fn normalize_value(value: &Value, is_bool: bool) -> Value {
    if is_bool && let Value::Number(n) = value {
        return Value::Bool(n.as_f64().is_some_and(|f| f != 0.0));
    }
    match value {
        Value::String(s) if s.contains('\0') => Value::String(s.replace('\0', "")),
        other => other.clone(),
    }
}

/// Whether a PostgreSQL `information_schema` data type can back a serial/identity sequence.
pub fn is_integer_type(data_type: &str) -> bool {
    matches!(
        data_type.to_lowercase().as_str(),
        "smallint" | "integer" | "bigint" | "smallserial" | "serial" | "bigserial"
    )
}

fn sqlite_value(value: Option<&Value>) -> rusqlite::types::Value {
    match value {
        None | Some(Value::Null) => rusqlite::types::Value::Null,
        Some(Value::Bool(b)) => rusqlite::types::Value::Integer(i64::from(*b)),
        Some(Value::Number(n)) => n
            .as_i64()
            .map(rusqlite::types::Value::Integer)
            .or_else(|| n.as_f64().map(rusqlite::types::Value::Real))
            .unwrap_or(rusqlite::types::Value::Null),
        Some(Value::String(s)) => rusqlite::types::Value::Text(s.clone()),
        Some(v) => rusqlite::types::Value::Text(v.to_string()),
    }
}
/// Lowercase and double-quote an identifier. The DDL writes table names unquoted, so PostgreSQL
/// folds them to lowercase; the dump carries the mixed-case SQLite names, so fold here too.
/// SQLite identifiers are case-insensitive, so the same quoting is valid there.
fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.to_lowercase().replace('"', "\"\""))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repo::fixtures;

    #[test]
    fn jsonl_export_is_sorted_and_reimport_is_idempotent() {
        let (_file, db) = fixtures::repo().expect("repo");
        let dir = tempfile::tempdir().expect("temp dir");
        let summaries = export(db.db(), dir.path()).expect("export");
        assert!(summaries.iter().any(|line| line.starts_with("settings: ")));
        let before = std::fs::read(dir.path().join("settings.jsonl")).expect("dump");
        assert!(
            import(db.db(), dir.path())
                .expect("import")
                .iter()
                .any(|name| name == "settings")
        );
        assert_eq!(
            std::fs::read(dir.path().join("settings.jsonl")).expect("dump after"),
            before
        );
    }

    #[test]
    fn jsonl_reader_rejects_new_columns() {
        let file = tempfile::NamedTempFile::new().expect("jsonl");
        let mut writer = std::fs::File::create(file.path()).expect("open");
        writeln!(writer, r#"{{"a":1}}"#).expect("first");
        writeln!(writer, r#"{{"b":2}}"#).expect("second");
        assert!(read_jsonl(file.path()).is_err());
    }
}
