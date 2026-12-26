use nr_db::repo::Repo;
use nr_db::{Db, schema};
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = TempDir::new().expect("temp dir");
    let db = Db::open(dir.path().join("provider-migrate.sqlite")).expect("database");
    schema::ensure_core_schema(&db).expect("schema");
    (dir, Repo::new(db))
}

#[test]
fn test_migrate_legacy_provider_ids() {
    let (_dir, repo) = setup();
    for (id, provider) in [
        ("conn-legacy", "ollama-cloud"),
        ("conn-canonical", "ollama"),
        ("conn-other", "antigravity"),
    ] {
        repo.create_provider_connection(id, provider, "apikey", id, None, &Default::default())
            .expect("seed connection");
    }
    repo.migrate_legacy_provider_ids().expect("migration");
    for (id, expected) in [
        ("conn-legacy", "ollama"),
        ("conn-canonical", "ollama"),
        ("conn-other", "antigravity"),
    ] {
        assert_eq!(
            repo.get_provider_connection_by_id(id)
                .expect("read connection")
                .expect("row")
                .provider,
            expected
        );
    }
    repo.migrate_legacy_provider_ids()
        .expect("repeat migration");
    assert_eq!(
        repo.get_provider_connection_by_id("conn-legacy")
            .expect("read migrated")
            .expect("row")
            .provider,
        "ollama"
    );
}
