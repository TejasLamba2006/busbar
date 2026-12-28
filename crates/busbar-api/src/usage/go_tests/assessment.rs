use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use axum::http::StatusCode;
use busbar_db::repo::AssessmentRow;
use busbar_resilience::modelbreaker::{State, breaker_for};
use serde_json::{Value, json};

use crate::usage::{
    assess::run_assess,
    assessment::{
        Assessor, Config, DispatchError, Level, ProbeDispatch, ProbeResult, Status, Store,
        classify_probe_response, percentile, probe_body, self_heal,
    },
    test_support::state,
};

const OK_BODY: &str =
    r#"{"choices":[{"message":{"content":"hi"}}],"usage":{"completion_tokens":1}}"#;

/// Answers every probe with a canned status/body and counts the calls.
struct Canned {
    status: u16,
    body: &'static str,
    calls: Mutex<usize>,
}

impl Canned {
    fn new(status: u16, body: &'static str) -> Arc<Self> {
        Arc::new(Self {
            status,
            body,
            calls: Mutex::new(0),
        })
    }

    fn calls(&self) -> usize {
        *self.calls.lock().unwrap()
    }
}

#[async_trait]
impl ProbeDispatch for Canned {
    async fn dispatch(&self, _body: Vec<u8>) -> Result<(u16, Vec<u8>), DispatchError> {
        *self.calls.lock().unwrap() += 1;
        Ok((self.status, self.body.as_bytes().to_vec()))
    }
}

#[derive(Default)]
struct FakeStore {
    rows: Mutex<HashMap<String, AssessmentRow>>,
    saved: Mutex<Vec<AssessmentRow>>,
}

impl Store for FakeStore {
    fn get(&self, provider: &str, model: &str) -> busbar_db::Result<Option<AssessmentRow>> {
        Ok(self
            .rows
            .lock()
            .unwrap()
            .get(&format!("{provider}/{model}"))
            .cloned())
    }

    fn upsert(&self, row: &AssessmentRow) -> busbar_db::Result<()> {
        self.rows
            .lock()
            .unwrap()
            .insert(row.id.clone(), row.clone());
        self.saved.lock().unwrap().push(row.clone());
        Ok(())
    }
}

fn config(self_heal: bool) -> Config {
    Config {
        probe_timeout: Duration::from_secs(1),
        probe_interval: Duration::ZERO,
        self_heal,
    }
}

fn engine(dispatch: Arc<Canned>, store: Arc<FakeStore>, self_heal: bool) -> Assessor {
    Assessor {
        dispatch: Some(dispatch),
        store: Some(store),
        config: config(self_heal),
    }
}

fn classify(status: u16, body: &str) -> ProbeResult {
    classify_probe_response(Ok((status, body.as_bytes())), Duration::from_millis(5))
}

