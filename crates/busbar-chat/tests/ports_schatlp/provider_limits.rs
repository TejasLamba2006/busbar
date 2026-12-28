//! Go `provider_limits_test.go` and `provider_budget_test.go`.

use std::time::{Duration, Instant};

use axum::http::HeaderMap;
use busbar_chat::provider_limits::{
    AXIS_BUDGET, ProviderLimitAttempt, ProviderLimitState, acquire_provider_attempt,
    provider_limit_refusal, provider_node_blocked, record_provider_limit, write_provider_budget_alert,
};
use busbar_db::repo::ProviderLimits;
use serde_json::json;

use crate::common::{Fixture, Reply, call, chat, fixture, spawn_mock};

const BODY: &[u8] = br#"{"messages":[]}"#;

fn now_plus(hours: i64) -> String {
    (chrono::Utc::now() + chrono::Duration::hours(hours))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// A custom provider node carrying a policy.
fn seed_node(f: &Fixture, id: &str, limits: ProviderLimits) {
    seed_node_at(f, id, "https://example.test/v1", limits);
}

fn seed_node_at(f: &Fixture, id: &str, base_url: &str, limits: ProviderLimits) {
    let data = json!({"prefix": id, "apiType": "openai-compatible", "baseUrl": base_url});
    f.repo
        .create_provider_node(id, Some("openai-compatible"), Some(id), data.as_object().unwrap())
        .expect("create node");
    f.repo.set_provider_limits(id, &limits).expect("set limits");
}

/// An admitted attempt: the slot is held until this drops.
struct Held(Option<busbar_auth::middleware::ratelimit::ProviderSlot>);

impl std::fmt::Debug for Held {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Held({})", self.0.is_some())
    }
}

impl Held {
    fn has_slot(&self) -> bool {
        self.0.is_some()
    }
}

async fn acquire(
    f: &Fixture,
    state: &ProviderLimitState,
    provider: &str,
) -> busbar_core::Result<Held> {
    acquire_provider_attempt(
        &f.repo,
        &f.state.provider_limiter,
        state,
        provider,
        "glm-5.3",
        "conn-1",
        BODY,
    )
    .await
    .map(Held)
}

fn upstream(error: busbar_core::Error) -> (u16, String) {
    match error {
        busbar_core::Error::Upstream { status, body } => (status, body),
        other => panic!("refusal = {other:?}, want an upstream error"),
    }
}

fn seed_node_usage(f: &Fixture, node: &str, tokens: i64) {
    f.exec(
        "INSERT INTO usageHistory (timestamp, provider, model, connectionId, apiKey, endpoint, promptTokens, completionTokens, cost, status, tokens, meta) VALUES (?, ?, 'glm-5.3', 'conn-1', 'upstream-cred', '/v1/chat/completions', ?, 0, 0.01, 'success', '{}', '')",
        vec![now_plus(0), node.to_owned(), tokens.to_string()],
    );
}

// go: internal/handlers/chat/provider_limits_test.go::TestAcquireProviderAttempt_UnlimitedProviderReturnsNoSlot
#[tokio::test]
async fn an_unlimited_provider_gets_no_slot() {
    let f = fixture();
    let state = ProviderLimitState::default();
    let slot = acquire(&f, &state, "deepseek").await.expect("admitted");
    assert!(!slot.has_slot());
}

// go: internal/handlers/chat/provider_limits_test.go::TestAcquireProviderAttempt_RefusalIsARateLimitErrorNamingTheAttempt
#[tokio::test]
async fn a_refusal_is_a_429_naming_the_attempt() {
    let f = fixture();
    seed_node(&f, "node-nara", ProviderLimits { rpm: 1, ..Default::default() });
    let state = ProviderLimitState::default();

    let slot = acquire(&f, &state, "node-nara").await.expect("first attempt");
    assert!(slot.has_slot(), "first attempt must be an admitted slot");
    drop(slot);

    let error = acquire(&f, &state, "node-nara").await.expect_err("window is full");
    let attempt = provider_limit_refusal(&error).expect("a provider refusal");
    let (status, body) = upstream(error);
    assert_eq!(status, 429);
    for want in [r#""attempts""#, r#""scope":"provider""#, "node-nara", r#""reason":"rpm""#] {
        assert!(body.contains(want), "refusal body misses {want}: {body}");
    }
    assert_eq!(
        (attempt.provider.as_str(), attempt.axis.as_str(), attempt.limit),
        ("node-nara", "rpm", 1)
    );
}

