use busbar_db::{Db, repo::Repo, schema};
use serde_json::json;
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("db1-stream-settings.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

// go: internal/db/settings_stream_recovery_test.go::TestGetSettings_StreamRecoveryRoundTrip
#[test]
fn settings_stream_recovery_round_trip() {
    let (_dir, repo) = setup();
    let initial = busbar_db::settings::get_settings(repo.db()).expect("default settings");
    assert!(!initial.stream_recovery_enabled && !initial.stream_length_continuation_enabled);
    let updates = json!({"streamRecoveryEnabled":true,"streamLengthContinuationEnabled":true});
    busbar_db::settings::update_settings_raw(repo.db(), updates.as_object().expect("updates object"))
        .expect("enable flags");
    let enabled = busbar_db::settings::get_settings(repo.db()).expect("read enabled flags");
    assert!(enabled.stream_recovery_enabled && enabled.stream_length_continuation_enabled);
    let unrelated = json!({"webhookEnabled":true});
    busbar_db::settings::update_settings_raw(
        repo.db(),
        unrelated.as_object().expect("unrelated object"),
    )
    .expect("merge unrelated setting");
    let after = busbar_db::settings::get_settings(repo.db()).expect("read merged settings");
    assert!(after.stream_recovery_enabled && after.stream_length_continuation_enabled);
}
