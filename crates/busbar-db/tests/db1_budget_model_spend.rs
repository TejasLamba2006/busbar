use busbar_db::{Db, repo::Repo, schema, settings};
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("db1-budget.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

fn insert(repo: &Repo, model: &str, client_key: &str, timestamp: &str, cost: f64) {
    repo.db().with(|conn| {
        conn.execute(
            "INSERT INTO usageHistory(timestamp,provider,model,clientKey,apiKey,promptTokens,completionTokens,cost) VALUES(?, 'deepseek', ?, ?, ?, 10, 5, ?)",
            rusqlite::params![timestamp, model, client_key, client_key, cost],
        ).map_err(|error| busbar_db::Error::Db(error.to_string())).map(|_| ())
    }).expect("insert ledger row");
}

// go: internal/db/budget_model_spend_test.go::TestSpendForModelSinceAttributesByModel
#[test]
fn spend_for_model_since_attributes_by_model() {
    let (_dir, repo) = setup();
    let raw = "sk-modelbud...0001";
    let masked = "sk-model***0001";
    insert(&repo, "deepseek-chat", masked, "2026-01-01T00:00:00Z", 2.0);
    insert(
        &repo,
        "deepseek/deepseek-chat",
        masked,
        "2026-01-01T00:00:00Z",
        0.5,
    );
    insert(
        &repo,
        "deepseek-reasoner",
        masked,
        "2026-01-01T00:00:00Z",
        1.0,
    );
    insert(
        &repo,
        "deepseek-chat",
        "sk-other",
        "2026-01-01T00:00:00Z",
        7.0,
    );
    for (models, expected) in [
        (
            vec![
                "deepseek-chat".to_owned(),
                "deepseek/deepseek-chat".to_owned(),
            ],
            2_500_000,
        ),
        (vec!["deepseek-chat".to_owned()], 2_000_000),
        (vec!["gpt-4o".to_owned(), "openai/gpt-4o".to_owned()], 0),
    ] {
        let spend = repo
            .spend_for_model_since(raw, &models, "")
            .expect("model spend");
        assert_eq!(spend.micros, expected);
    }
}

// go: internal/db/budget_model_spend_test.go::TestSpendForModelSinceHonorsTheWindowFloor
#[test]
fn spend_for_model_since_honours_window_floor() {
    let (_dir, repo) = setup();
    let raw = "sk-modelbud...0002";
    insert(
        &repo,
        "deepseek-chat",
        "sk-model***0002",
        "2026-01-01T00:00:00Z",
        1.0,
    );
    let spend = repo
        .spend_for_model_since(raw, &["deepseek-chat".into()], "2027-01-01T00:00:00Z")
        .expect("future-floor spend");
    assert_eq!((spend.micros, spend.tokens), (0, 0));
}

// go: internal/db/budget_model_spend_test.go::TestModelBudgetsSettingsParse
#[test]
fn model_budgets_settings_parse() {
    let (_dir, repo) = setup();
    assert!(
        settings::get_settings(repo.db())
            .expect("default settings")
            .model_budgets
            .is_empty()
    );
    let updates = serde_json::json!({
        "modelBudgets": {
            "deepseek-chat": {"limitMicros": 1000000, "period": "monthly"},
            "broken": "not-an-object",
            "empty": {}
        }
    });
    settings::update_settings_raw(repo.db(), updates.as_object().expect("settings object"))
        .expect("write settings");
    let settings = settings::get_settings(repo.db()).expect("updated settings");
    assert_eq!(settings.model_budgets.len(), 1);
    let config = &settings.model_budgets["deepseek-chat"];
    assert_eq!(
        (config.limit_micros, config.period.as_str()),
        (1_000_000, "monthly")
    );
}
