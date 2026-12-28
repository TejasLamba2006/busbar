use busbar_db::{
    Db,
    repo::{CreateApiKeyParams, Repo},
    schema, settings,
};
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("db1-tag-budget.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

fn insert(repo: &Repo, tag: &str, client_key: &str, cost: f64) {
    repo.db().with(|conn| {
        conn.execute("INSERT INTO usageHistory(timestamp,provider,model,clientKey,apiKey,tags,promptTokens,completionTokens,cost) VALUES('2026-01-01T00:00:00Z','deepseek','deepseek-chat',?,?,?,10,5,?)", rusqlite::params![client_key, client_key, tag, cost])
            .map_err(|error| busbar_db::Error::Db(error.to_string())).map(|_| ())
    }).expect("insert tagged row");
}

// go: internal/db/budget_tag_spend_test.go::TestSpendForKeyTagSinceAttributesByTag
#[test]
fn spend_for_key_tag_since_attributes_by_tag() {
    let (_dir, repo) = setup();
    let key = "sk-tagbud...0001";
    for (tag, who, cost) in [
        ("team-a", "sk-tagbu***0001", 2.0),
        ("team-a,team-b", "sk-tagbu***0001", 0.5),
        ("team-b", "sk-tagbu***0001", 1.0),
        ("", "sk-tagbu***0001", 9.0),
        ("team-a", "sk-other", 7.0),
    ] {
        insert(&repo, tag, who, cost);
    }
    for (tag, expected) in [
        ("team-a", 2_500_000),
        ("team-b", 1_500_000),
        ("missing-tag", 0),
    ] {
        assert_eq!(
            repo.spend_for_key_tag_since(key, tag, "")
                .expect("tag spend")
                .micros,
            expected
        );
    }
}

// go: internal/db/budget_tag_spend_test.go::TestSpendForKeyTagSinceNormalizesTheQueryTag
#[test]
fn spend_for_key_tag_since_normalizes_query_tag() {
    let (_dir, repo) = setup();
    insert(&repo, "team-a", "sk-tagbu***0002", 1.0);
    assert_eq!(
        repo.spend_for_key_tag_since("sk-tagbud...0002", " Team-A ", "")
            .expect("tag spend")
            .micros,
        1_000_000
    );
}

// go: internal/db/budget_tag_spend_test.go::TestSpendForKeyTagSinceHonorsTheWindowFloor
#[test]
fn spend_for_key_tag_since_honours_window_floor() {
    let (_dir, repo) = setup();
    insert(&repo, "team-a", "sk-tagbu***0003", 1.0);
    let spend = repo
        .spend_for_key_tag_since("sk-tagbud...0003", "team-a", "2027-01-01T00:00:00Z")
        .expect("windowed spend");
    assert_eq!((spend.micros, spend.tokens), (0, 0));
}

// go: internal/db/budget_tag_spend_test.go::TestApiKeyDefaultTagRoundTrip
#[test]
fn api_key_default_tag_round_trip() {
    let (_dir, repo) = setup();
    repo.create_api_key(CreateApiKeyParams {
        id: "k-tag".into(),
        key: "sk-tagbud...0004".into(),
        name: Some("tag key".into()),
        machine_id: Some("machine-1".into()),
        key_display: None,
        token_quota: 0,
        context_limit: 0,
    })
    .expect("create key");
    let fresh = repo
        .get_api_key_by_id("k-tag")
        .expect("read key")
        .expect("key exists");
    assert_eq!(fresh.extra["defaultTag"], "");
    repo.set_api_key_default_tag("k-tag", "Team-A")
        .expect("set default tag");
    let updated = repo
        .get_api_key_by_id("k-tag")
        .expect("read updated key")
        .expect("key exists");
    assert_eq!(updated.extra["defaultTag"], "team-a");
}

// go: internal/db/budget_tag_spend_test.go::TestTagBudgetsSettingsParse
#[test]
fn tag_budgets_settings_parse() {
    let (_dir, repo) = setup();
    assert!(
        settings::get_settings(repo.db())
            .expect("default settings")
            .tag_budgets
            .is_empty()
    );
    let updates = serde_json::json!({ "tagBudgets": {
        "team-a": {"limitMicros": 1000000, "period": "monthly"},
        "broken": "not-an-object", "empty": {}
    }});
    settings::update_settings_raw(repo.db(), updates.as_object().expect("settings object"))
        .expect("write settings");
    let settings = settings::get_settings(repo.db()).expect("updated settings");
    assert_eq!(settings.tag_budgets.len(), 1);
    let config = &settings.tag_budgets["team-a"];
    assert_eq!(
        (config.limit_micros, config.period.as_str()),
        (1_000_000, "monthly")
    );
}