// go: internal/handlers/chat/provider_limits_test.go::TestAcquireProviderAttempt_RefusedProviderIsNotWaitedOnTwice
#[tokio::test]
async fn a_refused_provider_is_not_waited_on_twice() {
    let f = fixture();
    seed_node(&f, "node-nara", ProviderLimits { rpm: 1, queue_timeout_ms: 120, ..Default::default() });
    let state = ProviderLimitState::default();
    drop(acquire(&f, &state, "node-nara").await.expect("first attempt"));

    let start = Instant::now();
    acquire(&f, &state, "node-nara").await.expect_err("window is full");
    assert!(start.elapsed() >= Duration::from_millis(100), "first refusal took {:?}", start.elapsed());

    let start = Instant::now();
    acquire(&f, &state, "node-nara").await.expect_err("stays refused for the request");
    assert!(start.elapsed() <= Duration::from_millis(60), "second refusal took {:?}", start.elapsed());
}

// go: internal/handlers/chat/provider_limits_test.go::TestAcquireProviderAttempt_MemoisesThePolicyForTheRequest
#[tokio::test]
async fn the_policy_is_memoised_for_the_request() {
    let f = fixture();
    seed_node(&f, "node-nara", ProviderLimits { rpm: 1, ..Default::default() });
    let state = ProviderLimitState::default();
    drop(acquire(&f, &state, "node-nara").await.expect("first attempt"));

    f.repo
        .set_provider_limits("node-nara", &ProviderLimits { rpm: 500, ..Default::default() })
        .expect("raise limit");
    assert!(
        acquire(&f, &state, "node-nara").await.is_err(),
        "the same request re-read the policy"
    );
    let fresh = ProviderLimitState::default();
    let slot = acquire(&f, &fresh, "node-nara").await.expect("a new request picks up the raised limit");
    assert!(slot.has_slot());
}

// go: internal/handlers/chat/provider_limits_test.go::TestAcquireProviderAttempt_FailsOpenWhenThePolicyCannotBeRead
#[tokio::test]
async fn an_unreadable_policy_fails_open() {
    let f = fixture();
    f.exec("DROP TABLE providerNodes", vec![]);
    let state = ProviderLimitState::default();
    let slot = acquire(&f, &state, "node-nara").await.expect("the attempt proceeds");
    assert!(!slot.has_slot());
}