// go: internal/assessment/assessment_test.go::TestClassifyProbeResponse
#[test]
fn classify_probe_response_maps_wire_status_to_verdict() {
    for (name, status, body, want) in [
        ("ok", 200, OK_BODY, Status::Working),
        (
            "unauthorized",
            401,
            r#"{"error":{"message":"bad key"}}"#,
            Status::AuthError,
        ),
        ("forbidden", 403, "{}", Status::AuthError),
        ("rate limited", 429, "{}", Status::RateLimited),
        (
            "bad request",
            400,
            r#"{"error":{"message":"bad"}}"#,
            Status::Broken,
        ),
        ("server error", 500, "{}", Status::Broken),
        ("gateway timeout", 504, "{}", Status::Timeout),
        ("client closed", 499, "{}", Status::Timeout),
    ] {
        assert_eq!(classify(status, body).status, want, "{name}");
    }
    let refused = DispatchError::Failed("dial refused".into());
    let latency = Duration::from_millis(5);
    assert_eq!(
        classify_probe_response(Err(&refused), latency).status,
        Status::Broken
    );
    assert_eq!(
        classify_probe_response(Err(&DispatchError::Deadline), latency).status,
        Status::Timeout
    );

    let working = classify(200, OK_BODY);
    assert_eq!(working.content, "hi");
    assert!(working.supports_streaming, "completion tokens measured");
    let bad = classify(400, r#"{"error":{"message":"nope"}}"#);
    assert!(
        bad.error.contains("Bad request") && bad.error.contains("nope"),
        "{}",
        bad.error
    );
}

// go: internal/assessment/assessment_test.go::TestProbeBodyCarriesLevelBudget
#[test]
fn probe_body_carries_level_budget() {
    for (level, tokens) in [(Level::Quick, 3), (Level::Standard, 100), (Level::Deep, 50)] {
        let body = probe_body("kiro/claude-sonnet-4.5", level);
        assert!(body.contains(&format!("\"max_tokens\":{tokens}")), "{body}");
        assert!(
            body.contains(r#""model":"kiro/claude-sonnet-4.5""#),
            "{body}"
        );
    }
}

// go: internal/assessment/assessment_test.go::TestAssessModelRunsProbesAndFoldsResults
#[tokio::test]
async fn assess_model_runs_probes_and_folds_results() {
    let dispatch = Canned::new(200, OK_BODY);
    let store = Arc::new(FakeStore::default());
    let eng = engine(dispatch.clone(), store.clone(), false);

    let got = eng
        .assess_model("kiro", "claude-sonnet-4.5", Level::Standard)
        .await
        .unwrap();
    assert_eq!(dispatch.calls(), 2, "quick + standard");
    assert_eq!(got.id, "kiro/claude-sonnet-4.5");
    assert_eq!(got.status, "working");
    assert_eq!(got.success_rate, 1.0);
    assert!(got.latency_p50.is_some() && got.latency_p95.is_some());
    assert!(got.max_context_window.is_none(), "never guessed");
    assert!(got.last_tested.is_some() && !got.created_at.is_empty() && !got.updated_at.is_empty());
    assert!(!got.categories.is_empty());

    // A second run carries the counters forward instead of resetting them.
    store
        .rows
        .lock()
        .unwrap()
        .insert(got.id.clone(), got.clone());
    let second = eng
        .assess_model("kiro", "claude-sonnet-4.5", Level::Quick)
        .await
        .unwrap();
    assert_eq!(second.probe_count, 3, "2 + 1");
    assert_eq!(second.consecutive_fails, 0);
}

// go: internal/assessment/assessment_test.go::TestAssessModelStopsEarlyOnAuthError
#[tokio::test]
async fn assess_model_stops_early_on_auth_error() {
    let dispatch = Canned::new(401, r#"{"error":{"message":"no"}}"#);
    let eng = engine(dispatch.clone(), Arc::default(), false);
    let got = eng.assess_model("p", "m", Level::Deep).await.unwrap();
    assert_eq!(dispatch.calls(), 1, "early stop on auth_error");
    assert_eq!(got.status, "auth_error");
    assert_eq!(got.consecutive_fails, 1);
    assert_eq!(got.success_rate, 0.0);
}

// go: internal/assessment/assessment_test.go::TestAssessModelCarriesFailureStreak
#[tokio::test]
async fn assess_model_carries_failure_streak() {
    let store = Arc::new(FakeStore::default());
    store.rows.lock().unwrap().insert(
        "p/m".into(),
        AssessmentRow {
            id: "p/m".into(),
            provider_id: "p".into(),
            model_id: "m".into(),
            consecutive_fails: 2,
            probe_count: 4,
            ..Default::default()
        },
    );
    let eng = engine(Canned::new(500, "{}"), store, false);
    let got = eng.assess_model("p", "m", Level::Quick).await.unwrap();
    assert_eq!(got.consecutive_fails, 3, "2 prior + this run");
    assert_eq!(got.probe_count, 5);
    assert!(got.latency_p50.is_none(), "null when no probe worked");
}

// go: internal/assessment/assessment_test.go::TestRunAssessmentCountsAndPersists
#[tokio::test]
async fn run_assessment_counts_and_persists() {
    let store = Arc::new(FakeStore::default());
    let eng = engine(Canned::new(429, "{}"), store.clone(), false);
    let targets = vec![
        ("p".to_owned(), "ok".to_owned()),
        ("p".to_owned(), "limited".to_owned()),
    ];
    let run = eng
        .run_assessment(&targets, Level::Quick, "on_demand")
        .await
        .unwrap();
    assert_eq!((run.models_tested, run.models_rate_limited), (2, 2));
    assert!(run.trigger == "on_demand" && run.completed_at.is_some() && run.duration_ms >= 0);
    assert_eq!(store.saved.lock().unwrap().len(), 2);
}

// go: internal/assessment/assessment_test.go::TestPercentile
#[test]
fn percentile_is_ceil_indexed() {
    let values = [10, 20, 30, 40];
    assert_eq!(percentile(&values, 50), 20);
    assert_eq!(percentile(&values, 95), 40);
    assert_eq!(percentile(&[], 50), 0);
}

fn categorized(
    model: &str,
    configure: impl FnOnce(&mut busbar_policy::assessment::ModelAssessment),
) -> (
    busbar_policy::assessment::ModelAssessment,
    busbar_policy::assessment::Tier,
) {
    use busbar_policy::assessment::{Categorizer, ModelAssessment};
    let mut measured = ModelAssessment {
        model_id: model.into(),
        ..Default::default()
    };
    configure(&mut measured);
    measured.categories = Categorizer::categorize(&measured);
    let tier = Categorizer::assign_tier(model);
    (measured, tier)
}

// go: internal/assessment/assessment_test.go::TestCategorizerPortsModelPatterns
#[test]
fn categorizer_ports_model_patterns() {
    use busbar_policy::assessment::{Category::*, Tier};
    for (model, tier, among) in [
        (
            "claude-opus-4.5",
            Tier::Premium,
            vec![ReasoningDeep, Coding],
        ),
        ("claude-3-5-haiku-20241022", Tier::Fast, vec![Fast]),
        ("gpt-5.1", Tier::Premium, vec![Coding, Chat]),
        ("totally-unknown-model", Tier::Balanced, vec![Chat]),
    ] {
        let (measured, got_tier) = categorized(model, |_| {});
        assert_eq!(got_tier, tier, "{model}");
        for want in among {
            assert!(
                measured.categories.contains(&want),
                "{model}: {:?}",
                measured.categories
            );
        }
    }
    let (measured, _) = categorized("mystery-model", |m| {
        m.latency_p50 = Some(1500);
        m.supports_tool_call = true;
        m.supports_vision = true;
    });
    for want in [Fast, ToolCall, Vision] {
        assert!(
            measured.categories.contains(&want),
            "{:?}",
            measured.categories
        );
    }
    assert!(
        !measured.categories.contains(&Chat),
        "no chat fallback once measured traits matched"
    );
}

// go: internal/assessment/assessment_test.go::TestFitnessScoresStayBounded
#[test]
fn fitness_scores_stay_bounded() {
    use busbar_policy::assessment::Categorizer;
    let (mut measured, tier) = categorized("claude-sonnet-4.5", |m| {
        m.latency_p50 = Some(1200);
        m.success_rate = 0.9;
    });
    measured.tier = tier;
    let scores = Categorizer::all_fitness(&measured);
    assert!(!scores.is_empty());
    for (category, score) in scores {
        assert!(
            (0.0..=1.0).contains(&score),
            "fitness[{category:?}] = {score}"
        );
    }
}

fn working() -> ProbeResult {
    classify(200, OK_BODY)
}

// go: internal/assessment/assessment_test.go::TestSelfHealRevivesDisabledPair
#[test]
fn self_heal_revives_disabled_pair() {
    let breaker = breaker_for("testprov", "reviveme", Default::default());
    for _ in 0..15 {
        breaker.record_failure(); // 5 failures x 3 cooldown cycles disables the pair
    }
    assert_eq!(breaker.state(), State::Disabled, "full escalation");
    self_heal(config(true), "testprov", "reviveme", &working());
    assert_eq!(
        breaker.state(),
        State::Closed,
        "a probe proved the pair works"
    );
}

// go: internal/assessment/assessment_test.go::TestSelfHealChargesNothingForFailures
#[test]
fn self_heal_charges_nothing_for_failures() {
    for (status, error) in [
        (Status::Broken, "HTTP 500"),
        (Status::AuthError, "Auth failed: 401"),
        (Status::RateLimited, "Rate limited"),
        (Status::Timeout, "Probe timed out"),
    ] {
        let result = ProbeResult {
            status,
            latency_ms: 1,
            error: error.into(),
            content: String::new(),
            supports_streaming: false,
        };
        self_heal(config(true), "testprov", "lanecharges", &result);
    }
    assert_eq!(
        breaker_for("testprov", "lanecharges", Default::default()).state(),
        State::Closed
    );
}

// go: internal/assessment/assessment_test.go::TestSelfHealDisabledDoesNothing
#[test]
fn self_heal_disabled_does_nothing() {
    let breaker = breaker_for("testprov", "healoff", Default::default());
    for _ in 0..5 {
        breaker.record_failure();
    }
    self_heal(config(false), "testprov", "healoff", &working());
    assert_eq!(
        breaker.state(),
        State::Cooling,
        "heal off must not touch the breaker"
    );
}

/// The sweep lock is process-wide (as in Go); tests run in parallel, so they queue here.
static ONE_SWEEP: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn post_assess(
    state: &crate::ApiState,
    dispatch: Arc<Canned>,
    body: &str,
) -> (StatusCode, Value) {
    let _turn = ONE_SWEEP.lock().await;
    let response = run_assess(state, body.as_bytes(), dispatch, config(true)).await;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

// go: internal/handlers/dashboard/assess_test.go::TestHandleAssessProbesScopedModelAndPersists
#[tokio::test]
async fn handle_assess_probes_scoped_model_and_persists() {
    let (_dir, state) = state();
    let (status, body) = post_assess(
        &state,
        Canned::new(200, OK_BODY),
        r#"{"scope":{"type":"model","providerId":"kiro","modelId":"claude-sonnet-4.5"},"level":"quick"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        (
            body["run"]["modelsTested"].clone(),
            body["run"]["modelsPassed"].clone()
        ),
        (json!(1), json!(1))
    );
    let data = body["data"].as_array().unwrap();
    assert_eq!(data.len(), 1);
    assert_eq!(
        (data[0]["status"].as_str(), data[0]["id"].as_str()),
        (Some("working"), Some("kiro/claude-sonnet-4.5"))
    );

    // GET returns the persisted rows: the dashboard reads measured health here.
    let persisted = state.repo.list_assessments().unwrap();
    assert_eq!(persisted.len(), 1);
    assert_eq!(persisted[0].id, "kiro/claude-sonnet-4.5");
}

// go: internal/handlers/dashboard/assess_test.go::TestHandleAssessValidatesScopeAndLevel
#[tokio::test]
async fn handle_assess_validates_scope_and_level() {
    let (_dir, state) = state();
    for body in [
        r#"{"scope":{"type":"galaxy"}}"#,
        r#"{"scope":{"type":"provider"}}"#,
        r#"{"scope":{"type":"model"}}"#,
        r#"{"scope":{"type":"model","providerId":"p","modelId":"m"},"level":"extreme"}"#,
    ] {
        let (status, resp) = post_assess(&state, Canned::new(200, OK_BODY), body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {resp}");
    }
}

// go: internal/handlers/dashboard/assess_test.go::TestHandleAssessProviderScopeUsesCustomModels
#[tokio::test]
async fn handle_assess_provider_scope_uses_custom_models() {
    let (_dir, state) = state();
    state
        .repo
        .set_kv(
            "customModels",
            "kiro|claude-sonnet-4.5|llm",
            r#"{"id":"claude-sonnet-4.5","providerAlias":"kiro","type":"llm"}"#,
        )
        .unwrap();
    state
        .repo
        .set_kv(
            "customModels",
            "kiro|img-maker|image",
            r#"{"id":"img-maker","providerAlias":"kiro","type":"image"}"#,
        )
        .unwrap();
    let dispatch = Canned::new(200, OK_BODY);
    let (status, body) = post_assess(
        &state,
        dispatch.clone(),
        r#"{"scope":{"type":"provider","providerId":"kiro"},"level":"quick"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        dispatch.calls(),
        1,
        "the LLM row only; media kinds are not chat-probed"
    );
}

// go: internal/handlers/dashboard/assess_test.go::TestHandleAssessWorkingProbeRevivesDisabledPair
#[tokio::test]
async fn handle_assess_working_probe_revives_disabled_pair() {
    let (_dir, state) = state();
    let breaker = breaker_for("kiro-revive", "claude-sonnet-4.5", Default::default());
    for _ in 0..15 {
        breaker.record_failure();
    }
    assert_eq!(breaker.state(), State::Disabled);
    let (status, _) = post_assess(
        &state,
        Canned::new(200, OK_BODY),
        r#"{"scope":{"type":"model","providerId":"kiro-revive","modelId":"claude-sonnet-4.5"},"level":"quick"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        breaker.state(),
        State::Closed,
        "the assessment proved the pair answers"
    );
}
