use busbar_db::{
    Db,
    repo::{CreateApiKeyParams, Repo},
    schema,
};
use std::time::Duration;
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("usage-retention.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

// go: internal/db/usage_retention_ledger_race_test.go::TestPruneUsageHistory_HonoursResetBeforePrune
#[test]
fn reset_before_prune_keeps_key_usage_zero() {
    let (_dir, repo) = setup();
    repo.create_api_key(CreateApiKeyParams {
        id: "kr".into(),
        key: "sk-ledger-pre-prune-reset-02".into(),
        name: Some("pre-prune reset key".into()),
        machine_id: None,
        key_display: None,
        token_quota: 0,
        context_limit: 0,
    })
    .expect("create API key");
    let masked = "sk-ledge***t-02";
    repo.db()
        .with(|conn| {
            conn.execute(
                "INSERT INTO usageHistory(id,timestamp,provider,model,apiKey,clientKey,promptTokens,completionTokens,cost,status) VALUES(0,?1,'openai','m',?2,?2,500,0,0.0,'success')",
                rusqlite::params![
                    (chrono::Utc::now() - chrono::Duration::days(40)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                    masked,
                ],
            )
            .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
            Ok(())
        })
        .expect("seed expired usage");

    repo.reset_api_key_quota("kr").expect("reset quota");
    repo.prune_usage_history(Duration::from_secs(30 * 24 * 60 * 60))
        .expect("prune history");
    assert_eq!(
        repo.get_api_key_token_usage_by_id("kr").expect("key usage"),
        0
    );
}
