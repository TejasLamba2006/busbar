use nr_db::{Db, repo::Repo, schema};
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("db1-provider-migrate.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

fn connection(repo: &Repo, id: &str, provider: &str) {
    repo.create_provider_connection(id, provider, "apikey", id, None, &serde_json::Map::new())
        .expect("create provider connection");
}

// go: internal/db/provider_id_migrate_test.go::TestMigrateLegacyProviderIDs
#[test]
fn migrate_legacy_provider_ids() {
    let (_dir, repo) = setup();
    connection(&repo, "legacy", "ollama-cloud");
    connection(&repo, "canonical", "ollama");
    connection(&repo, "other", "antigravity");
    repo.migrate_legacy_provider_ids().expect("migration");
    assert_eq!(
        repo.get_provider_connection_by_id("legacy")
            .expect("read")
            .expect("row")
            .provider,
        "ollama"
    );
    assert_eq!(
        repo.get_provider_connection_by_id("canonical")
            .expect("read")
            .expect("row")
            .provider,
        "ollama"
    );
    assert_eq!(
        repo.get_provider_connection_by_id("other")
            .expect("read")
            .expect("row")
            .provider,
        "antigravity"
    );
    repo.migrate_legacy_provider_ids()
        .expect("idempotent migration");
    assert_eq!(
        repo.get_provider_connection_by_id("legacy")
            .expect("read after second run")
            .expect("row")
            .provider,
        "ollama"
    );
}

// go: internal/db/provider_id_migrate_test.go::TestMigrateLegacyProviderIDsNilDB
#[test]
fn migrate_legacy_provider_ids_nil_db_not_applicable() {
    // Rust Repo owns a valid Db handle; there is no nil database receiver state.
    let (_dir, repo) = setup();
    repo.migrate_legacy_provider_ids()
        .expect("valid DB migration");
}
