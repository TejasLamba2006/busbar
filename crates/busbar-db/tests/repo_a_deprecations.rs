use chrono::{Duration, SecondsFormat, Utc};
use busbar_db::repo::{ModelDeprecation, Repo, deprecation_key};
use busbar_db::{Db, schema};
use std::collections::HashSet;
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = TempDir::new().expect("temp dir");
    let db = Db::open(dir.path().join("deprecations.sqlite")).expect("database");
    schema::ensure_core_schema(&db).expect("schema");
    (dir, Repo::new(db))
}

fn dep(provider: &str, model: &str, status: &str) -> ModelDeprecation {
    ModelDeprecation {
        provider: provider.into(),
        model: model.into(),
        status: status.into(),
        ..Default::default()
    }
}

#[test]
fn test_model_deprecation_store() {
    let (_dir, repo) = setup();
    assert!(
        repo.get_model_deprecation("deepseek", "deepseek-chat")
            .expect("empty store")
            .is_none()
    );
    repo.record_model_deprecation(ModelDeprecation {
        message: "retired upstream".into(),
        successor: "qwen3-32b".into(),
        ..dep("deepseek", "deepseek-chat", "gone")
    })
    .expect("record");
    let got = repo
        .get_model_deprecation("DeepSeek", "DeepSeek-Chat")
        .expect("case-insensitive lookup")
        .expect("record");
    assert_eq!(got.status, "gone");
    assert_eq!(got.successor, "qwen3-32b");
    assert!(!got.detected_at.is_empty());
    repo.record_model_deprecation(dep("deepseek", "deepseek-chat", "retired"))
        .expect("upsert");
    let listed = repo
        .list_model_deprecations("deepseek")
        .expect("list scoped");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed["deepseek/deepseek-chat"].status, "retired");
    repo.record_model_deprecation(dep("groq", "qwen3-32b", "gone"))
        .expect("second provider");
    assert_eq!(
        repo.list_model_deprecations("groq")
            .expect("groq scope")
            .len(),
        1
    );
    assert_eq!(
        repo.list_model_deprecations("")
            .expect("all providers")
            .len(),
        2
    );
    repo.clear_model_deprecation("deepseek", "deepseek-chat")
        .expect("clear");
    assert!(
        repo.get_model_deprecation("deepseek", "deepseek-chat")
            .expect("cleared lookup")
            .is_none()
    );
}

#[test]
fn test_retain_live_models_only_clears_listed_models() {
    let (_dir, repo) = setup();
    for model in ["listed-model", "absent-model"] {
        repo.record_model_deprecation(dep("deepseek", model, "gone"))
            .expect("seed");
    }
    let live = HashSet::from([
        deprecation_key("deepseek", "listed-model"),
        deprecation_key("deepseek", "other-provider-model"),
    ]);
    assert_eq!(
        repo.retain_live_models("deepseek", &live).expect("retain"),
        1
    );
    assert!(
        repo.get_model_deprecation("deepseek", "listed-model")
            .expect("listed")
            .is_none()
    );
    assert!(
        repo.get_model_deprecation("deepseek", "absent-model")
            .expect("absent")
            .is_some()
    );
}

#[test]
fn test_record_model_deprecation_rejects_incomplete_rows() {
    let (_dir, repo) = setup();
    for invalid in [
        ModelDeprecation {
            model: "m".into(),
            status: "gone".into(),
            ..Default::default()
        },
        ModelDeprecation {
            provider: "p".into(),
            status: "gone".into(),
            ..Default::default()
        },
        dep("p", "m", ""),
    ] {
        assert!(repo.record_model_deprecation(invalid).is_err());
    }
}

#[test]
fn test_record_cooldown_never_overwrites_permanent() {
    let (_dir, repo) = setup();
    repo.record_model_deprecation(ModelDeprecation {
        message: "retired upstream".into(),
        ..dep("deepseek", "deepseek-chat", "gone")
    })
    .expect("seed permanent");
    repo.record_model_cooldown("deepseek", "deepseek-chat")
        .expect("cooldown attempt");
    let got = repo
        .get_model_deprecation("deepseek", "deepseek-chat")
        .expect("read")
        .expect("record");
    assert_eq!(got.status, "gone");
    assert!(got.cooldown_until.is_empty());
}

#[test]
fn test_record_cooldown_stamps_window() {
    let (_dir, repo) = setup();
    let before = Utc::now();
    repo.record_model_cooldown("deepseek", "deepseek-chat")
        .expect("record cooldown");
    let got = repo
        .get_model_deprecation("deepseek", "deepseek-chat")
        .expect("get")
        .expect("cooldown");
    assert_eq!(got.status, "cooldown");
    let until = chrono::DateTime::parse_from_rfc3339(&got.cooldown_until)
        .expect("timestamp")
        .with_timezone(&Utc);
    assert!(until >= before + Duration::seconds(299));
    assert!(until <= Utc::now() + Duration::seconds(300));
    assert!(!got.detected_at.is_empty());
}

#[test]
fn test_clear_does_not_erase_active_cooldown() {
    let (_dir, repo) = setup();
    repo.record_model_cooldown("deepseek", "deepseek-chat")
        .expect("record");
    repo.clear_model_deprecation("deepseek", "deepseek-chat")
        .expect("clear active");
    assert!(
        repo.get_model_deprecation("deepseek", "deepseek-chat")
            .expect("still active")
            .is_some()
    );
}

#[test]
fn test_clear_erases_lapsed_cooldown() {
    let (_dir, repo) = setup();
    let until = (Utc::now() - Duration::hours(1)).to_rfc3339_opts(SecondsFormat::Secs, true);
    repo.record_model_deprecation(ModelDeprecation {
        cooldown_until: until,
        ..dep("deepseek", "deepseek-chat", "cooldown")
    })
    .expect("seed lapsed");
    repo.clear_model_deprecation("deepseek", "deepseek-chat")
        .expect("clear lapsed");
    assert!(
        repo.get_model_deprecation("deepseek", "deepseek-chat")
            .expect("read cleared")
            .is_none()
    );
}

#[test]
fn test_retain_live_models_skips_cooldowns() {
    let (_dir, repo) = setup();
    repo.record_model_deprecation(dep("deepseek", "listed-model", "gone"))
        .expect("seed gone");
    let until = (Utc::now() + Duration::hours(1)).to_rfc3339_opts(SecondsFormat::Secs, true);
    repo.record_model_deprecation(ModelDeprecation {
        cooldown_until: until,
        ..dep("deepseek", "cooled-model", "cooldown")
    })
    .expect("seed cooldown");
    let live = HashSet::from([
        deprecation_key("deepseek", "listed-model"),
        deprecation_key("deepseek", "cooled-model"),
    ]);
    assert_eq!(
        repo.retain_live_models("deepseek", &live).expect("retain"),
        1
    );
    assert!(
        repo.get_model_deprecation("deepseek", "listed-model")
            .expect("gone cleared")
            .is_none()
    );
    assert!(
        repo.get_model_deprecation("deepseek", "cooled-model")
            .expect("cooldown survives")
            .is_some()
    );
}
