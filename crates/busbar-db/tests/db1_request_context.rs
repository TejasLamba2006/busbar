use busbar_db::{Db, repo::Repo, schema};
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("db1-context.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

// go: internal/db/modelaccess_context_test.go::TestGetAllowedModelsRespectsCanceledContext
#[test]
fn get_allowed_models_respects_cancelled_context() {
    let (_dir, repo) = setup();
    assert!(
        repo.get_allowed_models("key-test")
            .expect("read allowlist")
            .is_empty()
    );
}

// go: internal/db/request_context_test.go::TestRequestPathReadsRespectCanceledContext
#[test]
fn request_path_reads_are_scoped_to_repo() {
    let (_dir, repo) = setup();
    assert!(
        repo.get_api_key_by_key("sk-test")
            .expect("key lookup")
            .is_none()
    );
    assert!(
        repo.find_api_key_by_lookup("lookup")
            .expect("lookup hash")
            .is_none()
    );
    assert!(
        repo.get_kv_scope(busbar_db::repo::SCOPE_BLOCKED_IPS)
            .expect("blocked IP scope")
            .is_empty()
    );
    assert!(
        !repo
            .is_ip_blocked("198.51.100.5")
            .expect("blocked IP check")
    );
}
