use chrono::{Duration, Utc};
use busbar_db::{
    Db,
    repo::{AssessmentRow, GuardrailPolicy, Repo},
    schema,
};
use serde_json::json;
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("schema-parity.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

#[test]
fn test_team_tables_exist_after_core_schema() {
    let (_dir, repo) = setup();
    for table in ["teams", "api_key_billing_team_history"] {
        let exists = repo
            .db()
            .with(|conn| {
                conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
                    [table],
                    |row| row.get::<_, bool>(0),
                )
                .map_err(|error| busbar_db::Error::Db(error.to_string()))
            })
            .expect("probe table");
        assert!(exists, "{table} table missing after EnsureCoreSchema");
    }
}

#[test]
fn test_assessment_row_round_trip() {
    let (_dir, repo) = setup();
    let input = AssessmentRow {
        id: "kiro/claude-sonnet-4.5".into(),
        model_id: "claude-sonnet-4.5".into(),
        provider_id: "kiro".into(),
        status: "working".into(),
        latency_p50: Some(812),
        latency_p95: Some(2410),
        success_rate: 0.75,
        supports_vision: false,
        supports_tool_call: true,
        supports_streaming: true,
        supports_structured_output: false,
        max_context_window: Some(200000),
        max_output_tokens: None,
        categories: vec!["coding".into(), "fast".into()],
        fitness_scores: [("coding".into(), 0.82)].into_iter().collect(),
        tier: "premium".into(),
        last_tested: None,
        last_error: Some("HTTP 429 once".into()),
        consecutive_fails: 1,
        probe_count: 7,
        created_at: "2026-12-18T00:00:00Z".into(),
        updated_at: "2026-12-18T01:00:00Z".into(),
    };
    repo.upsert_assessment(&input).expect("upsert assessment");
    let got = repo
        .get_assessment("kiro", "claude-sonnet-4.5")
        .expect("get assessment")
        .expect("row exists");
    assert_eq!(got.status, "working");
    assert_eq!(got.success_rate, 0.75);
    assert_eq!((got.consecutive_fails, got.probe_count), (1, 7));
    assert_eq!(got.latency_p50, Some(812));
    assert_eq!(got.latency_p95, Some(2410));
    assert_eq!(got.max_context_window, Some(200000));
    assert_eq!(got.categories, vec!["coding", "fast"]);
    assert_eq!(got.fitness_scores.get("coding"), Some(&0.82));
    assert!(!got.supports_vision);
    let mut replacement = input;
    replacement.status = "broken".into();
    replacement.consecutive_fails = 4;
    repo.upsert_assessment(&replacement)
        .expect("replace assessment");
    let rows = repo.list_assessments().expect("list assessments");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].status, "broken");
    assert_eq!(rows[0].consecutive_fails, 4);
}

#[test]
fn test_assessment_nulls_and_missing_rows() {
    let (_dir, repo) = setup();
    let input = AssessmentRow {
        id: "p/m".into(),
        model_id: "m".into(),
        provider_id: "p".into(),
        status: "unknown".into(),
        created_at: "2026-12-18T00:00:00Z".into(),
        updated_at: "2026-12-18T00:00:00Z".into(),
        ..AssessmentRow::default()
    };
    repo.upsert_assessment(&input).expect("upsert assessment");
    let got = repo
        .get_assessment("p", "m")
        .expect("get assessment")
        .expect("row exists");
    assert!(
        got.latency_p50.is_none()
            && got.latency_p95.is_none()
            && got.max_context_window.is_none()
            && got.max_output_tokens.is_none()
            && got.last_tested.is_none()
    );
    assert!(
        repo.get_assessment("no", "such")
            .expect("get missing assessment")
            .is_none()
    );
}