// go: internal/handlers/chat/provider_limits_test.go::TestRecordProviderLimit_DebugTrailWithoutACooldown
#[test]
fn a_refusal_leaves_a_debug_trail_and_no_cooldown() {
    let f = fixture();
    seed_node(&f, "node-nara", ProviderLimits { rpm: 1, ..Default::default() });
    f.insert_conn("node-nara", "conn-nara", 1, r#"{"apiKey":"sk-test-nara"}"#);
    let state = ProviderLimitState::default();
    let attempt = ProviderLimitAttempt {
        provider: "node-nara".into(),
        axis: "rpm".into(),
        limit: 1,
        retry_after: 3,
        ..Default::default()
    };

    record_provider_limit(
        &f.repo,
        &f.state.provider_limiter,
        &state,
        "node-nara",
        "glm-5.3",
        "conn-nara",
        &attempt,
    );

    let data = f.connection_data("conn-nara");
    assert!(data.contains("rpm"), "lastError does not name the axis that refused: {data}");
    assert!(
        busbar_db::repo::connection_cooldown_until(&data).is_none(),
        "a busy endpoint is not a dead credential"
    );
    let trail = state.snapshot_attempts();
    assert_eq!(trail.len(), 1, "{trail:?}");
    assert_eq!(trail[0].provider, "node-nara");
}

// go: internal/handlers/chat/provider_limits_test.go::TestAcquireProviderAttempt_RefusesAnExpiredContract
#[tokio::test]
async fn an_expired_contract_is_refused_with_a_403() {
    let f = fixture();
    seed_node(
        &f,
        "node-nara",
        ProviderLimits { contract_expires_at: now_plus(-24), ..Default::default() },
    );
    let state = ProviderLimitState::default();
    let (status, body) = upstream(acquire(&f, &state, "node-nara").await.expect_err("refusal"));
    assert_eq!(status, 403, "waiting cannot end a contract");
    for want in ["provider_contract_expired", "node-nara", r#""reason":"contract""#] {
        assert!(body.contains(want), "refusal body misses {want}: {body}");
    }
}

// go: internal/handlers/chat/provider_limits_test.go::TestAcquireProviderAttempt_RefusesASpentLifetimeQuota
#[tokio::test]
async fn a_spent_lifetime_quota_blocks_at_exactly_the_limit() {
    for (name, used, want_deny) in [
        ("one token short stays usable", 99, false),
        ("exactly the quota is spent", 100, true),
        ("past the quota is spent", 150, true),
    ] {
        let f = fixture();
        seed_node(&f, "node-nara", ProviderLimits { token_quota: 100, ..Default::default() });
        seed_node_usage(&f, "node-nara", used);
        let state = ProviderLimitState::default();
        let result = acquire(&f, &state, "node-nara").await;
        if !want_deny {
            assert!(matches!(result, Ok(ref held) if !held.has_slot()), "{name}: usable node");
            continue;
        }
        let (status, body) = upstream(result.expect_err(name));
        assert_eq!(status, 403, "{name}");
        assert!(body.contains("provider_token_quota_exhausted"), "{name}: {body}");
    }
}

// go: internal/handlers/chat/provider_limits_test.go::TestAcquireProviderAttempt_QuotaResetRestoresTheNode
#[tokio::test]
async fn a_quota_reset_restores_the_node() {
    let f = fixture();
    seed_node(&f, "node-nara", ProviderLimits { token_quota: 100, ..Default::default() });
    seed_node_usage(&f, "node-nara", 100);
    let state = ProviderLimitState::default();
    assert!(acquire(&f, &state, "node-nara").await.is_err(), "a spent quota was admitted");

    f.repo.reset_provider_quota("node-nara").expect("reset");
    let fresh = ProviderLimitState::default();
    let slot = acquire(&f, &fresh, "node-nara").await.expect("usable again");
    assert!(!slot.has_slot());
}

// go: internal/handlers/chat/provider_limits_test.go::TestProviderNodeBlocked_FailsOpenWhenUsageCannotBeRead
#[test]
fn an_unreadable_ledger_does_not_block_the_node() {
    let f = fixture();
    let state = ProviderLimitState::default();
    let limits = ProviderLimits { token_quota: 1, ..Default::default() };
    state.cache_limits("node-nara", limits.clone());
    f.exec("DROP TABLE usageHistory", vec![]);
    assert_eq!(provider_node_blocked(&f.repo, &state, "node-nara", &limits), None);
}

// go: internal/handlers/chat/provider_limits_test.go::TestGetBestConnection_SkipsAnUnusableNode
#[tokio::test]
async fn selection_skips_an_unusable_node_and_reports_its_reason() {
    let upstream = spawn_mock(|_, _| Reply::ok("served")).await;
    let f = fixture();
    seed_node_at(
        &f,
        "node-nara",
        &upstream.url,
        ProviderLimits { contract_expires_at: now_plus(24), ..Default::default() },
    );
    f.upstream_conn("node-nara", "conn-nara", 1, &upstream.url);

    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("node-nara/glm-5.3")).await;
    assert_eq!(status.as_u16(), 200, "a usable node must serve: {body}");

    // The next request carries its own state, so the expiry is read afresh.
    f.repo
        .set_provider_limits(
            "node-nara",
            &ProviderLimits { contract_expires_at: now_plus(-24), ..Default::default() },
        )
        .expect("expire");
    let hits = upstream.hits();
    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("node-nara/glm-5.3")).await;
    assert_eq!(status.as_u16(), 403, "{body}");
    assert!(body.contains("provider_contract_expired"), "selection refusal does not name the cause: {body}");
    assert_eq!(upstream.hits(), hits, "an expired node must not be dialled");
}

