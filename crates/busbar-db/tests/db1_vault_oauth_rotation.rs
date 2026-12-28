use busbar_db::{
    Db,
    repo::{Repo, Vault},
    schema,
};
use serde_json::{Value, json};
use std::sync::Arc;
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
fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temp dir");
    let db = Db::open(dir.path().join("db1-vault-writes.sqlite")).expect("DB");
    schema::ensure_core_schema(&db).expect("schema");
    let repo = Repo::new(db);
    repo.set_vault(Some(Arc::new(TestVault)));
    (dir, repo)
}
fn raw(repo: &Repo, id: &str) -> String {
    repo.db()
        .with(|c| {
            c.query_row(
                "SELECT data FROM providerConnections WHERE id=?",
                [id],
                |r| r.get(0),
            )
            .map_err(|e| busbar_db::Error::Db(e.to_string()))
        })
        .expect("raw data")
}

// go: internal/db/vault_oauth_sealed_write_test.go::TestVaultOAuthWriteSealsCredentials
#[test]
fn vault_oauth_write_seals_credentials() {
    let (_dir, repo) = setup();
    let input = r#"{"apiKey":"access-token-secret","refreshToken":"refresh-token-secret"}"#;
    repo.create_provider_connection(
        "oauth",
        "gemini-cli",
        "oauth",
        "Test",
        None,
        &serde_json::from_str(input).expect("connection data"),
    )
    .expect("create sealed connection");
    assert!(
        !raw(&repo, "oauth").contains("access-token-secret")
            && !raw(&repo, "oauth").contains("refresh-token-secret")
    );
    let read = repo
        .get_provider_connection_by_id("oauth")
        .expect("read")
        .expect("connection");
    assert!(
        read.data.contains("access-token-secret") && read.data.contains("refresh-token-secret")
    );
    repo.replace_provider_connection_payload("oauth", "Test", input)
        .expect("replace sealed payload");
    assert!(
        !raw(&repo, "oauth").contains("access-token-secret")
            && !raw(&repo, "oauth").contains("refresh-token-secret")
    );
}

// go: internal/db/vault_rotation_test.go::TestVaultNestedSecretRotationKeepsNewValue
#[test]
fn vault_nested_secret_rotation_keeps_new_value() {
    let (_dir, repo) = setup();
    repo.create_provider_connection("nested","deepseek","apikey","DS",None,&serde_json::from_value(json!({"baseUrl":"https://example.invalid","providerSpecificData":{"deepSeekCookie":"cookie-v1","otherConfig":"keep"}})).expect("data")).expect("create");
    repo.update_connection_data("nested",&serde_json::from_value(json!({"baseUrl":"https://example.invalid","providerSpecificData":{"deepSeekCookie":"cookie-v2","otherConfig":"keep"}})).expect("updated data")).expect("rotate cookie");
    assert!(
        !raw(&repo, "nested").contains("cookie-v1") && !raw(&repo, "nested").contains("cookie-v2")
    );
    let hydrated: Value = serde_json::from_str(
        &repo
            .get_provider_connection_by_id("nested")
            .expect("read")
            .expect("row")
            .data,
    )
    .expect("decode");
    assert_eq!(
        hydrated["providerSpecificData"]["deepSeekCookie"],
        "cookie-v2"
    );
}

// go: internal/db/vault_rotation_test.go::TestVaultSealsWindsurfFirebaseIdToken
#[test]
fn vault_seals_windsurf_firebase_id_token() {
    let (_dir, repo) = setup();
    repo.create_provider_connection("windsurf","windsurf","oauth","Windsurf",None,&serde_json::from_value(json!({"apiKey":"ws-key","providerSpecificData":{"firebaseIdToken":"fb-secret","apiServerUrl":"https://server.invalid"}})).expect("data")).expect("create");
    let raw = raw(&repo, "windsurf");
    assert!(!raw.contains("fb-secret") && !raw.contains("ws-key"));
    assert!(raw.contains("https://server.invalid"));
    let hydrated: Value = serde_json::from_str(
        &repo
            .get_provider_connection_by_id("windsurf")
            .expect("read")
            .expect("row")
            .data,
    )
    .expect("decode");
    assert_eq!(hydrated["apiKey"], "ws-key");
    assert_eq!(
        hydrated["providerSpecificData"]["firebaseIdToken"],
        "fb-secret"
    );
}

// go: internal/db/vault_rotation_test.go::TestVaultSlotTakenRotationPreservesSiblingNestedSecrets
#[test]
fn vault_slot_taken_rotation_preserves_sibling_nested_secrets() {
    let (_dir, repo) = setup();
    repo.create_provider_connection("slot","deepseek","apikey","DS",None,&serde_json::from_value(json!({"apiKey":"slot-key","providerSpecificData":{"usageCookie":"usage-v1","deepSeekCookie":"ds-v1","other":"keep"}})).expect("data")).expect("create");
    repo.update_connection_data("slot",&serde_json::from_value(json!({"apiKey":"slot-key","providerSpecificData":{"deepSeekCookie":"ds-v2","other":"keep"}})).expect("updated data")).expect("rotate");
    let raw = raw(&repo, "slot");
    for secret in ["slot-key", "usage-v1", "ds-v1", "ds-v2"] {
        assert!(!raw.contains(secret), "raw data leaked {secret}");
    }
    let hydrated: Value = serde_json::from_str(
        &repo
            .get_provider_connection_by_id("slot")
            .expect("read")
            .expect("row")
            .data,
    )
    .expect("decode");
    assert_eq!(hydrated["apiKey"], "slot-key");
    assert_eq!(hydrated["providerSpecificData"]["deepSeekCookie"], "ds-v2");
    assert_eq!(hydrated["providerSpecificData"]["usageCookie"], "usage-v1");
}

/// Dashboard writers read the opened payload, change one field and store it whole.
#[test]
fn storing_an_opened_payload_seals_it_again() {
    let (_dir, repo) = setup();
    let input = r#"{"apiKey":"access-token-secret"}"#;
    repo.create_provider_connection(
        "conn",
        "openai",
        "apikey",
        "Test",
        None,
        &serde_json::from_str(input).expect("connection data"),
    )
    .expect("create sealed connection");
    let opened = || {
        repo.get_provider_connection_by_id("conn")
            .expect("read")
            .expect("connection")
            .data
    };
    let mut data: Value = serde_json::from_str(&opened()).expect("opened payload");
    data["baseUrl"] = json!("https://new.example");
    repo.update_connection_data_context("conn", &data.to_string())
        .expect("store payload");
    assert!(!raw(&repo, "conn").contains("access-token-secret"));
    assert!(raw(&repo, "conn").contains("https://new.example"));
    assert!(opened().contains("access-token-secret"));
}
