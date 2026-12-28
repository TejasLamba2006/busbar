use busbar_db::{
    Db,
    repo::{CreateApiKeyParams, Repo},
    schema,
};
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("session-caps.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

// go: internal/db/apikey_session_caps_test.go::TestSessionCapsRoundTrip
#[test]
fn session_caps_round_trip() {
    let (_dir, repo) = setup();
    repo.create_api_key(CreateApiKeyParams {
        id: "sc".into(),
        key: "sk-sess...-001".into(),
        name: Some("session caps key".into()),
        machine_id: Some("m".into()),
        key_display: None,
        token_quota: 0,
        context_limit: 0,
    })
    .expect("create API key");
    let key = repo
        .get_api_key_by_id("sc")
        .expect("read key")
        .expect("key exists");
    assert_eq!(key.extra["maxBudgetPerSession"].as_i64(), Some(0));
    assert_eq!(key.extra["maxIterations"].as_i64(), Some(0));
    assert_eq!(key.extra["requireSessionID"].as_i64(), Some(0));

    repo.set_api_key_session_caps("sc", 2_500_000, 200, true)
        .expect("set caps");
    let key = repo
        .get_api_key_by_id("sc")
        .expect("read updated key")
        .expect("key exists");
    assert_eq!(key.extra["maxBudgetPerSession"].as_i64(), Some(2_500_000));
    assert_eq!(key.extra["maxIterations"].as_i64(), Some(200));
    assert_eq!(key.extra["requireSessionID"].as_i64(), Some(1));
    let keys = repo.get_api_keys().expect("list keys");
    assert_eq!(keys[0].extra["maxIterations"].as_i64(), Some(200));

    repo.set_api_key_session_caps("sc", 0, 0, false)
        .expect("clear caps");
    let key = repo
        .get_api_key_by_id("sc")
        .expect("read cleared key")
        .expect("key exists");
    assert_eq!(key.extra["maxBudgetPerSession"].as_i64(), Some(0));
    assert_eq!(key.extra["maxIterations"].as_i64(), Some(0));
    assert_eq!(key.extra["requireSessionID"].as_i64(), Some(0));
}
