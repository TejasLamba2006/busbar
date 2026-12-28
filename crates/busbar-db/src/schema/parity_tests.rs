//! Parity between the SQLite DDL (`tables`) and the PostgreSQL catalogue (`postgres`).

use super::postgres::{POSTGRES_ADDITIVE_COLUMNS, POSTGRES_SUPERSEDED_INDEXES, POSTGRES_TABLES};
use super::tables::{
    AGENT_SESSIONS, ASSESSMENT, CORE, GO_ONLY_COLUMNS, JOB_REGISTRY, KEI_ROUTER, PROMPT_TEMPLATES,
    TEAMS, THOUGHT_SIGNATURES, Table, USAGE_LEDGER,
};
use std::collections::{BTreeMap, BTreeSet};

fn sqlite_tables() -> impl Iterator<Item = &'static Table> {
    CORE.iter()
        .chain(KEI_ROUTER)
        .chain(USAGE_LEDGER)
        .chain(JOB_REGISTRY)
        .chain(TEAMS)
        .chain(PROMPT_TEMPLATES)
        .chain(AGENT_SESSIONS)
        .chain(ASSESSMENT)
        .chain(THOUGHT_SIGNATURES)
}

#[test]
// go: internal/db/schema_parity_test.go::TestSchemaParity
fn every_sqlite_table_has_a_postgres_counterpart_with_the_same_columns() {
    let sqlite: BTreeMap<String, BTreeSet<String>> = sqlite_tables()
        .map(|t| {
            (
                t.name.to_lowercase(),
                t.columns.iter().map(|(c, _)| c.to_lowercase()).collect(),
            )
        })
        .collect();
    let pg: BTreeMap<String, BTreeSet<String>> = POSTGRES_TABLES
        .iter()
        .map(|t| {
            (
                t.name.to_lowercase(),
                t.columns.iter().map(|(c, _)| c.to_lowercase()).collect(),
            )
        })
        .collect();

    let mut missing = Vec::new();
    let mut extra = Vec::new();
    for name in sqlite.keys() {
        if !pg.contains_key(name) {
            missing.push(format!("PG missing table: {name}"));
        }
    }
    for name in pg.keys() {
        if !sqlite.contains_key(name) {
            extra.push(format!("PG extra table: {name}"));
        }
    }
    for (name, scols) in &sqlite {
        let Some(pcols) = pg.get(name) else { continue };
        for c in scols.difference(pcols) {
            missing.push(format!("PG {name}.{c} missing"));
        }
        for c in pcols.difference(scols) {
            extra.push(format!("PG {name}.{c} extra"));
        }
    }
    assert!(
        missing.is_empty(),
        "schema drift (SQLite has, PG missing):\n{}",
        missing.join("\n")
    );
    assert!(
        extra.is_empty(),
        "schema drift (PG has, SQLite missing):\n{}",
        extra.join("\n")
    );
}

#[test]
// go: internal/db/schema_additive_parity_test.go::TestAdditiveColumnParityBetweenEngines
fn additive_columns_are_mirrored_between_engines() {
    let pg_additive: BTreeSet<String> = POSTGRES_ADDITIVE_COLUMNS
        .iter()
        .map(|(t, c, _)| format!("{t}.{c}"))
        .collect();
    // A column can also live in a PG table's base definition rather than the additive list.
    let pg_base: BTreeSet<String> = POSTGRES_TABLES
        .iter()
        .flat_map(|t| {
            t.columns
                .iter()
                .map(move |(c, _)| format!("{}.{c}", t.name))
        })
        .collect();
    let go_only: BTreeSet<String> = GO_ONLY_COLUMNS
        .iter()
        .map(|(t, c, _)| format!("{t}.{c}"))
        .collect();

    for key in &go_only {
        assert!(
            pg_additive.contains(key) || pg_base.contains(key),
            "SQLite additive column {key} has no PostgreSQL mirror"
        );
    }
    for key in &pg_additive {
        assert!(
            go_only.contains(key),
            "PostgreSQL additive column {key} has no SQLite GO_ONLY_COLUMNS entry"
        );
    }
}

fn has_index(statements: &[&str], name: &str) -> bool {
    statements.iter().any(|s| s.contains(name))
}

#[test]
// go: internal/db/schema_postgres_audit_plan_index_test.go::TestPostgresAuditAndPlanIndexParity
fn postgres_audit_and_plan_indexes_match_sqlite() {
    let want: [(&str, &[&str]); 2] = [
        ("plans", &["idx_plans_tenant"]),
        (
            "audit_log",
            &["idx_audit_tenant_action_time", "idx_audit_chain_seq"],
        ),
    ];
    for (table, indexes) in want {
        let sqlite = CORE
            .iter()
            .chain(KEI_ROUTER)
            .find(|t| t.name == table)
            .unwrap_or_else(|| panic!("SQLite table {table}"));
        let pg = POSTGRES_TABLES
            .iter()
            .find(|t| t.name == table)
            .unwrap_or_else(|| panic!("PostgreSQL table {table}"));
        for name in indexes {
            assert!(
                has_index(sqlite.indexes, name),
                "SQLite {table} missing index {name}"
            );
            assert!(
                has_index(pg.indexes, name),
                "PostgreSQL {table} missing index {name}"
            );
        }
    }
}

fn index_name(stmt: &str) -> String {
    static RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?:^|[ (])(idx_[A-Za-z0-9_]+)").expect("index name pattern")
    });
    RE.captures(stmt)
        .map_or_else(|| stmt.trim().to_owned(), |m| m[1].to_owned())
}

#[test]
// go: internal/db/schema_postgres_index_parity_test.go::TestPostgresUsageHistoryIndexParity
fn postgres_usage_history_indexes_match_sqlite() {
    let sqlite: BTreeSet<String> = CORE
        .iter()
        .filter(|t| t.name == "usageHistory")
        .flat_map(|t| t.indexes.iter().map(|s| index_name(s)))
        .collect();
    let superseded: BTreeSet<String> = POSTGRES_SUPERSEDED_INDEXES
        .iter()
        .map(|s| index_name(s))
        .collect();
    let pg: BTreeSet<String> = POSTGRES_TABLES
        .iter()
        .filter(|t| t.name == "usageHistory")
        .flat_map(|t| t.indexes.iter().map(|s| index_name(s)))
        .collect();

    for name in [
        "idx_uh_apikey_tok",
        "idx_uh_clientkey_tok",
        "idx_uh_prov_tok",
        "idx_uh_analytics",
    ] {
        assert!(
            sqlite.contains(name),
            "SQLite usageHistory missing index {name}"
        );
        assert!(
            pg.contains(name),
            "PostgreSQL usageHistory missing index {name}"
        );
    }
    // The narrow indexes are superseded on PostgreSQL too; DROP INDEX IF EXISTS keeps it cheap.
    for name in ["idx_uh_provider", "idx_uh_apikey", "idx_uh_clientkey"] {
        if !sqlite.contains(name) {
            continue;
        }
        assert!(
            superseded.contains(name),
            "PostgreSQL does not drop superseded index {name}"
        );
    }
}