// go: internal/handlers/chat/provider_limits_test.go::TestResolveModel_UnusableNodeStillResolvesToTheNode
#[test]
fn an_unusable_node_still_resolves_to_the_node() {
    let f = fixture();
    f.insert_conn("node-nara", "conn-nara", 1, r#"{"apiKey":"sk-nara"}"#);
    seed_node(
        &f,
        "node-nara",
        ProviderLimits { contract_expires_at: now_plus(-24), ..Default::default() },
    );
    let target = busbar_chat::resolution::resolve_model(&f.state, "node-nara/glm-5.3").expect("resolve");
    assert_eq!(target.provider, "node-nara", "a fall-through hides the node's own refusal");
    assert_eq!(target.connection_id, "", "the node has no usable connection to pin");
}

fn seed_spend(f: &Fixture, provider: &str, cost: f64, prompt: i64, completion: i64, at: &str) {
    f.exec(
        "INSERT INTO usageHistory (timestamp, provider, model, connectionId, apiKey, endpoint, promptTokens, completionTokens, cost, status, tokens, meta) VALUES (?, ?, 'glm-5.3', 'conn-1', 'sk-test', '/v1/chat/completions', ?, ?, ?, 'success', '{}', '')",
        vec![at.to_owned(), provider.to_owned(), prompt.to_string(), completion.to_string(), cost.to_string()],
    );
}

fn daily_budget(alert_pct: i64, hard_cutoff: bool) -> ProviderLimits {
    ProviderLimits {
        cost_limit_micros: 1_000_000,
        cost_period: "daily".into(),
        cost_alert_pct: alert_pct,
        cost_hard_cutoff: hard_cutoff,
        ..Default::default()
    }
}

// go: internal/handlers/chat/provider_budget_test.go::TestAcquireProviderAttempt_BudgetHardCutoffRefusesWith402
#[tokio::test]
async fn a_hard_cutoff_budget_refuses_with_a_402() {
    let f = fixture();
    seed_node(&f, "node-nara", daily_budget(0, true));
    seed_spend(&f, "node-nara", 1.0, 10, 5, &now_plus(0));
    let state = ProviderLimitState::default();

    let error = acquire(&f, &state, "node-nara").await.expect_err("admitted past the cutoff");
    let attempt = provider_limit_refusal(&error).expect("a provider refusal");
    let (status, body) = upstream(error);
    assert_eq!(status, 402);
    for want in ["node-nara", r#""reason":"budget""#, "provider_budget_exhausted", r#""limitMicros":1000000"#] {
        assert!(body.contains(want), "refusal body misses {want}: {body}");
    }
    assert_eq!(attempt.axis, AXIS_BUDGET);
    assert_eq!(attempt.limit_micros, 1_000_000);
    assert!(attempt.retry_after >= 1, "retryAfter = {}", attempt.retry_after);
}

// go: internal/handlers/chat/provider_budget_test.go::TestAcquireProviderAttempt_BudgetSoftCeilingServesWithAlertHeader
#[tokio::test]
async fn a_soft_ceiling_serves_with_the_alert_header() {
    let f = fixture();
    seed_node(&f, "node-nara", daily_budget(50, false));
    seed_spend(&f, "node-nara", 0.6, 10, 5, &now_plus(0));
    let state = ProviderLimitState::default();
    acquire(&f, &state, "node-nara").await.expect("a node under its soft ceiling is served");

    let mut headers = HeaderMap::new();
    write_provider_budget_alert(&mut headers, &state, "node-nara");
    assert_eq!(headers.get("x-budget-status").map(|v| v.to_str().unwrap()), Some("approaching"));

    let mut headers = HeaderMap::new();
    write_provider_budget_alert(&mut headers, &state, "node-unrelated");
    assert!(headers.get("x-budget-status").is_none(), "an unarmed provider must not label its response");
}

// go: internal/handlers/chat/provider_budget_test.go::TestAcquireProviderAttempt_BudgetUnderThresholdIsInvisible
#[tokio::test]
async fn a_budget_under_its_threshold_is_invisible() {
    let f = fixture();
    seed_node(&f, "node-nara", daily_budget(50, false));
    seed_spend(&f, "node-nara", 0.1, 10, 5, &now_plus(0));
    let state = ProviderLimitState::default();
    acquire(&f, &state, "node-nara").await.expect("under-threshold node is served");
    let mut headers = HeaderMap::new();
    write_provider_budget_alert(&mut headers, &state, "node-nara");
    assert!(headers.get("x-budget-status").is_none());
}

// go: internal/handlers/chat/provider_budget_test.go::TestAcquireProviderAttempt_BudgetReadFailureFailsOpen
#[tokio::test]
async fn a_failed_budget_read_fails_open() {
    for broken in ["usageHistory", "providerNodes"] {
        let f = fixture();
        seed_node(
            &f,
            "node-nara",
            ProviderLimits {
                cost_limit_micros: 1,
                cost_period: "daily".into(),
                cost_hard_cutoff: true,
                ..Default::default()
            },
        );
        f.exec(&format!("DROP TABLE {broken}"), vec![]);
        let state = ProviderLimitState::default();
        acquire(&f, &state, "node-nara")
            .await
            .unwrap_or_else(|e| panic!("a failed read of {broken} locked the node out: {e:?}"));
    }
}

// go: internal/handlers/chat/provider_budget_test.go::TestProviderNodeVerdict_BudgetWindowFloorsTheRead
#[tokio::test]
async fn spend_outside_the_window_does_not_count() {
    let f = fixture();
    seed_node(&f, "node-nara", daily_budget(0, false));
    let yesterday = (chrono::Utc::now() - chrono::Duration::hours(25))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    seed_spend(&f, "node-nara", 5.0, 0, 0, &yesterday);
    let state = ProviderLimitState::default();
    acquire(&f, &state, "node-nara")
        .await
        .expect("yesterday's spend refused today's request");
}

