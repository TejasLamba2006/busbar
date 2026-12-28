use busbar_db::{Db, repo::Repo, schema};
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("db1-model-groups.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

fn sorted(mut values: Vec<String>) -> Vec<String> {
    values.sort();
    values
}

// go: internal/db/modelgroups_test.go::TestModelAccess_GroupExpansionAtRequestTime
#[test]
fn model_access_group_expansion_at_request_time() {
    let (_dir, repo) = setup();
    repo.set_model_access_group("beta", &["gpt-4o".into(), "anthropic/*".into()])
        .expect("create group");
    repo.set_allowed_models("key-1", &["group:beta".into()])
        .expect("set allowlist");
    assert_eq!(
        sorted(repo.get_allowed_models("key-1").expect("expand")),
        ["anthropic/*", "gpt-4o"]
    );
}

// go: internal/db/modelgroups_test.go::TestModelAccess_GroupRefExpandsAtReadTime
#[test]
fn model_access_group_ref_expands_at_read_time() {
    let (_dir, repo) = setup();
    repo.set_model_access_group("beta", &["gpt-4o".into(), " anthropic/* ".into()])
        .expect("create group");
    repo.set_allowed_models("key-1", &["group:beta".into(), "claude-*".into()])
        .expect("set key one");
    assert_eq!(
        sorted(repo.get_allowed_models("key-1").expect("expand")),
        ["anthropic/*", "claude-*", "gpt-4o"]
    );
    repo.set_model_access_group("beta", &["gpt-4o-mini".into()])
        .expect("edit group");
    assert_eq!(
        sorted(
            repo.get_allowed_models("key-1")
                .expect("expanded after edit")
        ),
        ["claude-*", "gpt-4o-mini"]
    );
    repo.set_allowed_models("key-2", &["group:beta".into()])
        .expect("set key two");
    assert_eq!(
        repo.get_allowed_models("key-2").expect("expand key two"),
        ["gpt-4o-mini"]
    );
}

// go: internal/db/modelgroups_test.go::TestModelAccess_EmptyGroupFailsClosed
#[test]
fn model_access_empty_group_fails_closed() {
    let (_dir, repo) = setup();
    repo.set_model_access_group("empty", &[" ".into(), "".into()])
        .expect("empty group");
    repo.set_allowed_models("key-1", &["group:empty".into()])
        .expect("set allowlist");
    assert_eq!(repo.get_allowed_models("key-1").expect("read"), ["!*"]);
    repo.set_allowed_models("key-2", &["group:ghost".into()])
        .expect("unknown group ref");
    assert_eq!(
        repo.get_allowed_models("key-2")
            .expect("unknown fails closed"),
        ["!*"]
    );
    repo.set_model_access_group("empty", &[])
        .expect("empty group again");
    repo.set_allowed_models("key-3", &["group:empty".into(), "gpt-4o".into()])
        .expect("pattern beside group");
    assert_eq!(
        repo.get_allowed_models("key-3").expect("pattern survives"),
        ["gpt-4o"]
    );
}

// go: internal/db/modelgroups_test.go::TestModelAccess_MissingGroupsTableFailsClosed
#[test]
fn model_access_missing_groups_table_fails_closed() {
    let (_dir, repo) = setup();
    repo.set_allowed_models("key-1", &["group:beta".into()])
        .expect("set group reference");
    repo.db()
        .with(|conn| {
            conn.execute("DROP TABLE model_access_groups", [])
                .map_err(|error| busbar_db::Error::Db(error.to_string()))
                .map(|_| ())
        })
        .expect("drop group table");
    assert_eq!(
        repo.get_allowed_models("key-1")
            .expect("missing table fails closed"),
        ["!*"]
    );
}

// go: internal/db/modelgroups_test.go::TestModelAccess_WithoutGroupRefsUnchanged
#[test]
fn model_access_without_group_refs_unchanged() {
    let (_dir, repo) = setup();
    repo.set_allowed_models("key-1", &["gpt-4o".into(), "!bad".into()])
        .expect("set patterns");
    assert_eq!(
        sorted(repo.get_allowed_models("key-1").expect("read patterns")),
        ["!bad", "gpt-4o"]
    );
    repo.set_allowed_models("key-2", &[])
        .expect("clear patterns");
    assert!(
        repo.get_allowed_models("key-2")
            .expect("read empty")
            .is_empty()
    );
}

// go: internal/db/modelgroups_test.go::TestModelAccess_GroupCRUD
#[test]
fn model_access_group_crud() {
    let (_dir, repo) = setup();
    repo.set_model_access_group(
        "beta",
        &["gpt-4o".into(), "gpt-4o".into(), " anthropic/* ".into()],
    )
    .expect("create beta");
    repo.set_model_access_group("alpha", &["claude-*".into()])
        .expect("create alpha");
    let groups = repo.get_model_access_groups().expect("list groups");
    assert_eq!(groups.len(), 2);
    assert_eq!(
        (groups[0].name.as_str(), groups[0].models.as_slice()),
        ("alpha", &["claude-*".to_owned()][..])
    );
    assert_eq!(
        (groups[1].name.as_str(), groups[1].models.as_slice()),
        ("beta", &["gpt-4o".to_owned(), "anthropic/*".to_owned()][..])
    );
    let before = groups[1].clone();
    std::thread::sleep(std::time::Duration::from_millis(1100));
    repo.set_model_access_group("beta", &["gpt-4o-mini".into()])
        .expect("update beta");
    let updated = repo
        .get_model_access_groups()
        .expect("list updated")
        .into_iter()
        .find(|group| group.name == "beta")
        .expect("beta exists");
    assert_eq!(updated.created_at, before.created_at);
    assert!(updated.updated_at > before.updated_at);
    repo.delete_model_access_group("beta").expect("delete beta");
    repo.delete_model_access_group("beta")
        .expect("idempotent delete");
    assert_eq!(
        repo.get_model_access_groups()
            .expect("remaining groups")
            .iter()
            .map(|group| group.name.as_str())
            .collect::<Vec<_>>(),
        ["alpha"]
    );
}

// go: internal/db/modelgroups_test.go::TestModelAccess_GroupValidationRejects
#[test]
fn model_access_group_validation_rejects() {
    let (_dir, repo) = setup();
    for name in ["", "   ", "a,b"] {
        assert!(
            repo.set_model_access_group(name, &["gpt-4o".into()])
                .is_err()
        );
    }
    assert!(
        repo.set_model_access_group("beta", &["a,b".into()])
            .is_err()
    );
}
