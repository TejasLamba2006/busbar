use busbar_db::{Db, repo::Repo, schema};
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("db1-health.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

fn insert_connection(repo: &Repo, id: &str, active: bool, data: &str) {
    repo.db().with(|conn| {
        conn.execute(
            "INSERT INTO providerConnections(id,provider,authType,name,isActive,data,createdAt,updatedAt) VALUES(?,'openai','api_key',?,? ,?,'2026-01-01T00:00:00Z','2026-01-01T00:00:00Z')",
            rusqlite::params![id, id, i64::from(active), data],
        ).map_err(|error| busbar_db::Error::Db(error.to_string())).map(|_| ())
    }).expect("insert connection");
}

// go: internal/db/health_test.go::TestIsProviderHealthy_NoConnections
#[test]
fn provider_healthy_without_connections() {
    let (_dir, repo) = setup();
    assert!(repo.is_provider_healthy("openai", "gpt-4"));
}

// go: internal/db/health_test.go::TestIsProviderHealthy_NoModelLock
#[test]
fn provider_healthy_without_model_lock() {
    let (_dir, repo) = setup();
    insert_connection(&repo, "conn-1", true, "{}");
    assert!(repo.is_provider_healthy("openai", "gpt-4"));
}

// go: internal/db/health_test.go::TestIsProviderHealthy_WithModelLock
#[test]
fn provider_unhealthy_with_model_lock() {
    let (_dir, repo) = setup();
    insert_connection(
        &repo,
        "conn-1",
        true,
        r#"{"modelLock_gpt-4":"2099-01-01T00:00:00Z"}"#,
    );
    assert!(!repo.is_provider_healthy("openai", "gpt-4"));
}

// go: internal/db/health_test.go::TestIsProviderHealthy_WithUnlockedConnection
#[test]
fn provider_healthy_with_unlocked_connection() {
    let (_dir, repo) = setup();
    insert_connection(
        &repo,
        "conn-1",
        true,
        r#"{"modelLock_gpt-4":"2099-01-01T00:00:00Z"}"#,
    );
    insert_connection(&repo, "conn-2", true, "{}");
    assert!(repo.is_provider_healthy("openai", "gpt-4"));
}

// go: internal/db/health_test.go::TestResetProviderHealth_ClearsModelLocks
#[test]
fn reset_provider_health_clears_model_lock() {
    let (_dir, repo) = setup();
    insert_connection(
        &repo,
        "conn-1",
        true,
        r#"{"modelLock_gpt-4":"2099-01-01T00:00:00Z","other":true}"#,
    );
    repo.reset_provider_health("openai", "gpt-4")
        .expect("reset health");
    assert!(repo.is_provider_healthy("openai", "gpt-4"));
    let row = repo
        .get_provider_connection_by_id("conn-1")
        .expect("read connection")
        .expect("connection exists");
    let data: serde_json::Value = serde_json::from_str(&row.data).expect("connection data");
    assert_eq!(data["other"], true);
}

// go: internal/db/health_test.go::TestIsProviderAvailable_Repo
#[test]
fn provider_available_repo_method() {
    let (_dir, repo) = setup();
    insert_connection(&repo, "conn-1", true, "{}");
    assert!(
        repo.is_provider_available("openai", "gpt-4", None)
            .expect("available")
    );
    repo.lock_connection_model("conn-1", "gpt-4", 3600, 1)
        .expect("lock model");
    assert!(
        !repo
            .is_provider_available("openai", "gpt-4", None)
            .expect("locked")
    );
}
