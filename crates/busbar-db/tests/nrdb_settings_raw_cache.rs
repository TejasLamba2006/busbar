use busbar_db::{
    Db,
    repo::{Repo, RequestMemo},
    schema,
};
use serde_json::{Map, Value};
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("settings-cache.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

fn raw(value: &str) -> Map<String, Value> {
    serde_json::from_str(value).expect("settings JSON object")
}

// go: internal/db/settings_raw_cache_test.go::TestSettingsRawCacheInvalidatesOnNewContent
// go: internal/db/settings_raw_cache_test.go::TestSettingsWritersDoNotMutateTheSharedRawParse
// go: internal/db/settings_raw_cache_test.go::TestRequestPathReadersShareTheRawParse
#[test]
fn raw_settings_memo_is_immutable_and_fresh_for_next_request() {
    let (_dir, repo) = setup();
    repo.update_settings_raw(&raw(r#"{"defaultRpm":42,"defaultTpm":7000,"rateWindowSeconds":30,"rateLimitEnabled":true,"guardrailsEnabled":false,"providerOverrides":{"p":{"headers":{"x-test":"1"}}}}"#))
        .expect("seed settings");
    let defaults = busbar_db::settings::get_rate_limit_defaults(repo.db());
    assert!(defaults.enabled);
    assert_eq!(defaults.rpm, 42);
    assert_eq!(defaults.tpm, 7000);
    assert_eq!(defaults.window_seconds, 30);
    assert!(
        !busbar_db::settings::get_settings(repo.db())
            .expect("settings")
            .guardrails_enabled()
    );
    assert_eq!(
        busbar_db::settings::get_provider_override(repo.db(), "p")
            .expect("provider override")
            .expect("override exists")
            .headers["x-test"],
        "1"
    );
    let memo = RequestMemo::new();
    let before = repo.settings_raw_for_request(&memo).expect("memo settings");
    assert_eq!(before["defaultRpm"], 42);

    repo.update_settings_raw(&raw(r#"{"defaultRpm":99,"guardrailsEnabled":true}"#))
        .expect("update settings");
    assert_eq!(before["defaultRpm"], 42);
    assert_eq!(
        repo.settings_raw_for_request(&memo)
            .expect("in-flight memo"),
        before
    );

    let after = repo
        .settings_raw_for_request(&RequestMemo::new())
        .expect("next request");
    assert_eq!(after["defaultRpm"], 99);
    assert_eq!(after["guardrailsEnabled"], true);
    let mut request_raw = repo
        .settings_raw_for_request(&RequestMemo::new())
        .expect("request settings map");
    request_raw.insert("defaultRpm".into(), Value::from(123));
    assert_eq!(
        repo.get_settings_raw()
            .expect("read after request mutation")["defaultRpm"],
        99
    );

    let mut exported = repo.get_settings_raw().expect("private raw settings");
    exported.insert("defaultRpm".into(), Value::from(123));
    assert_eq!(
        repo.get_settings_raw().expect("fresh raw settings")["defaultRpm"],
        99
    );
}