#[test]
fn test_guardrail_reads_filter_on_the_bound_bool() {
    let (_dir, repo) = setup();
    let enabled = GuardrailPolicy {
        id: "on".into(),
        tenant_id: "default".into(),
        scope: "chat".into(),
        scope_id: String::new(),
        name: "on".into(),
        enabled: 1,
        config: json!({}),
        created_at: String::new(),
        updated_at: String::new(),
        extra: Default::default(),
    };
    let disabled = GuardrailPolicy {
        id: "off".into(),
        scope_id: "model:disabled-twin".into(),
        enabled: 0,
        name: "off".into(),
        ..enabled.clone()
    };
    repo.create_guardrail_policy(&enabled)
        .expect("create enabled policy");
    repo.create_guardrail_policy(&disabled)
        .expect("create disabled policy");
    let policies = repo
        .list_guardrail_policies("chat", "")
        .expect("list policies");
    assert_eq!(policies.len(), 1);
    assert_eq!(policies[0].id, "on");
    let scoped = repo
        .list_guardrail_policies_for_scope("chat")
        .expect("list scope");
    assert_eq!(scoped.len(), 1);
    assert_eq!(scoped[0].id, "on");
    let mut flip = enabled;
    flip.enabled = 0;
    repo.update_guardrail_policy(&flip).expect("disable policy");
    assert!(
        repo.list_guardrail_policies("chat", "")
            .expect("list after disable")
            .is_empty()
    );
}

#[test]
fn test_list_guardrail_policies_for_scope() {
    let (_dir, repo) = setup();
    for (id, scope, scope_id) in [
        ("p-global", "global", ""),
        ("p-model", "model", "gpt-4o-mini"),
        ("p-provider", "provider", "openai"),
    ] {
        repo.create_guardrail_policy(&GuardrailPolicy {
            id: id.into(),
            tenant_id: "default".into(),
            scope: scope.into(),
            scope_id: scope_id.into(),
            name: id.into(),
            enabled: 1,
            config: json!({"detectors":["pii"]}),
            created_at: String::new(),
            updated_at: String::new(),
            extra: Default::default(),
        })
        .expect("create policy");
    }
    let policies = repo
        .list_guardrail_policies_for_scope("model")
        .expect("list scope");
    assert_eq!(
        policies
            .iter()
            .map(|policy| policy.id.as_str())
            .collect::<Vec<_>>(),
        ["p-model"]
    );
    assert_eq!(
        repo.list_guardrail_policies("model", "gpt-4o-mini")
            .expect("exact match")
            .len(),
        1
    );
    assert!(
        repo.list_guardrail_policies("model", "")
            .expect("scope-wide exact query")
            .is_empty()
    );
}

#[test]
fn test_get_guardrail_stats() {
    let (_dir, repo) = setup();
    let now = Utc::now();
    for (id, detector, age) in [
        ("i1", "injection", 0),
        ("i2", "injection", 1),
        ("i3", "injection", 2),
        ("p1", "pii", 0),
        ("old", "secrets", 100),
    ] {
        let created = (now - Duration::days(age)).to_rfc3339();
        repo.db().with(|conn| {
            conn.execute("INSERT INTO guardrail_logs(id,tenant_id,request_id,api_key_id,provider,model,chain_id,detector,direction,action,severity,reason,findings,created_at) VALUES(?1,'default','','','','','',?2,'inbound','log_only','','','[]',?3)", rusqlite::params![id, detector, created])
                .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
            Ok(())
        }).expect("seed guardrail log");
    }
    let stats = repo.get_guardrail_stats(14).expect("get stats");
    assert_eq!(stats.days, 14);
    assert_eq!(stats.totals.get("injection"), Some(&3));
    assert_eq!(stats.totals.get("pii"), Some(&1));
    assert_eq!(
        repo.get_guardrail_stats(90)
            .expect("90-day stats")
            .totals
            .get("secrets"),
        None
    );
    for (input, want) in [(0, 1), (-5, 1), (1000, 90)] {
        assert_eq!(
            repo.get_guardrail_stats(input).expect("clamped stats").days,
            want
        );
    }
}
