//! Spend budgets: refusal, alerting, fail-open reads and webhook events.

use super::*;
use busbar_policy::{
    budget,
    policy::{Plan, PlanSource},
};
use serde_json::Map;
use std::sync::{
    Mutex,
    atomic::{AtomicUsize, Ordering},
};

struct StubBudget {
    spend: budget::Spend,
    error: Option<&'static str>,
    calls: AtomicUsize,
}

impl StubBudget {
    fn new(micros: i64, tokens: i64) -> Arc<Self> {
        Arc::new(Self {
            spend: budget::Spend { micros, tokens },
            error: None,
            calls: AtomicUsize::new(0),
        })
    }
}

impl budget::Reader for StubBudget {
    fn spend_for_key_since(&self, _raw_key: &str, _since: &str) -> Result<budget::Spend, String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.error
            .map_or(Ok(self.spend), |error| Err(error.to_owned()))
    }
}

struct StubPlan(Plan);

impl PlanSource for StubPlan {
    fn get_plan(&self, id: &str) -> Option<Plan> {
        (self.0.id == id).then(|| self.0.clone())
    }
}

#[derive(Default)]
struct Recorder(Mutex<Vec<(String, Map<String, Value>)>>);

impl QuotaNotifier for Recorder {
    fn notify(&self, event: &str, payload: Map<String, Value>) {
        self.0.lock().unwrap().push((event.to_owned(), payload));
    }
}

fn budget_key(micros: i64, tokens: i64, period: &str, alert_pct: i64, hard_cutoff: bool) -> ApiKey {
    api_key(
        "budget",
        "sk-budget-abcdefghijklmnop",
        json!({
            "limitMicros": micros, "limitTokens": tokens, "budgetPeriod": period,
            "alertPct": alert_pct, "hardCutoff": i64::from(hard_cutoff),
        }),
    )
}

fn limiter_with(reader: Arc<StubBudget>) -> Arc<RateLimiter> {
    let limiter = RateLimiter::new(MINUTE);
    limiter.set_budget_reader(reader);
    limiter
}

// go: internal/middleware/ratelimit_budget_test.go::TestBudgetRefusesExhaustedKey
#[tokio::test]
async fn budget_refuses_an_exhausted_key() {
    let limiter = limiter_with(StubBudget::new(2_000_000, 10));
    let router = app(state(&limiter), ok);
    let response = send(
        &router,
        &budget_key(1_000_000, 0, budget::PERIOD_MONTHLY, 0, true),
    )
    .await;
    assert_eq!(response.status(), StatusCode::PAYMENT_REQUIRED);
    assert_eq!(header(&response, "x-budget-limit"), "1.00");
    assert_eq!(header(&response, "x-budget-spent"), "2.00");
    assert!(
        !header(&response, "retry-after").is_empty(),
        "a monthly budget resets"
    );
}

// go: internal/middleware/ratelimit_budget_test.go::TestBudgetTokenAxisRefusal
#[tokio::test]
async fn budget_token_axis_refusal() {
    let limiter = limiter_with(StubBudget::new(0, 5000));
    let router = app(state(&limiter), ok);
    let response = send(&router, &budget_key(0, 1000, budget::PERIOD_DAILY, 0, true)).await;
    assert_eq!(response.status(), StatusCode::PAYMENT_REQUIRED);
    assert_eq!(header(&response, "x-budget-limit"), "1000");
    assert_eq!(header(&response, "x-budget-spent"), "5000");
}

// go: internal/middleware/ratelimit_budget_test.go::TestBudgetSoftCeilingAlertsButServes
#[tokio::test]
async fn budget_soft_ceiling_alerts_but_serves() {
    let reader = StubBudget::new(1_500_000, 10);
    let limiter = limiter_with(Arc::clone(&reader));
    let router = app(state(&limiter), ok);
    let response = send(
        &router,
        &budget_key(1_000_000, 0, budget::PERIOD_MONTHLY, 0, false),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "soft ceiling alerts, it does not refuse"
    );
    assert_eq!(header(&response, "x-budget-status"), "approaching");
    assert_eq!(reader.calls.load(Ordering::SeqCst), 1);
}

