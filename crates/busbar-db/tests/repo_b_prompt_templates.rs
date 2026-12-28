use busbar_db::{Db, repo::Repo, schema};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("prompt-templates.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

#[test]
fn test_prompt_templates_table_on_fresh_schema() {
    let (_dir, repo) = setup();
    let count = repo
        .db()
        .with(|conn| {
            conn.query_row(
                "SELECT COUNT(1) FROM sqlite_master WHERE type='table' AND name='prompt_templates'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .map_err(|error| busbar_db::Error::Db(error.to_string()))
        })
        .expect("probe table");
    assert_eq!(count, 1, "prompt_templates table missing on fresh schema");
}

#[test]
fn test_prompt_template_save_versioning() {
    let (_dir, repo) = setup();
    let variables = ["name".to_owned()];
    let first = repo
        .save_prompt_template(
            "greeting",
            "Hello {{name}}!",
            &variables,
            Some("a greeting"),
        )
        .expect("save v1");
    assert_eq!(first.version, 1);
    assert!(first.is_active);
    assert_eq!(
        first.content_hash,
        hex::encode(Sha256::digest(b"Hello {{name}}!"))
    );
    assert_eq!(first.variables, variables);
    assert_eq!(first.description.as_deref(), Some("a greeting"));
    let same = repo
        .save_prompt_template("greeting", "Hello {{name}}!", &[], None)
        .expect("dedupe identical");
    assert_eq!(same.version, 1);
    let second = repo
        .save_prompt_template("greeting", "Hi {{name}}!", &[], None)
        .expect("save v2");
    assert_eq!(second.version, 2);
    assert!(second.is_active);
    let versions = repo
        .list_prompt_template_versions("greeting")
        .expect("list versions");
    assert_eq!(versions.len(), 2);
    assert_eq!((versions[0].version, versions[0].is_active), (2, true));
    assert_eq!((versions[1].version, versions[1].is_active), (1, false));
}

#[test]
fn test_prompt_template_active_lookup_and_rollback() {
    let (_dir, repo) = setup();
    repo.save_prompt_template("rb", "one", &[], None)
        .expect("save v1");
    repo.save_prompt_template("rb", "two", &[], None)
        .expect("save v2");
    assert_eq!(
        repo.get_active_prompt_template("rb")
            .expect("get active")
            .expect("active row")
            .content,
        "two"
    );
    assert_eq!(
        repo.get_prompt_template_version("rb", 1)
            .expect("get v1")
            .expect("v1 row")
            .content,
        "one"
    );
    let rolled = repo.rollback_prompt_template("rb", 1).expect("rollback");
    assert!(rolled.is_active);
    assert_eq!(rolled.version, 1);
    assert_eq!(
        repo.get_active_prompt_template("rb")
            .expect("active after rollback")
            .expect("active row")
            .version,
        1
    );
    assert!(
        repo.get_active_prompt_template("nope")
            .expect("missing slug")
            .is_none()
    );
    assert!(
        repo.get_prompt_template_version("rb", 9)
            .expect("missing version")
            .is_none()
    );
    assert!(repo.rollback_prompt_template("rb", 9).is_err());
}

#[test]
fn test_prompt_template_list_summary() {
    let (_dir, repo) = setup();
    repo.save_prompt_template("b-second", "x", &[], None)
        .expect("save b");
    repo.save_prompt_template("a-first", "y", &[], None)
        .expect("save a v1");
    repo.save_prompt_template("a-first", "y2", &[], None)
        .expect("save a v2");
    let rows = repo.list_prompt_templates().expect("list summaries");
    assert_eq!(rows.len(), 2);
    assert_eq!(
        (
            rows[0].slug.as_str(),
            rows[0].active_version,
            rows[0].total_versions
        ),
        ("a-first", 2, 2)
    );
    assert_eq!(
        (
            rows[1].slug.as_str(),
            rows[1].active_version,
            rows[1].total_versions
        ),
        ("b-second", 1, 1)
    );
}

#[test]
fn test_prompt_template_save_validation() {
    let (_dir, repo) = setup();
    assert!(repo.save_prompt_template("", "x", &[], None).is_err());
    assert!(repo.save_prompt_template("s", "", &[], None).is_err());
}
