use busbar_db::{
    Db,
    repo::{Repo, Vault},
    schema,
};
use std::{path::PathBuf, sync::Arc};
use tempfile::TempDir;

struct TestVault;
impl Vault for TestVault {
    fn enabled(&self) -> bool {
        true
    }
    fn seal(&self, plaintext: &str) -> busbar_db::Result<(String, String)> {
        Ok(("wrapped".into(), format!("sealed:{plaintext}")))
    }
    fn open(&self, _wrapped: &str, ciphertext: &str) -> busbar_db::Result<String> {
        ciphertext
            .strip_prefix("sealed:")
            .map(str::to_owned)
            .ok_or_else(|| busbar_db::Error::Internal("invalid test ciphertext".into()))
    }
    fn rewrap(&self, wrapped: &str, _key: &[u8]) -> busbar_db::Result<String> {
        Ok(format!("new-{wrapped}"))
    }
}

fn setup(with_vault: bool) -> (TempDir, PathBuf, Repo) {
    let dir = tempfile::tempdir().expect("temporary directory");
    let path = dir.path().join("data.sqlite");
    let db = Db::open(&path).expect("open DB");
    schema::ensure_core_schema(&db).expect("schema");
    let repo = Repo::new(db);
    if with_vault {
        repo.set_vault(Some(Arc::new(TestVault)));
    }
    (dir, path, repo)
}

fn seed(repo: &Repo, id: &str, secret: &str) {
    let data = format!(r#"{{"apiKey":"{secret}","baseUrl":"https://example.invalid/v1"}}"#);
    repo.db().with(|conn|conn.execute("INSERT INTO providerConnections(id,provider,authType,name,priority,isActive,data,createdAt,updatedAt) VALUES(?,'openai','apikey',?,1,1,?,'2026-01-01','2026-01-01')",rusqlite::params![id,id,data]).map_err(|error|busbar_db::Error::Db(error.to_string())).map(|_|())).expect("seed plaintext row");
}

fn raw(repo: &Repo, id: &str) -> String {
    repo.db()
        .with(|conn| {
            conn.query_row(
                "SELECT data FROM providerConnections WHERE id=?",
                [id],
                |row| row.get(0),
            )
            .map_err(|error| busbar_db::Error::Db(error.to_string()))
        })
        .expect("read raw data")
}

// go: internal/db/vault_migrate_test.go::TestMigratePlaintextCredentialsSealsExistingRows
#[test]
fn migrate_plaintext_credentials_seals_existing_rows() {
    let (_dir, path, repo) = setup(true);
    seed(&repo, "a", "secret-a");
    seed(&repo, "b", "secret-b");
    let result = repo
        .migrate_plaintext_credentials(&path)
        .expect("migration");
    assert_eq!(result.sealed, 2);
    assert!(!raw(&repo, "a").contains("secret-a"));
    assert!(!raw(&repo, "b").contains("secret-b"));
}

// go: internal/db/vault_migrate_test.go::TestMigratePlaintextCredentialsIsIdempotent
#[test]
fn migrate_plaintext_credentials_is_idempotent() {
    let (_dir, path, repo) = setup(true);
    seed(&repo, "a", "secret-a");
    repo.migrate_plaintext_credentials(&path)
        .expect("first migration");
    let before = repo
        .get_connection_sealed("a", busbar_db::repo::SealSlot::Secret)
        .expect("read slot")
        .expect("sealed slot");
    assert_eq!(
        repo.migrate_plaintext_credentials(&path)
            .expect("second migration")
            .sealed,
        0
    );
    assert_eq!(
        repo.get_connection_sealed("a", busbar_db::repo::SealSlot::Secret)
            .expect("read slot again")
            .expect("sealed slot"),
        before
    );
}

// go: internal/db/vault_migrate_test.go::TestMigratePlaintextCredentialsKeepsCredentialUsable
#[test]
fn migrate_plaintext_credentials_keeps_credential_usable() {
    let (_dir, path, repo) = setup(true);
    seed(&repo, "a", "secret-a");
    repo.migrate_plaintext_credentials(&path)
        .expect("migration");
    let data = repo
        .get_provider_connection_by_id("a")
        .expect("read")
        .expect("connection")
        .data;
    assert!(data.contains("secret-a"));
    assert!(data.contains("example.invalid"));
}

// go: internal/db/vault_migrate_test.go::TestMigratePlaintextCredentialsLeavesNonSecrets
#[test]
fn migrate_plaintext_credentials_leaves_non_secrets() {
    let (_dir, path, repo) = setup(true);
    let data = r#"{"baseUrl":"https://example.invalid/v1","enabledModels":"gpt-4o"}"#;
    repo.create_provider_connection(
        "plain",
        "openai",
        "apikey",
        "plain",
        Some(1),
        &serde_json::from_str(data).expect("data"),
    )
    .expect("create non-secret connection");
    assert_eq!(
        repo.migrate_plaintext_credentials(&path)
            .expect("migration")
            .sealed,
        0
    );
    assert!(raw(&repo, "plain").contains("example.invalid"));
}

// go: internal/db/vault_migrate_test.go::TestMigratePlaintextCredentialsNoOpWithoutVault
#[test]
fn migrate_plaintext_credentials_no_op_without_vault() {
    let (_dir, path, repo) = setup(false);
    seed(&repo, "a", "secret-a");
    assert_eq!(
        repo.migrate_plaintext_credentials(&path)
            .expect("no-vault migration")
            .sealed,
        0
    );
    assert!(raw(&repo, "a").contains("secret-a"));
}

// go: internal/db/vault_migrate_test.go::TestMigratePlaintextCredentialsTakesBackup
#[test]
fn migrate_plaintext_credentials_takes_backup() {
    let (_dir, path, repo) = setup(true);
    seed(&repo, "a", "secret-a");
    repo.migrate_plaintext_credentials(&path)
        .expect("migration");
    let backups = std::fs::read_dir(path.parent().expect("parent"))
        .expect("list backups")
        .filter_map(std::result::Result::ok)
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("pre-vault-")
        })
        .collect::<Vec<_>>();
    assert_eq!(backups.len(), 1);
    let backup = Db::open(backups[0].path()).expect("open backup DB");
    let contents: String = backup
        .with(|conn| {
            conn.query_row(
                "SELECT data FROM providerConnections WHERE id='a'",
                [],
                |row| row.get(0),
            )
            .map_err(|error| busbar_db::Error::Db(error.to_string()))
        })
        .expect("read backup credential row");
    assert!(contents.contains("secret-a"));
}
