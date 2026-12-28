use busbar_db::{
    Db,
    repo::{ProviderLimits, Repo},
    schema,
};
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("db1-provider-budget.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("schema");
    (dir, Repo::new(db))
}
fn seed(repo: &Repo, provider: &str, age: i64, cost: f64, prompt: i64, completion: i64) {
    let ts = (chrono::Utc::now() - chrono::Duration::hours(age)).to_rfc3339();
    repo.db().with(|c|c.execute("INSERT INTO usageHistory(timestamp,provider,model,promptTokens,completionTokens,cost) VALUES(?,?,'glm-5.3',?,?,?)",rusqlite::params![ts,provider,prompt,completion,cost]).map_err(|e|busbar_db::Error::Db(e.to_string())).map(|_|())).expect("seed");
}
fn node(repo: &Repo, id: &str) {
    repo.create_provider_node(
        id,
        Some("openai-compatible"),
        Some(id),
        &serde_json::Map::new(),
    )
    .expect("node");
}

// go: internal/db/provider_budget_spend_test.go::TestSpendForProviderSinceSumsCostAndTokens
#[test]
fn spend_for_provider_since_sums_cost_and_tokens() {
    let (_d, r) = setup();
    seed(&r, "node-a", 1, 0.0000005, 100, 50);
    seed(&r, "node-a", 2, 0.25, 10, 5);
    seed(&r, "other", 1, 99.0, 1000, 1000);
    let s = r.spend_for_provider_since("node-a", "").expect("spend");
    assert_eq!((s.micros, s.tokens), (250001, 165));
}

// go: internal/db/provider_budget_spend_test.go::TestSpendForProviderSinceWindowFloorExcludesOlderRows
#[test]
fn spend_for_provider_since_window_floor_excludes_older_rows() {
    let (_d, r) = setup();
    seed(&r, "node-a", 25, 1.0, 10, 0);
    seed(&r, "node-a", 1, 1.0, 20, 0);
    let floor = (chrono::Utc::now() - chrono::Duration::hours(24)).to_rfc3339();
    let s = r.spend_for_provider_since("node-a", &floor).expect("spend");
    assert_eq!((s.micros, s.tokens), (1_000_000, 20));
}

// go: internal/db/provider_budget_spend_test.go::TestSpendForProviderSinceNoHistoryIsZeroSpend
#[test]
fn spend_for_provider_since_no_history_is_zero() {
    let (_d, r) = setup();
    let s = r.spend_for_provider_since("fresh", "").expect("spend");
    assert_eq!((s.micros, s.tokens), (0, 0));
}

// go: internal/db/provider_budget_spend_test.go::TestSetProviderLimitsCostBudgetRoundTrip
#[test]
fn set_provider_limits_cost_budget_round_trip() {
    let (_d, r) = setup();
    node(&r, "node-a");
    let want = ProviderLimits {
        rpm: 10,
        cost_limit_micros: 5_000_000,
        cost_period: "daily".into(),
        cost_alert_pct: 80,
        cost_hard_cutoff: true,
        ..Default::default()
    };
    r.set_provider_limits("node-a", &want).expect("set");
    let got = r.get_provider_limits("node-a").expect("get");
    assert_eq!(
        (
            got.cost_limit_micros,
            got.cost_period.as_str(),
            got.cost_alert_pct,
            got.cost_hard_cutoff
        ),
        (5_000_000, "daily", 80, true)
    );
    assert_eq!(
        r.list_provider_limits().expect("list")["node-a"].cost_period,
        "daily"
    );
    r.set_provider_limits(
        "node-a",
        &ProviderLimits {
            rpm: 20,
            ..Default::default()
        },
    )
    .expect("clear");
    assert_eq!(
        r.get_provider_limits("node-a")
            .expect("get cleared")
            .cost_limit_micros,
        0
    );
}

// go: internal/db/provider_budget_spend_test.go::TestSetProviderLimitsRejectsInvalidCostBudgets
#[test]
fn set_provider_limits_rejects_invalid_cost_budgets() {
    let (_d, r) = setup();
    node(&r, "node-a");
    for (limits, needle) in [
        (
            ProviderLimits {
                cost_limit_micros: -1,
                ..Default::default()
            },
            "non-negative",
        ),
        (
            ProviderLimits {
                cost_limit_micros: 1,
                cost_period: "yearly".into(),
                ..Default::default()
            },
            "costPeriod",
        ),
        (
            ProviderLimits {
                cost_alert_pct: 101,
                ..Default::default()
            },
            "costAlertPct",
        ),
        (
            ProviderLimits {
                cost_alert_pct: -5,
                ..Default::default()
            },
            "costAlertPct",
        ),
    ] {
        assert!(
            r.set_provider_limits("node-a", &limits)
                .expect_err("invalid limits")
                .to_string()
                .contains(needle)
        );
    }
}

// go: internal/db/provider_budget_spend_test.go::TestProviderBudgetSpendOnBothEngines
#[test]
fn provider_budget_spend_sqlite_leg() {
    let (_d, r) = setup();
    node(&r, "node-a");
    let l = ProviderLimits {
        cost_limit_micros: 7_500_000,
        cost_period: "weekly".into(),
        cost_alert_pct: 60,
        cost_hard_cutoff: true,
        ..Default::default()
    };
    r.set_provider_limits("node-a", &l).expect("set");
    seed(&r, "node-a", 1, 1.5, 30, 12);
    let s = r.spend_for_provider_since("node-a", "").expect("spend");
    assert_eq!((s.micros, s.tokens), (1_500_000, 42));
}
