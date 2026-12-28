use busbar_db::{
    Db,
    repo::{ProviderLimits, Repo},
    schema,
};
use std::time::Duration;
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("provider-budget.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

fn seed(
    repo: &Repo,
    provider: &str,
    age: Duration,
    micros_cost: f64,
    prompt: i64,
    completion: i64,
) {
    let timestamp = (chrono::Utc::now() - chrono::Duration::from_std(age).expect("age"))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    repo.db().with(|conn| {
        conn.execute("INSERT INTO usageHistory(timestamp,provider,model,connectionId,apiKey,endpoint,promptTokens,completionTokens,cost,status,tokens) VALUES(?1,?2,'glm-5.3','conn-1','sk-a','/v1/chat/completions',?3,?4,?5,'success','{}')", rusqlite::params![timestamp, provider, prompt, completion, micros_cost])
            .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
        Ok(())
    }).expect("seed provider usage");
}

// go: internal/db/provider_budget_spend_test.go::TestSpendForProviderSinceSumsCostAndTokens
// go: internal/db/provider_budget_spend_test.go::TestSpendForProviderSinceWindowFloorExcludesOlderRows
// go: internal/db/provider_budget_spend_test.go::TestSpendForProviderSinceNoHistoryIsZeroSpend
// go: internal/db/provider_budget_spend_test.go::TestProviderBudgetSpendOnBothEngines
#[test]
fn provider_spend_uses_window_and_rounds_cost_to_micros() {
    let (_dir, repo) = setup();
    seed(
        &repo,
        "node-nara",
        Duration::from_secs(3600),
        0.0000005,
        100,
        50,
    );
    seed(&repo, "node-nara", Duration::from_secs(7200), 0.25, 10, 5);
    seed(
        &repo,
        "node-other",
        Duration::from_secs(3600),
        99.0,
        1000,
        1000,
    );
    let spend = repo
        .spend_for_provider_since("node-nara", "")
        .expect("provider spend");
    assert_eq!(spend.micros, 250_001);
    assert_eq!(spend.tokens, 165);

    let (_dir, windowed) = setup();
    seed(
        &windowed,
        "node-nara",
        Duration::from_secs(25 * 3600),
        1.0,
        10,
        0,
    );
    seed(
        &windowed,
        "node-nara",
        Duration::from_secs(3600),
        1.0,
        20,
        0,
    );
    let floor = (chrono::Utc::now() - chrono::Duration::hours(24))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let spend = windowed
        .spend_for_provider_since("node-nara", &floor)
        .expect("windowed spend");
    assert_eq!(spend.micros, 1_000_000);
    assert_eq!(spend.tokens, 20);
    assert_eq!(
        windowed
            .spend_for_provider_since("node-fresh", "")
            .expect("empty spend"),
        Default::default()
    );
}

// go: internal/db/provider_budget_spend_test.go::TestSetProviderLimitsCostBudgetRoundTrip
// go: internal/db/provider_budget_spend_test.go::TestSetProviderLimitsRejectsInvalidCostBudgets
#[test]
fn provider_cost_budget_round_trips_and_validates() {
    let (_dir, repo) = setup();
    repo.create_provider_node(
        "node-nara",
        Some("openai-compatible"),
        Some("Nara"),
        &serde_json::Map::new(),
    )
    .expect("create provider node");
    let want = ProviderLimits {
        rpm: 10,
        cost_limit_micros: 5_000_000,
        cost_period: "daily".into(),
        cost_alert_pct: 80,
        cost_hard_cutoff: true,
        ..Default::default()
    };
    repo.set_provider_limits("node-nara", &want)
        .expect("set provider limits");
    let got = repo
        .get_provider_limits("node-nara")
        .expect("read provider limits");
    assert_eq!(got.cost_limit_micros, want.cost_limit_micros);
    assert_eq!(got.cost_period, want.cost_period);
    assert_eq!(got.cost_alert_pct, want.cost_alert_pct);
    assert_eq!(got.cost_hard_cutoff, want.cost_hard_cutoff);
    assert_eq!(
        repo.list_provider_limits().expect("list limits")["node-nara"].cost_limit_micros,
        want.cost_limit_micros
    );

    repo.set_provider_limits(
        "node-nara",
        &ProviderLimits {
            rpm: 20,
            ..Default::default()
        },
    )
    .expect("clear limits");
    assert_eq!(
        repo.get_provider_limits("node-nara")
            .expect("read cleared limits")
            .cost_limit_micros,
        0
    );
    for invalid in [
        ProviderLimits {
            cost_limit_micros: -1,
            ..Default::default()
        },
        ProviderLimits {
            cost_limit_micros: 1,
            cost_period: "yearly".into(),
            ..Default::default()
        },
        ProviderLimits {
            cost_alert_pct: 101,
            ..Default::default()
        },
        ProviderLimits {
            cost_alert_pct: -5,
            ..Default::default()
        },
    ] {
        assert!(repo.set_provider_limits("node-nara", &invalid).is_err());
    }
}