// go: internal/middleware/ratelimit_budget_test.go::TestBudgetAlertThresholdHeader
#[tokio::test]
async fn budget_alert_threshold_header() {
    let limiter = limiter_with(StubBudget::new(850_000, 0));
    let router = app(state(&limiter), ok);
    let response = send(
        &router,
        &budget_key(1_000_000, 0, budget::PERIOD_MONTHLY, 80, true),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK, "under the ceiling");
    assert_eq!(header(&response, "x-budget-status"), "approaching");
}

// go: internal/middleware/ratelimit_budget_test.go::TestBudgetUnarmedKeyCostsNoRead
#[tokio::test]
async fn budget_unarmed_key_costs_no_read() {
    let reader = StubBudget::new(9_999_999, 0);
    let limiter = limiter_with(Arc::clone(&reader));
    let router = app(state(&limiter), ok);
    let response = send(
        &router,
        &api_key("plain", "sk-plain-abcdefghijklmnop", json!({})),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        reader.calls.load(Ordering::SeqCst),
        0,
        "reader called for an unarmed key"
    );
    assert_eq!(header(&response, "x-budget-status"), "");
}

// go: internal/middleware/ratelimit_budget_test.go::TestBudgetReadFailureFailsOpen
#[tokio::test]
async fn budget_read_failure_fails_open() {
    let reader = Arc::new(StubBudget {
        spend: budget::Spend::default(),
        error: Some("db down"),
        calls: AtomicUsize::new(0),
    });
    let limiter = limiter_with(reader);
    let router = app(state(&limiter), ok);
    let response = send(
        &router,
        &budget_key(1_000_000, 0, budget::PERIOD_MONTHLY, 0, true),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK, "fail open");
}

// go: internal/middleware/ratelimit_budget_test.go::TestBudgetNoReaderWiredFailsOpen
#[tokio::test]
async fn budget_without_a_reader_fails_open() {
    let limiter = RateLimiter::new(MINUTE);
    let router = app(state(&limiter), ok);
    let response = send(
        &router,
        &budget_key(1_000_000, 0, budget::PERIOD_MONTHLY, 0, true),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK, "no reader wired");
}

// go: internal/middleware/ratelimit_budget_test.go::TestBudgetTotalPeriodHasNoRetryAfter
#[tokio::test]
async fn budget_total_period_has_no_retry_after() {
    let limiter = limiter_with(StubBudget::new(5_000_000, 0));
    let router = app(state(&limiter), ok);
    let response = send(
        &router,
        &budget_key(1_000_000, 0, budget::PERIOD_TOTAL, 0, true),
    )
    .await;
    assert_eq!(response.status(), StatusCode::PAYMENT_REQUIRED);
    assert_eq!(
        header(&response, "retry-after"),
        "",
        "a total budget never resets"
    );
}

// go: internal/middleware/ratelimit_budget_test.go::TestBudgetRunsBeforeTPM
#[tokio::test]
async fn budget_runs_before_tpm() {
    let limiter = limiter_with(StubBudget::new(2_000_000, 0));
    let router = app(state(&limiter), ok);
    let mut key = budget_key(1_000_000, 0, budget::PERIOD_MONTHLY, 0, true);
    key.extra.insert("rateLimitTPM".into(), json!(1));
    assert_eq!(
        send(&router, &key).await.status(),
        StatusCode::PAYMENT_REQUIRED,
        "budget is checked before TPM"
    );
}

fn plan_with_budget(micros: i64, period: &str) -> Plan {
    Plan {
        id: "p1".into(),
        limit_micros: micros,
        period: period.into(),
        hard_cutoff: true,
        ..Plan::default()
    }
}

