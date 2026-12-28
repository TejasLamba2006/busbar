use busbar_db::repo::Repo;
use busbar_db::{Db, schema};
use std::collections::HashMap;
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = TempDir::new().expect("temp dir");
    let db = Db::open(dir.path().join("model-access.sqlite")).expect("database");
    schema::ensure_core_schema(&db).expect("schema");
    (dir, Repo::new(db))
}

#[test]
fn test_model_access_empty_means_allow_all() {
    let (_dir, repo) = setup();
    assert!(
        repo.get_allowed_models("key-without-allowlist")
            .expect("read empty allowlist")
            .is_empty()
    );
    repo.set_allowed_models("key-1", &["gpt-4o".into()])
        .expect("set");
    repo.set_allowed_models("key-1", &[]).expect("clear");
    assert!(
        repo.get_allowed_models("key-1")
            .expect("read cleared allowlist")
            .is_empty()
    );
}

#[test]
fn test_model_access_set_allowed_models_replaces_and_dedupes() {
    let (_dir, repo) = setup();
    repo.set_allowed_models("key-1", &["a".into(), "b".into(), "c".into()])
        .expect("first set");
    repo.set_allowed_models("key-1", &["c".into(), "c".into(), " ".into(), "d".into()])
        .expect("replace");
    assert_eq!(repo.get_allowed_models("key-1").expect("read"), ["c", "d"]);
}

#[test]
fn test_model_access_isolated_per_key() {
    let (_dir, repo) = setup();
    repo.set_allowed_models("key-1", &["gpt-4o".into()])
        .expect("set");
    assert!(
        repo.get_allowed_models("key-2")
            .expect("other key")
            .is_empty()
    );
}

#[test]
fn test_model_access_get_allowed_models_for_keys() {
    let cases = [
        ("no ids", Vec::<String>::new(), false, HashMap::new()),
        (
            "every requested key",
            vec!["key-1".into(), "key-2".into()],
            true,
            HashMap::from([
                ("key-1".into(), vec!["a".into(), "b".into()]),
                ("key-2".into(), vec![]),
            ]),
        ),
        (
            "duplicate ids",
            vec!["key-1".into(), "key-1".into()],
            false,
            HashMap::from([("key-1".into(), vec![])]),
        ),
        (
            "blank ids",
            vec!["".into(), "key-1".into()],
            false,
            HashMap::from([("key-1".into(), vec![])]),
        ),
    ];
    for (name, ids, seeded, expected) in cases {
        let (_dir, repo) = setup();
        if seeded {
            repo.set_allowed_models("key-1", &["b".into(), "a".into()])
                .expect("seed key");
        }
        assert_eq!(
            repo.get_allowed_models_for_keys(&ids).expect(name),
            expected,
            "{name}"
        );
    }
}

#[test]
fn test_model_access_agrees_with_single_key_read() {
    let (_dir, repo) = setup();
    repo.set_allowed_models("key-1", &["a".into(), "b".into()])
        .expect("set");
    let batch = repo
        .get_allowed_models_for_keys(&["key-1".into()])
        .expect("batch");
    let single = repo.get_allowed_models("key-1").expect("single");
    assert_eq!(batch.get("key-1"), Some(&single));
}

#[test]
fn test_model_access_nil_repo_and_empty_id_degrade() {
    let (_dir, repo) = setup();
    assert!(repo.set_allowed_models("", &["a".into()]).is_err());
}

#[test]
fn test_model_access_table_exists_on_fresh_schema() {
    let (_dir, repo) = setup();
    let exists = repo.db().with(|conn| {
        conn.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='api_key_model_access')", [], |row| row.get::<_, bool>(0))
            .map_err(|error| busbar_db::Error::Db(error.to_string()))
    }).expect("table probe");
    assert!(exists, "core schema must create api_key_model_access");
}
