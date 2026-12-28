use busbar_db::{
    Db,
    repo::{CreateApiKeyParams, Repo},
    schema,
};
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("db1-quota-reset.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

fn key(repo: &Repo, id: &str, secret: &str) {
    repo.create_api_key(CreateApiKeyParams {
        id: id.into(),
        key: secret.into(),
        name: None,
        machine_id: None,
        key_display: None,
        token_quota: 0,
        context_limit: 0,
    })
    .expect("create key");
}

fn row(repo: &Repo, key: &str, prompt: i64, completion: i64) {
    repo.db().with(|conn|conn.execute("INSERT INTO usageHistory(timestamp,provider,model,apiKey,clientKey,promptTokens,completionTokens,status) VALUES('2026-01-01T00:00:00Z','p','m',?,?,?,?,'success')",rusqlite::params![key,key,prompt,completion]).map_err(|error|busbar_db::Error::Db(error.to_string())).map(|_|())).expect("seed usage");
}

// go: internal/db/quota_reset_test.go::TestQuotaResetIsIndependentOfTheBudgetColumn
#[test]
fn quota_reset_is_independent_of_budget_column() {
    let (_dir, repo) = setup();
    key(&repo, "key-a", "sk-quota-reset-abcdefgh");
    repo.db()
        .with(|conn| {
            conn.execute("UPDATE apiKeys SET tokenQuota=1000 WHERE id='key-a'", [])
                .map_err(|error| busbar_db::Error::Db(error.to_string()))
                .map(|_| ())
        })
        .expect("set quota");
    row(&repo, "sk-quota-reset-abcdefgh", 80, 20);
    assert_eq!(
        repo.get_api_key_token_usage_by_id("key-a")
            .expect("initial usage"),
        100
    );
    repo.reset_api_key_quota("key-a").expect("reset quota");
    assert_eq!(
        repo.get_api_key_token_usage_by_id("key-a")
            .expect("usage after reset"),
        0
    );
    let key = repo
        .get_api_key_by_id("key-a")
        .expect("read key")
        .expect("key exists");
    assert_eq!(key.extra["tokenQuota"], 1000);
    row(&repo, "sk-quota-reset-abcdefgh", 15, 5);
    assert_eq!(
        repo.get_api_key_token_usage_by_id("key-a")
            .expect("post-reset usage"),
        20
    );
}

// go: internal/db/quota_reset_test.go::TestTokenUsageAttributesSpendToTheClientKey
#[test]
fn token_usage_attributes_spend_to_client_key() {
    let (_dir, repo) = setup();
    let secret = "sk-client-quota-1234567890";
    key(&repo, "key-client", secret);
    row(&repo, "sk-provider-upstream-credential", 100, 50);
    let before = repo
        .get_api_key_token_usage_by_id("key-client")
        .expect("upstream-only excluded");
    assert_eq!(before, 0);
    repo.db().with(|conn|conn.execute("INSERT INTO usageHistory(timestamp,provider,model,apiKey,clientKey,promptTokens,completionTokens,status) VALUES('2026-01-02T00:00:00Z','p','m','upstream-other',?,40,10,'success')",["sk-clien***7890"]).map_err(|error|busbar_db::Error::Db(error.to_string())).map(|_|())).expect("client-attributed row");
    assert_eq!(
        repo.get_api_key_token_usage_by_id("key-client")
            .expect("client usage"),
        50
    );
}
