use busbar_db::{
    Db,
    repo::{Repo, RequestMemo},
    schema,
};
use serde_json::Value;
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("settings-cache.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

// This verifies settings reads and returned-map isolation, not Go's allocation-based cache contract.
#[test]
fn settings_request_readers_return_seeded_values_without_mutating_stored_settings() {
    let (_dir, repo) = setup();
    repo.update_settings_raw(&serde_json::from_str(r#"{"guardrailsEnabled":false,"rateLimitEnabled":true,"defaultRpm":42,"defaultTpm":7000,"rateWindowSeconds":30,"providerOverrides":{"p":{"headers":{"x-test":"1"}}}}"#).expect("settings object"))
        .expect("seed settings");
    let before = repo
        .settings_raw_for_request(&RequestMemo::new())
        .expect("first request settings");
    assert_eq!(before["defaultRpm"], 42);
    assert_eq!(busbar_db::settings::get_rate_limit_defaults(repo.db()).rpm, 42);
    assert!(
        !busbar_db::settings::get_settings(repo.db())
            .expect("settings")
            .guardrails_enabled()
    );
    assert_eq!(
        busbar_db::settings::get_provider_override(repo.db(), "p")
            .expect("provider override")
            .expect("override")
            .headers["x-test"],
        "1"
    );

    let mut next_request = repo
        .settings_raw_for_request(&RequestMemo::new())
        .expect("next request settings");
    next_request.insert("defaultRpm".into(), Value::from(99));
    assert_eq!(
        repo.get_settings_raw().expect("independent settings read")["defaultRpm"],
        42
    );
}
