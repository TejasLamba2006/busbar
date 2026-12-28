use busbar_db::{
    Db,
    repo::{CreateApiKeyParams, Plan, Repo},
    schema,
};
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("plans.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

fn plan(id: &str, name: &str) -> Plan {
    Plan {
        id: id.into(),
        tenant_id: "default".into(),
        name: name.into(),
        description: String::new(),
        limit_micros: 0,
        limit_tokens: 0,
        rpm_limit: 0,
        tpm_limit: 0,
        rph_limit: 0,
        rpd_limit: 0,
        concurrency_limit: 0,
        period: "monthly".into(),
        alert_pct: 80,
        hard_cutoff: 0,
        allowed_models: Vec::new(),
        created_at: String::new(),
        updated_at: String::new(),
        extra: serde_json::Map::new(),
    }
}

#[test]
fn test_plans_default_is_seeded() {
    let (_dir, repo) = setup();
    let default = repo
        .get_plan("default")
        .expect("get default plan")
        .expect("seeded default plan");
    assert_eq!(default.name, "Default");
    assert_eq!(default.period, "monthly");
    assert_eq!(
        default.hard_cutoff, 0,
        "default plan must preserve existing key behavior"
    );
    assert_eq!(
        (
            default.rpm_limit,
            default.tpm_limit,
            default.concurrency_limit
        ),
        (0, 0, 0)
    );
}

#[test]
fn test_plans_crud_round_trip() {
    let (_dir, repo) = setup();
    let mut input = plan("pro", "Pro");
    input.description = "paid tier".into();
    input.limit_micros = 5_000_000;
    input.limit_tokens = 1_000_000;
    input.rpm_limit = 120;
    input.tpm_limit = 90_000;
    input.concurrency_limit = 4;
    input.period = "weekly".into();
    input.alert_pct = 75;
    input.hard_cutoff = 1;
    input.allowed_models = vec!["gpt-4o".into(), "claude-*".into()];
    repo.create_plan(&input).expect("create plan");
    let mut got = repo.get_plan("pro").expect("get plan").expect("plan row");
    assert_eq!(got.name, input.name);
    assert_eq!(got.description, input.description);
    assert_eq!(got.limit_micros, input.limit_micros);
    assert_eq!(got.limit_tokens, input.limit_tokens);
    assert_eq!(got.rpm_limit, input.rpm_limit);
    assert_eq!(got.tpm_limit, input.tpm_limit);
    assert_eq!(got.concurrency_limit, input.concurrency_limit);
    assert_eq!(got.period, input.period);
    assert_eq!(got.alert_pct, input.alert_pct);
    assert_eq!(got.hard_cutoff, input.hard_cutoff);
    assert_eq!(got.allowed_models, input.allowed_models);
    assert_eq!(repo.list_plans("default").expect("list plans").len(), 2);
    got.name = "Pro Plus".into();
    got.rpm_limit = 300;
    got.hard_cutoff = 0;
    got.allowed_models = vec!["gpt-4o".into()];
    repo.update_plan(&got).expect("update plan");
    let updated = repo
        .get_plan("pro")
        .expect("read updated plan")
        .expect("updated row");
    assert_eq!(updated.name, "Pro Plus");
    assert_eq!(updated.rpm_limit, 300);
    assert_eq!(updated.hard_cutoff, 0);
    assert_eq!(updated.allowed_models, vec!["gpt-4o"]);
    assert_eq!(updated.limit_tokens, input.limit_tokens);
    repo.delete_plan("pro").expect("delete plan");
    assert!(repo.get_plan("pro").expect("read deleted plan").is_none());
}

#[test]
fn test_set_api_key_plan_and_count() {
    let (_dir, repo) = setup();
    repo.create_api_key(CreateApiKeyParams {
        id: "k1".into(),
        key: "sk-plan-test-0001".into(),
        name: Some("Planned".into()),
        machine_id: Some("m1".into()),
        key_display: None,
        token_quota: 0,
        context_limit: 0,
    })
    .expect("create key");
    repo.create_plan(&plan("team", "Team"))
        .expect("create plan");
    assert_eq!(
        repo.count_plan_keys("team")
            .expect("count before assignment"),
        0
    );
    repo.set_api_key_plan("k1", "team").expect("assign plan");
    assert_eq!(repo.count_plan_keys("team").expect("count assigned key"), 1);
    let plans = repo
        .get_plans_for_keys(&["k1".into(), "absent".into()])
        .expect("batch get plans");
    assert_eq!(plans.get("k1").expect("assigned plan present").id, "team");
    assert_eq!(
        plans.get("absent").expect("missing key default present").id,
        ""
    );
    repo.set_api_key_plan("k1", "").expect("clear plan");
    assert_eq!(
        repo.count_plan_keys("team").expect("count after clearing"),
        0
    );
}

#[test]
fn test_plan_update_missing_row_is_an_error() {
    let (_dir, repo) = setup();
    assert!(repo.update_plan(&plan("ghost", "Ghost")).is_err());
}

#[test]
fn test_is_valid_plan_period() {
    let valid = ["daily", "weekly", "monthly", "total"];
    let invalid = ["", "yearly", "MONTHLY", "daily "];
    for period in valid {
        assert!(
            busbar_db::repo::is_valid_plan_period(period),
            "{period:?} must be valid"
        );
    }
    for period in invalid {
        assert!(
            !busbar_db::repo::is_valid_plan_period(period),
            "{period:?} must be invalid"
        );
    }
}
