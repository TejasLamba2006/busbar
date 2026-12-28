use busbar_db::{
    Db,
    repo::{Obj, Repo, SealSlot, Vault},
    schema,
};
use std::sync::Arc;
use tempfile::TempDir;

struct TestVault;
impl Vault for TestVault {
    fn enabled(&self) -> bool {
        true
    }
    fn seal(&self, plaintext: &str) -> busbar_db::Result<(String, String)> {
        Ok(("test-wrapped".into(), format!("sealed:{plaintext}")))
    }
    fn open(&self, _wrapped_dek: &str, ciphertext: &str) -> busbar_db::Result<String> {
        ciphertext
            .strip_prefix("sealed:")
            .map(str::to_owned)
            .ok_or_else(|| busbar_db::Error::Internal("invalid test ciphertext".into()))
    }
    fn rewrap(&self, wrapped_dek: &str, _new_master_key: &[u8]) -> busbar_db::Result<String> {
        Ok(format!("rewrapped:{wrapped_dek}"))
    }
}

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("db1-vault.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    let repo = Repo::new(db);
    repo.set_vault(Some(Arc::new(TestVault)));
    (dir, repo)
}

fn raw_data(repo: &Repo, id: &str) -> String {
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

fn insert_plain(repo: &Repo, id: &str, data: &str) {
    repo.db().with(|conn| conn.execute("INSERT INTO providerConnections(id,provider,authType,name,priority,isActive,data,createdAt,updatedAt) VALUES(?,'deepseek-web','cookie','test',1,1,?,'2026-01-01','2026-01-01')", rusqlite::params![id,data]).map_err(|error| busbar_db::Error::Db(error.to_string())).map(|_| ())).expect("insert plaintext row");
}

// go: internal/db/vault_deepseek_test.go::TestVaultSealsTheDeepSeekCookie
#[test]
fn vault_seals_deepseek_cookie() {
    let (_dir, repo) = setup();
    insert_plain(
        &repo,
        "conn-deepseek",
        r#"{"apiKey":"user-token","providerSpecificData":{"deepSeekCookie":"ds-session","otherConfig":"keep"}}"#,
    );
    repo.migrate_plaintext_credentials(std::path::Path::new(""))
        .expect("migrate");
    let raw = raw_data(&repo, "conn-deepseek");
    assert!(!raw.contains("ds-session") && !raw.contains("user-token"));
    assert!(raw.contains("keep"));
    let hydrated = repo
        .get_provider_connection_by_id("conn-deepseek")
        .expect("read")
        .expect("row");
    assert!(hydrated.data.contains("ds-session") && hydrated.data.contains("user-token"));
}

// go: internal/db/vault_list_hydrate_test.go::TestVaultListHydratesTheCredential
#[test]
fn vault_list_hydrates_credential() {
    let (_dir, repo) = setup();
    let mut data = Obj::new();
    data.insert("apiKey".into(), serde_json::json!("sk-list-hydrate"));
    repo.create_provider_connection("conn-list", "gemini-web", "cookie", "test", Some(1), &data)
        .expect("sealed create");
    assert!(!raw_data(&repo, "conn-list").contains("sk-list-hydrate"));
    assert!(
        repo.get_provider_connection_by_id("conn-list")
            .expect("single read")
            .expect("row")
            .data
            .contains("sk-list-hydrate")
    );
    let rows = repo
        .get_provider_connections("gemini-web", true)
        .expect("list read");
    assert_eq!(rows.len(), 1);
    assert!(rows[0].data.contains("sk-list-hydrate"));
}

// go: internal/db/vault_nested_test.go::TestVaultNestedProviderSpecificData
#[test]
fn vault_nested_provider_specific_data() {
    let (_dir, repo) = setup();
    insert_plain(
        &repo,
        "conn-nested",
        r#"{"baseUrl":"https://example.invalid/v1","providerSpecificData":{"qwenCloudCookie":"cookie-abc","consoleApiKey":"key-xyz","otherConfig":"keep"}}"#,
    );
    repo.migrate_plaintext_credentials(std::path::Path::new(""))
        .expect("migrate");
    let raw = raw_data(&repo, "conn-nested");
    assert!(!raw.contains("cookie-abc") && !raw.contains("key-xyz"));
    assert!(raw.contains("keep"));
    let hydrated = repo
        .get_provider_connection_by_id("conn-nested")
        .expect("read")
        .expect("row");
    assert!(hydrated.data.contains("cookie-abc") && hydrated.data.contains("key-xyz"));
}

// go: internal/db/vault_nested_test.go::TestVaultNestedMigrationPreservesTopLevelAndSealsNested
#[test]
fn vault_nested_migration_preserves_top_level_and_seals_nested() {
    let (_dir, repo) = setup();
    insert_plain(
        &repo,
        "conn-merge",
        r#"{"apiKey":"top-level","providerSpecificData":{"otherConfig":"visible"}}"#,
    );
    repo.migrate_plaintext_credentials(std::path::Path::new(""))
        .expect("initial seal");
    repo.db().with(|conn| conn.execute("UPDATE providerConnections SET data=? WHERE id='conn-merge'", [r#"{"providerSpecificData":{"usageCookie":"nested-secret","otherConfig":"visible"}}"#]).map_err(|error| busbar_db::Error::Db(error.to_string())).map(|_| ())).expect("add legacy plaintext nested value");
    assert!(
        repo.list_connections_needing_seal()
            .expect("plaintext candidates")
            .iter()
            .any(|row| row.id == "conn-merge")
    );
    assert_eq!(repo.vault_counts().expect("counts"), (0, 1));
    repo.migrate_plaintext_credentials(std::path::Path::new(""))
        .expect("seal nested value");
    assert!(!raw_data(&repo, "conn-merge").contains("nested-secret"));
    let hydrated: serde_json::Value = serde_json::from_str(
        &repo
            .get_provider_connection_by_id("conn-merge")
            .expect("read")
            .expect("row")
            .data,
    )
    .expect("decode");
    assert_eq!(hydrated["apiKey"], "top-level");
    assert_eq!(
        hydrated["providerSpecificData"]["usageCookie"],
        "nested-secret"
    );
    assert_eq!(repo.vault_counts().expect("final counts"), (1, 0));
}

// go: internal/db/vault_nested_test.go::TestVaultNestedUnopenableSlot
#[test]
fn vault_nested_unopenable_slot_does_not_destroy_secret() {
    let (_dir, repo) = setup();
    repo.create_provider_connection(
        "conn-corrupt",
        "openai",
        "apikey",
        "test",
        Some(1),
        &serde_json::json!({"apiKey":"keep-secret"})
            .as_object()
            .expect("object")
            .clone(),
    )
    .expect("create");
    repo.set_connection_sealed(
        "conn-corrupt",
        SealSlot::Secret,
        "invalid-wrapped",
        "not-test-ciphertext",
    )
    .expect("corrupt secret slot");
    repo.db()
        .with(|conn| {
            conn.execute(
                "UPDATE providerConnections SET data=? WHERE id='conn-corrupt'",
                [r#"{"apiKey":"keep-secret","providerSpecificData":{"usageCookie":"new-nested"}}"#],
            )
            .map_err(|error| busbar_db::Error::Db(error.to_string()))
            .map(|_| ())
        })
        .expect("insert nested plaintext");
    repo.migrate_plaintext_credentials(std::path::Path::new(""))
        .expect("migration tolerates unopenable slot");
    let sealed = repo
        .get_connection_sealed("conn-corrupt", SealSlot::Secret)
        .expect("read sealed slot")
        .expect("slot remains");
    assert_eq!(
        sealed,
        ("invalid-wrapped".into(), "not-test-ciphertext".into())
    );
}