// go: internal/middleware/ratelimit_budget_test.go::TestBudgetKeyColumnOverridesPlan
#[tokio::test]
async fn budget_key_column_overrides_plan() {
    let limiter = limiter_with(StubBudget::new(1_500_000, 0));
    limiter.set_plan_source(Arc::new(StubPlan(plan_with_budget(
        10_000_000,
        budget::PERIOD_TOTAL,
    ))));
    let router = app(state(&limiter), ok);
    let mut key = budget_key(1_000_000, 0, budget::PERIOD_MONTHLY, 0, true);
    key.extra.insert("planId".into(), json!("p1"));
    assert_eq!(
        send(&router, &key).await.status(),
        StatusCode::PAYMENT_REQUIRED,
        "the key's own ceiling wins"
    );
}

// go: internal/middleware/ratelimit_budget_test.go::TestBudgetPlanAppliesWhenKeyHasNone
#[tokio::test]
async fn budget_plan_applies_when_the_key_has_none() {
    let limiter = limiter_with(StubBudget::new(2_000_000, 0));
    limiter.set_plan_source(Arc::new(StubPlan(plan_with_budget(
        1_000_000,
        budget::PERIOD_MONTHLY,
    ))));
    let router = app(state(&limiter), ok);
    let key = api_key(
        "planonly",
        "sk-planonly-abcdefghij",
        json!({"planId": "p1"}),
    );
    assert_eq!(
        send(&router, &key).await.status(),
        StatusCode::PAYMENT_REQUIRED,
        "the plan's ceiling governs"
    );
}

// go: internal/middleware/ratelimit_budget_webhook_test.go::TestBudgetWebhookFiresAlertAndExhausted
#[tokio::test]
async fn budget_events_name_the_key_and_carry_no_secret() {
    let reader = StubBudget::new(950_000, 10);
    let limiter = limiter_with(Arc::clone(&reader));
    let events = Arc::new(Recorder::default());
    limiter.set_notifier(events.clone());
    let router = app(state(&limiter), ok);
    let key = budget_key(1_000_000, 0, budget::PERIOD_MONTHLY, 90, true);
    let response = send(&router, &key).await;
    assert_eq!(response.status(), StatusCode::OK, "alerting serves");
    assert_eq!(header(&response, "x-budget-status"), "approaching");
    {
        let delivered = events.0.lock().unwrap();
        assert_eq!(delivered.len(), 1);
        let (event, payload) = &delivered[0];
        assert_eq!(event, "quota");
        assert_eq!(
            (payload["event"].as_str(), payload["name"].as_str()),
            (Some("quota"), Some("budget_approaching"))
        );
        assert_eq!(payload["apiKeyId"], "budget");
        assert_eq!(
            (
                payload["limitMicros"].as_i64(),
                payload["spendMicros"].as_i64()
            ),
            (Some(1_000_000), Some(950_000))
        );
        assert!(
            !payload.contains_key("key"),
            "payload carries a key field: {payload:?}"
        );
    }
    // The ledger now shows the key past its ceiling: the same key is refused and told so.
    let exhausted = StubBudget::new(2_000_000, 10);
    limiter.set_budget_reader(exhausted);
    let response = send(&router, &key).await;
    assert_eq!(response.status(), StatusCode::PAYMENT_REQUIRED);
    let delivered = events.0.lock().unwrap();
    assert_eq!(
        delivered
            .last()
            .map(|(_, payload)| payload["name"].as_str()),
        Some(Some("budget_exhausted"))
    );
}

// go: internal/middleware/ratelimit_budget_webhook_test.go::TestBudgetWebhookOffByDefault
#[tokio::test]
async fn budget_alerts_need_no_notifier() {
    let limiter = limiter_with(StubBudget::new(950_000, 10));
    let router = app(state(&limiter), ok);
    let response = send(
        &router,
        &budget_key(1_000_000, 0, budget::PERIOD_MONTHLY, 90, true),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "no notifier wired means no delivery, not an error"
    );
}
