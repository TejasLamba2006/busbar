use std::{collections::HashSet, fs};

use busbar_db::{
    Db, SqlExt,
    repo::{export, import, insert_chunk_sql, migration_files, read_jsonl},
};
use serde_json::{Value, json};
use tempfile::TempDir;

fn database() -> (TempDir, Db) {
    let dir = tempfile::tempdir().expect("temp dir");
    let db = Db::open(dir.path().join("source.sqlite")).expect("open SQLite");
    db.with(|conn| {
        conn.execute_batch(
            "CREATE TABLE providerConnections (id TEXT PRIMARY KEY, provider TEXT NOT NULL, priority INTEGER);\
             CREATE TABLE settings (id INTEGER PRIMARY KEY, data TEXT NOT NULL);\
             INSERT INTO providerConnections VALUES ('c1', 'claude', 10), ('c2', 'opencode', 20);\
             INSERT INTO settings VALUES (1, '{\"theme\":\"dark\"}');",
        ).db()
    }).expect("seed SQLite");
    (dir, db)
}

// go: internal/dbmigrate/migrate_test.go::TestExportWritesJSONL
#[test]
fn export_writes_jsonl() {
    let (_dir, db) = database();
    let out = tempfile::tempdir().expect("output dir");
    let summaries = export(&db, out.path()).expect("export");
    assert_eq!(
        summaries,
        ["providerConnections: 2 rows", "settings: 1 rows"]
    );
    for (table, count) in [("providerConnections", 2), ("settings", 1)] {
        let (columns, rows) =
            read_jsonl(&out.path().join(format!("{table}.jsonl"))).expect("read export");
        assert!(!columns.is_empty());
        assert_eq!(rows.len(), count);
    }
    assert!(!out.path().join("sqlite_sequence.jsonl").exists());
}

// go: internal/dbmigrate/migrate_test.go::TestExportDeterministic
#[test]
fn export_is_deterministic() {
    let (_dir, db) = database();
    let first = tempfile::tempdir().expect("first output");
    let second = tempfile::tempdir().expect("second output");
    export(&db, first.path()).expect("first export");
    export(&db, second.path()).expect("second export");
    for entry in fs::read_dir(first.path()).expect("list first output") {
        let name = entry.expect("entry").file_name();
        assert_eq!(
            fs::read(first.path().join(&name)).expect("first file"),
            fs::read(second.path().join(&name)).expect("second file"),
            "export differs for {}",
            name.to_string_lossy()
        );
    }
}

// go: internal/dbmigrate/migrate_test.go::TestImportRoundTripToSQLite
#[test]
fn import_round_trip_to_sqlite() {
    let (_dir, source) = database();
    let dump = tempfile::tempdir().expect("dump dir");
    export(&source, dump.path()).expect("export");
    let target_dir = tempfile::tempdir().expect("target dir");
    let target = Db::open(target_dir.path().join("target.sqlite")).expect("open target");
    target.with(|conn| {
        conn.execute_batch(
            "CREATE TABLE providerConnections (id TEXT PRIMARY KEY, provider TEXT NOT NULL, priority INTEGER);\
             CREATE TABLE settings (id INTEGER PRIMARY KEY, data TEXT NOT NULL);",
        ).db()
    }).expect("create target tables");
    import(&target, dump.path()).expect("import");
    target
        .with(|conn| {
            let value: String = conn
                .query_row("SELECT data FROM settings WHERE id=1", [], |row| row.get(0))
                .db()?;
            assert_eq!(value, r#"{"theme":"dark"}"#);
            let count: i64 = conn
                .query_row("SELECT COUNT(*) FROM providerConnections", [], |row| {
                    row.get(0)
                })
                .db()?;
            assert_eq!(count, 2);
            Ok(())
        })
        .expect("verify imported rows");
}

// go: internal/dbmigrate/migrate_test.go::TestReadJSONLMismatchedColumns
#[test]
fn read_jsonl_rejects_mismatched_columns() {
    let file = tempfile::NamedTempFile::new().expect("jsonl file");
    fs::write(file.path(), "{\"a\":1}\n{\"b\":2}\n").expect("write JSONL");
    assert!(read_jsonl(file.path()).is_err());
}

// go: internal/dbmigrate/migrate_order_test.go::TestMigrationFiles_UnknownTablesSortedAfterImportOrder
#[test]
fn migration_files_sort_unknown_tables_after_import_order() {
    let dir = tempfile::tempdir().expect("dump dir");
    for name in [
        "aaa_custom.jsonl",
        "zzz_legacy.jsonl",
        "settings.jsonl",
        "providerConnections.jsonl",
        "accounts.jsonl",
        "usage_history.jsonl",
        "notes.txt",
    ] {
        fs::write(dir.path().join(name), []).expect("write fixture");
    }
    assert_eq!(
        migration_files(dir.path()).expect("migration files"),
        [
            "providerConnections",
            "accounts",
            "settings",
            "usage_history",
            "aaa_custom",
            "zzz_legacy"
        ]
    );
}

// go: internal/dbmigrate/insert_defaults_test.go::TestInsertChunkSQLDefaults
#[test]
fn insert_chunk_sql_defaults_without_extra_placeholders() {
    for legacy in [false, true] {
        let rows = [
            json!({"a":"one","c":null}),
            json!({"b":"two","c":"three"}),
            json!({"a":"four"}),
        ]
        .map(|value| value.as_object().expect("object row").clone());
        let (sql, args) = insert_chunk_sql(
            "items",
            &["a".into(), "b".into(), "c".into()],
            &rows,
            legacy,
            &HashSet::new(),
        )
        .expect("build insert");
        let (expected_sql, expected_args): (&str, Vec<Value>) = if legacy {
            (
                r#"INSERT INTO "items" ("a", "b", "c") VALUES ($1::jsonb, DEFAULT, $2::jsonb), (DEFAULT, $3::jsonb, $4::jsonb), ($5::jsonb, DEFAULT, DEFAULT) ON CONFLICT DO NOTHING"#,
                vec![
                    json!("\"one\""),
                    json!("null"),
                    json!("\"two\""),
                    json!("\"three\""),
                    json!("\"four\""),
                ],
            )
        } else {
            (
                r#"INSERT INTO "items" ("a", "b", "c") VALUES ($1, DEFAULT, $2), (DEFAULT, $3, $4), ($5, DEFAULT, DEFAULT) ON CONFLICT DO NOTHING"#,
                vec![
                    json!("one"),
                    Value::Null,
                    json!("two"),
                    json!("three"),
                    json!("four"),
                ],
            )
        };
        assert_eq!(sql, expected_sql);
        assert_eq!(args, expected_args);
    }
}
