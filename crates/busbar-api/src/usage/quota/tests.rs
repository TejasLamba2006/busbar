use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

use chrono::{DateTime, Utc};
use reqwest::header::{HeaderMap, HeaderValue};
use serde_json::{Value, json};

use super::*;
use crate::usage::{
    live::{
        Endpoints,
        testutil::{Mock, Reply, serve},
    },
    test_support::{
        body_json, has_quota_row, read_usage, runtime, seed, state, stored, updated_at,
    },
};

const GAP: Duration = Duration::from_millis(40);

fn rfc(offset: chrono::Duration) -> String {
    (Utc::now() + offset)
        .format("%Y-%m-%dT%H:%M:%SZ")
        .to_string()
}

fn glm_payload(used_percent: f64) -> String {
    format!(
        r#"{{"code":200,"msg":"ok","data":{{"limits":[{{"type":"TOKENS_LIMIT","percentage":{used_percent},"nextResetTime":{}}}],"level":"lite"}},"success":true}}"#,
        (Utc::now() + chrono::Duration::hours(1)).timestamp_millis()
    )
}

fn glm_endpoints(mock: &Mock) -> Endpoints {
    let mut endpoints = Endpoints::default();
    endpoints.glm.quota_china = mock.url.clone();
    endpoints
}

/// A connection the chat path parked after an error: account cooldown, per-model
/// lock and the error that caused them. `status` 0 leaves lastError off the row.
fn seed_locked_glm(state: &ApiState, id: &str, status: i64, model: &str, hold: chrono::Duration) {
    let until = rfc(hold);
    let mut data = json!({
        "apiKey": "sk-test", "status": "error", "backoffLevel": 2,
        "rateLimitedUntil": until, format!("modelLock_{model}"): until,
    });
    if status != 0 {
        data["lastError"] = json!({"status": status, "message": "upstream refused",
            "timestamp": rfc(-chrono::Duration::minutes(1))});
    }
    seed(state, id, "glm-cn", "apikey", &data);
}

fn model_locked(state: &ApiState, id: &str, model: &str) -> bool {
    stored(state, id)
        .get(&format!("modelLock_{model}"))
        .and_then(Value::as_str)
        .and_then(|stamp| DateTime::parse_from_rfc3339(stamp).ok())
        .is_some_and(|until| until.with_timezone(&Utc) > Utc::now())
}

fn cooling(state: &ApiState, id: &str) -> bool {
    stored(state, id)
        .get("rateLimitedUntil")
        .and_then(Value::as_str)
        .and_then(|stamp| DateTime::parse_from_rfc3339(stamp).ok())
        .is_some_and(|until| until.with_timezone(&Utc) > Utc::now())
}

// go: internal/handlers/dashboard/usage_release_lock_test.go::TestGetConnectionUsageReleases429Locks
#[tokio::test]
async fn releases_429_locks() {
    for (name, err_status, used, want_locked) in [
        ("healthy quota releases the 429 lock", 429, 25.0, false),
        ("exhausted window keeps the lock", 429, 100.0, true),
        ("credential strike keeps the lock", 401, 25.0, true),
        ("no recorded error keeps the lock", 0, 25.0, true),
    ] {
        let (_dir, state) = state();
        seed_locked_glm(
            &state,
            "conn-glm",
            err_status,
            "glm-5",
            chrono::Duration::hours(2),
        );
        let body = glm_payload(used);
        let mock = serve(move |_| Reply::json(&body)).await;
        let (status, _) = read_usage(
            &state,
            &runtime(glm_endpoints(&mock), Duration::ZERO),
            "conn-glm",
        )
        .await;
        assert_eq!(status, 200, "{name}");
        assert_eq!(
            model_locked(&state, "conn-glm", "glm-5"),
            want_locked,
            "{name}"
        );
        assert_eq!(cooling(&state, "conn-glm"), want_locked, "{name}");
    }
}

// go: internal/handlers/dashboard/usage_release_holdout_test.go::TestReleaseBillingHoldoutGate
#[test]
fn release_billing_holdout_gate() {
    let (_dir, state) = state();
    seed_locked_glm(
        &state,
        "conn-429",
        429,
        "glm-5",
        chrono::Duration::hours(24),
    );
    let mut quotas = serde_json::Map::new();
    quotas.insert("tokens".into(), json!({"remainingPercentage": 75}));
    let healthy = UsageResult {
        quotas,
        ..UsageResult::default()
    };
    quota_hooks::release_billing_holdout(
        &state,
        "conn-429",
        &healthy,
        Utc::now() - chrono::Duration::minutes(1),
    );
    assert!(
        model_locked(&state, "conn-429", "glm-5"),
        "a 429 park must survive the 402 hold-out lane"
    );
}

// go: internal/handlers/dashboard/usage_release_holdout_test.go::TestGetConnectionUsageReleases402Holdout
#[tokio::test]
async fn releases_402_holdout() {
    for (name, err_status, used, want_locked) in [
        ("healthy quota releases the 402 hold-out", 402, 25.0, false),
        ("exhausted window keeps the hold-out", 402, 100.0, true),
        // At the endpoint a healthy read also runs the 429 lane, which clears a 429 park.
        (
            "429 park is released by the 429 lane, not the 402 lane",
            429,
            25.0,
            false,
        ),
        ("no recorded error keeps the hold-out", 0, 25.0, true),
    ] {
        let (_dir, state) = state();
        seed_locked_glm(
            &state,
            "conn-glm",
            err_status,
            "glm-5",
            chrono::Duration::hours(24),
        );
        let body = glm_payload(used);
        let mock = serve(move |_| Reply::json(&body)).await;
        let (status, _) = read_usage(
            &state,
            &runtime(glm_endpoints(&mock), Duration::ZERO),
            "conn-glm",
        )
        .await;
        assert_eq!(status, 200, "{name}");
        assert_eq!(
            model_locked(&state, "conn-glm", "glm-5"),
            want_locked,
            "{name}"
        );
        assert_eq!(cooling(&state, "conn-glm"), want_locked, "{name}");
    }
}

/// A 402 hold-out ends once any wallet holds credit; a 429 park needs open windows.
#[test]
fn credit_in_one_wallet_releases_the_402_holdout() {
    let balance = |total: f64| json!({"used": 0, "total": total, "remainingPercentage": if total > 0.0 { 100 } else { 0 }, "isCreditBalance": true});
    for (name, status, quotas, want_locked) in [
        ("one funded currency", 402, json!({"Balance (USD)": balance(0.0), "Balance (CNY)": balance(10.0)}), false),
        ("no funded currency", 402, json!({"Balance (USD)": balance(0.0), "Balance (CNY)": balance(0.0)}), true),
        ("a wallet that reports only an amount", 402, json!({"wallet": {"remaining": 5, "isCreditBalance": true}}), false),
        ("purchased credit behind a spent day", 402, json!({"daily": {"used": 9, "total": 9}, "purchased": {"remaining": 5, "total": 5, "isCreditBalance": true}}), false),
        ("credit is no answer to a rate limit", 429, json!({"wallet": {"remaining": 5, "isCreditBalance": true}}), true),
    ] {
        let (_dir, state) = state();
        seed_locked_glm(&state, "conn", status, "glm-5", chrono::Duration::hours(24));
        let read = UsageResult { quotas: quotas.as_object().unwrap().clone(), ..UsageResult::default() };
        let started = Utc::now();
        quota_hooks::release_rate_limit_locks(&state, "conn", &read, started);
        quota_hooks::release_billing_holdout(&state, "conn", &read, started);
        assert_eq!(cooling(&state, "conn"), want_locked, "{name}");
        assert_eq!(model_locked(&state, "conn", "glm-5"), want_locked, "{name}");
    }
}

fn quota_headers(used: &str, reset: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    for (name, value) in [
        ("x-quota-limit", "1000"),
        ("x-quota-used", used),
        ("x-quota-reset", reset),
    ] {
        headers.insert(name, HeaderValue::from_str(value).unwrap());
    }
    headers
}

fn quota_names() -> busbar_resilience::headerquota::HeaderQuotaNames {
    busbar_resilience::headerquota::HeaderQuotaNames {
        limit: "x-quota-limit".into(),
        used: "x-quota-used".into(),
        remaining: String::new(),
        reset: "x-quota-reset".into(),
    }
}

// go: internal/handlers/dashboard/usage_header_quota_test.go::TestHandleGetConnectionUsage_PrefersCapturedHeaderQuota
#[tokio::test]
async fn prefers_captured_header_quota() {
    let (_dir, state) = state();
    // No usage fetcher knows this provider; only the captured headers can answer.
    seed(
        &state,
        "conn-hq",
        "megaseek",
        "apikey",
        &json!({"apiKey": "k"}),
    );
    let reset = rfc(chrono::Duration::hours(12));
    busbar_resilience::headerquota::update(
        "conn-hq",
        &quota_headers("400", &reset),
        &quota_names(),
        std::time::SystemTime::now(),
    );
    let (status, out) = read_usage(
        &state,
        &runtime(Endpoints::default(), Duration::ZERO),
        "conn-hq",
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(out["source"], "response-headers", "{out}");
    let row = &out["quotas"]["daily"];
    assert_eq!(
        (row["total"].as_f64(), row["used"].as_f64()),
        (Some(1000.0), Some(400.0))
    );
    assert_eq!(row["remainingPercentage"].as_f64(), Some(60.0));
    busbar_resilience::headerquota::clear("conn-hq");
}

// go: internal/handlers/dashboard/usage_header_quota_test.go::TestHandleGetConnectionUsage_StaleHeaderQuotaFallsBack
#[tokio::test]
async fn stale_header_quota_falls_back() {
    let (_dir, state) = state();
    seed(
        &state,
        "conn-old",
        "megaseek",
        "apikey",
        &json!({"apiKey": "k"}),
    );
    let reset = rfc(-chrono::Duration::hours(1));
    busbar_resilience::headerquota::update(
        "conn-old",
        &quota_headers("400", &reset),
        &quota_names(),
        std::time::SystemTime::now(),
    );
    let (status, out) = read_usage(
        &state,
        &runtime(Endpoints::default(), Duration::ZERO),
        "conn-old",
    )
    .await;
    assert_eq!(status, 200);
    assert_ne!(
        out["source"], "response-headers",
        "an expired header reading was served"
    );
    busbar_resilience::headerquota::clear("conn-old");
}

static BURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// For plain `#[test]`s; async tests use `burn_guard_async`.
fn burn_guard() -> tokio::sync::MutexGuard<'static, ()> {
    let guard = BURN.blocking_lock();
    busbar_chat::quota::reset();
    guard
}

async fn burn_guard_async() -> tokio::sync::MutexGuard<'static, ()> {
    let guard = BURN.lock().await;
    busbar_chat::quota::reset();
    guard
}

// go: internal/handlers/dashboard/usage_burn_test.go::TestAttachBurnRatesMergesIntoQuotaRows
#[test]
fn attach_burn_rates_merges_into_quota_rows() {
    let _guard = burn_guard();
    let reset = Utc::now() + chrono::Duration::hours(12);
    let base = Utc::now() - chrono::Duration::hours(2);
    busbar_chat::quota::observe("conn-x/daily", 60.0, reset, base);
    let rate = busbar_chat::quota::observe(
        "conn-x/daily",
        50.0,
        reset,
        base + chrono::Duration::hours(2),
    )
    .expect("a rate");
    let mut response = json!({"plan": "megaseek", "quotas": {
        "daily": {"remainingPercentage": 50}, "other": {"remainingPercentage": 90}}});
    attach_burn_rates("conn-x", &mut response);
    let daily = &response["quotas"]["daily"];
    assert_eq!(
        daily["burnFractionPerHour"].as_f64(),
        Some(rate.fraction_per_hour)
    );
    assert_eq!(
        daily["burnResetAt"],
        reset.format("%Y-%m-%dT%H:%M:%SZ").to_string()
    );
    assert_eq!(
        daily["burnObservedAt"],
        rate.observed_at.format("%Y-%m-%dT%H:%M:%SZ").to_string()
    );
    assert_eq!(
        response["quotas"]["other"].as_object().unwrap().len(),
        1,
        "untracked row gained fields"
    );
    let mut other = json!({"quotas": {"daily": {"remainingPercentage": 50}}});
    attach_burn_rates("conn-y", &mut other);
    assert_eq!(other["quotas"]["daily"].as_object().unwrap().len(), 1);
}

// go: internal/handlers/dashboard/usage_burn_test.go::TestHandleGetConnectionUsage_ServesBurnRate
#[tokio::test]
async fn serves_burn_rate() {
    let _guard = burn_guard_async().await;
    let (_dir, state) = state();
    seed(
        &state,
        "conn-hb",
        "megaseek",
        "apikey",
        &json!({"apiKey": "k"}),
    );
    let reset = rfc(chrono::Duration::hours(12));
    // Go `quota.MinSampleAge = 0`.
    struct SampleAge;
    impl Drop for SampleAge {
        fn drop(&mut self) {
            busbar_chat::quota::set_min_sample_age(busbar_chat::quota::MIN_SAMPLE_AGE);
        }
    }
    busbar_chat::quota::set_min_sample_age(chrono::Duration::zero());
    let _age = SampleAge;
    let now = std::time::SystemTime::now();
    let names = quota_names();
    // The header-quota tap derives the rate from two captured readings (10pp apart).
    busbar_resilience::headerquota::update(
        "conn-hb",
        &quota_headers("400", &reset),
        &names,
        now - Duration::from_secs(2 * 3600),
    );
    busbar_resilience::headerquota::update("conn-hb", &quota_headers("500", &reset), &names, now);
    let (status, out) = read_usage(
        &state,
        &runtime(Endpoints::default(), Duration::ZERO),
        "conn-hb",
    )
    .await;
    assert_eq!(status, 200);
    let row = &out["quotas"]["daily"];
    assert!(
        row["burnFractionPerHour"]
            .as_f64()
            .is_some_and(|burn| burn > 0.0),
        "{out}"
    );
    assert_eq!(row["burnResetAt"], reset);
    busbar_resilience::headerquota::clear("conn-hb");
}

fn codex_endpoints(mock: &Mock) -> Endpoints {
    let mut endpoints = Endpoints::default();
    endpoints.codex.usage = format!("{}/usage", mock.url);
    endpoints.codex.subscription = format!("{}/subscription", mock.url);
    endpoints
}

async fn codex_mock(status: u16, plan: &str) -> Mock {
    let body = format!(
        r#"{{"plan_type":"{plan}","rate_limit":{{"primary_window":{{"used_percent":10,"reset_at":1712345678}}}}}}"#
    );
    serve(move |seen| {
        if seen.path == "/usage" {
            Reply::with_body(status, &body)
        } else {
            Reply::status(404)
        }
    })
    .await
}

fn seed_codex(state: &ApiState, psd: Value) {
    let mut psd = psd;
    psd["chatgptAccountId"] = json!("acct-1");
    seed(
        state,
        "codex-1",
        "codex",
        "oauth",
        &json!({"accessToken": "tok", "refreshToken": "rt", "providerSpecificData": psd}),
    );
}

fn stored_psd(state: &ApiState, id: &str) -> Value {
    stored(state, id)
        .get("providerSpecificData")
        .cloned()
        .expect("providerSpecificData")
}

async fn read_codex(state: &ApiState, mock: &Mock) {
    let (status, body) = read_usage(
        state,
        &runtime(codex_endpoints(mock), Duration::ZERO),
        "codex-1",
    )
    .await;
    assert_eq!(status, 200, "{body}");
}

// go: internal/handlers/dashboard/usage_codex_plan_sync_test.go::TestCodexUsageSyncsUpgradedPlanToConnection
#[tokio::test]
async fn codex_usage_syncs_upgraded_plan() {
    let (_dir, state) = state();
    seed_codex(&state, json!({"chatgptPlanType": "free"}));
    read_codex(&state, &codex_mock(200, "plus").await).await;
    let psd = stored_psd(&state, "codex-1");
    assert_eq!(psd["chatgptPlanType"], "plus");
    assert_eq!(psd["chatgptAccountId"], "acct-1");
    assert_eq!(stored(&state, "codex-1")["refreshToken"], "rt");
}

// go: internal/handlers/dashboard/usage_codex_plan_sync_test.go::TestCodexUsageLeavesUnchangedPlanAlone
#[tokio::test]
async fn codex_usage_leaves_unchanged_plan_alone() {
    let (_dir, state) = state();
    seed_codex(&state, json!({"chatgptPlanType": "plus"}));
    let before = updated_at(&state, "codex-1");
    read_codex(&state, &codex_mock(200, "plus").await).await;
    assert_eq!(stored_psd(&state, "codex-1")["chatgptPlanType"], "plus");
    assert_eq!(
        updated_at(&state, "codex-1"),
        before,
        "updatedAt moved on an unchanged plan"
    );
}

// go: internal/handlers/dashboard/usage_codex_plan_sync_test.go::TestCodexUsageKeepsStoredPlanOnFailedRead
#[tokio::test]
async fn codex_usage_keeps_stored_plan_on_failed_read() {
    let (_dir, state) = state();
    seed_codex(&state, json!({"chatgptPlanType": "free"}));
    let before = updated_at(&state, "codex-1");
    let mock = codex_mock(503, "free").await;
    let (status, body) = read_usage(
        &state,
        &runtime(codex_endpoints(&mock), Duration::ZERO),
        "codex-1",
    )
    .await;
    assert_eq!(status, 200);
    assert!(
        body.to_string().contains("temporarily unavailable"),
        "{body}"
    );
    assert_eq!(stored_psd(&state, "codex-1")["chatgptPlanType"], "free");
    assert_eq!(updated_at(&state, "codex-1"), before);
}

// go: internal/handlers/dashboard/usage_codex_plan_sync_test.go::TestCodexUsageWritesMissingPlanToConnection
#[tokio::test]
async fn codex_usage_writes_missing_plan() {
    let (_dir, state) = state();
    seed_codex(&state, json!({}));
    read_codex(&state, &codex_mock(200, "pro").await).await;
    assert_eq!(stored_psd(&state, "codex-1")["chatgptPlanType"], "pro");
}

// go: internal/handlers/dashboard/usage_codex_plan_sync_test.go::TestCodexPlanSyncLeavesOtherProvidersAlone
#[tokio::test]
async fn codex_plan_sync_leaves_other_providers_alone() {
    let (_dir, state) = state();
    seed_codex(&state, json!({"chatgptPlanType": "free"}));
    seed(
        &state,
        "other-1",
        "openai",
        "apikey",
        &json!({"apiKey": "sk-x", "providerSpecificData": {"chatgptPlanType": "free"}}),
    );
    read_codex(&state, &codex_mock(200, "pro").await).await;
    assert_eq!(stored_psd(&state, "codex-1")["chatgptPlanType"], "pro");
    assert_eq!(stored_psd(&state, "other-1")["chatgptPlanType"], "free");
}

// go: internal/handlers/dashboard/usage_codex_plan_sync_test.go::TestCodexUsageUnknownPlanKeepsStoredTier
#[tokio::test]
async fn codex_usage_unknown_plan_keeps_stored_tier() {
    for stored_plan in ["free", "plus"] {
        let (_dir, state) = state();
        seed_codex(&state, json!({"chatgptPlanType": stored_plan}));
        read_codex(&state, &codex_mock(200, "unknown").await).await;
        assert_eq!(
            stored_psd(&state, "codex-1")["chatgptPlanType"],
            stored_plan
        );
    }
}

// go: internal/handlers/dashboard/usage_codex_plan_sync_test.go::TestCodexUsageEmptyPlanKeepsStoredTier
#[tokio::test]
async fn codex_usage_empty_plan_keeps_stored_tier() {
    let (_dir, state) = state();
    seed_codex(&state, json!({"chatgptPlanType": "plus"}));
    read_codex(&state, &codex_mock(200, "").await).await;
    assert_eq!(stored_psd(&state, "codex-1")["chatgptPlanType"], "plus");
}

// go: internal/handlers/dashboard/usage_codex_plan_sync_test.go::TestCodexPlanSyncNeverTouchesNonCodexConnection
#[tokio::test]
async fn codex_plan_sync_never_touches_non_codex_connection() {
    let (_dir, state) = state();
    seed(
        &state,
        "claude-1",
        "claude",
        "apikey",
        &json!({"apiKey": "sk-ant", "providerSpecificData": {"chatgptPlanType": "free"}}),
    );
    let conn = state
        .repo
        .get_provider_connection_by_id("claude-1")
        .unwrap()
        .unwrap();
    let data = serde_json::from_str::<Value>(&conn.data).unwrap();
    quota_hooks::sync_codex_plan(&state, &conn, &data, "pro").await;
    assert_eq!(stored_psd(&state, "claude-1")["chatgptPlanType"], "free");
}

// The token can rotate while the usage call is waiting on the provider.
#[tokio::test]
async fn codex_plan_sync_keeps_a_token_rotated_during_the_read() {
    let (_dir, state) = state();
    seed(&state, "codex-plan", "codex", "oauth", &json!({"refreshToken": "old"}));
    let conn = state
        .repo
        .get_provider_connection_by_id("codex-plan")
        .unwrap()
        .unwrap();
    let data = serde_json::from_str::<Value>(&conn.data).unwrap();
    let rotated = json!({"refreshToken": "new"});
    state
        .repo
        .update_connection_data("codex-plan", rotated.as_object().unwrap())
        .unwrap();
    quota_hooks::sync_codex_plan(&state, &conn, &data, "pro").await;
    let row = state.repo.get_provider_connection_by_id("codex-plan").unwrap().unwrap();
    assert_eq!(serde_json::from_str::<Value>(&row.data).unwrap()["refreshToken"], "new");
    assert_eq!(stored_psd(&state, "codex-plan")["chatgptPlanType"], "pro");
}

// go: internal/handlers/dashboard/usage_claude_recovery_test.go::TestClaudeUsageRecoveryReleasesOnlyResetWindows
#[tokio::test]
async fn claude_usage_recovery_releases_only_reset_windows() {
    const OPUS: &str = "claude-opus-5-5";
    const SONNET: &str = "claude-sonnet-5-5";
    for (name, usage, want_opus, want_sonnet, want_parked) in [
        (
            "windows reset upstream",
            r#"{"five_hour":{"utilization":10},"seven_day":{"utilization":15}}"#,
            false,
            false,
            false,
        ),
        (
            "session window still spent",
            r#"{"five_hour":{"utilization":100},"seven_day":{"utilization":15}}"#,
            true,
            true,
            true,
        ),
        (
            "opus window still spent",
            r#"{"five_hour":{"utilization":10},"seven_day":{"utilization":15},"seven_day_opus":{"utilization":100}}"#,
            true,
            false,
            false,
        ),
        (
            "payload carries no windows",
            r#"{"message":"nope"}"#,
            true,
            true,
            true,
        ),
    ] {
        let (_dir, state) = state();
        let future = rfc(chrono::Duration::hours(48));
        seed(
            &state,
            "claude-recovery-1",
            "claude",
            "oauth",
            &json!({
                // A distinct token per case: the usage reader caches by token (Go resets claudeUsageState).
                "accessToken": format!("tok-recovery-{name}"), "status": "error", "errorCode": 429,
                "lastError": {"status": 429, "message": "rate limit"}, "rateLimitedUntil": future,
                format!("modelLock_{OPUS}"): future, format!("modelLock_{SONNET}"): future,
            }),
        );
        let mock = serve(move |seen| {
            if seen.path == "/api/oauth/profile" {
                Reply::json(r#"{"organization":{"organization_type":"claude_pro"}}"#)
            } else {
                Reply::json(usage)
            }
        })
        .await;
        let mut endpoints = Endpoints::default();
        endpoints.claude.usage = format!("{}/api/oauth/usage", mock.url);
        endpoints.claude.profile = format!("{}/api/oauth/profile", mock.url);
        let (status, _) = read_usage(
            &state,
            &runtime(endpoints, Duration::ZERO),
            "claude-recovery-1",
        )
        .await;
        assert_eq!(status, 200, "{name}");
        assert_eq!(
            model_locked(&state, "claude-recovery-1", OPUS),
            want_opus,
            "{name} opus"
        );
        assert_eq!(
            model_locked(&state, "claude-recovery-1", SONNET),
            want_sonnet,
            "{name} sonnet"
        );
        assert_eq!(
            cooling(&state, "claude-recovery-1"),
            want_parked,
            "{name} cooldown"
        );
    }
}

fn ollama_mock(
    counter: Option<std::sync::Arc<Mutex<Vec<Instant>>>>,
) -> impl std::future::Future<Output = Mock> {
    serve(move |seen| match seen.path.as_str() {
        "/api/usage" => {
            if let Some(hits) = &counter {
                hits.lock().unwrap().push(Instant::now());
            }
            Reply::json(r#"{"limits":{"session":{"usage":0.1},"weekly":{"usage":0.2}}}"#)
        }
        "/api/me" => Reply::json(r#"{"Plan":"pro"}"#),
        _ => Reply::status(404),
    })
}

/// The reads must have been paced, not fired as one burst: the mean gap sits
/// between the unpaced (~ms) and paced (~gap) outcomes.
fn assert_spaced(hits: &[Instant], gap: Duration) {
    if hits.len() < 2 {
        return;
    }
    let mut sorted = hits.to_vec();
    sorted.sort();
    let mean = (*sorted.last().unwrap() - sorted[0]) / (sorted.len() as u32 - 1);
    assert!(
        mean >= gap / 2,
        "{} reads averaged {mean:?} apart, want at least {:?}",
        sorted.len(),
        gap / 2
    );
}

// go: internal/handlers/dashboard/usage_throttle_test.go::TestHandleGetConnectionUsage_SpacesBurstAcrossConnections
#[tokio::test]
async fn spaces_burst_across_connections() {
    let (_dir, state) = state();
    let hits = std::sync::Arc::new(Mutex::new(Vec::new()));
    let mock = ollama_mock(Some(hits.clone())).await;
    let endpoints = Endpoints {
        ollama: crate::usage::live::ollama_urls(&mock.url),
        ..Endpoints::default()
    };
    let rt = std::sync::Arc::new(runtime(endpoints, GAP));
    let ids: Vec<String> = (0..4).map(|i| format!("ollama-{i}")).collect();
    for (i, id) in ids.iter().enumerate() {
        seed(
            &state,
            id,
            "ollama",
            "api_key",
            &json!({"apiKey": format!("key-{i}")}),
        );
    }
    // One parallel fan-out, exactly what the quota tracker does on auto-refresh.
    let tasks: Vec<_> = ids
        .iter()
        .map(|id| {
            let (state, rt, id) = (state.clone(), rt.clone(), id.clone());
            tokio::spawn(async move { read_usage(&state, &rt, &id).await.0 })
        })
        .collect();
    for task in tasks {
        assert_eq!(task.await.unwrap(), 200);
    }
    let hits = hits.lock().unwrap().clone();
    assert!(
        hits.len() >= ids.len(),
        "provider saw {} reads for {} connections",
        hits.len(),
        ids.len()
    );
    assert_spaced(&hits, GAP);
}

// go: internal/handlers/dashboard/usage_throttle_test.go::TestHandleGetConnectionUsage_SpacesAntigravityBurst
#[tokio::test]
async fn spaces_antigravity_burst() {
    let (_dir, state) = state();
    let marks = std::sync::Arc::new(Mutex::new(Vec::<(String, Instant)>::new()));
    let log = marks.clone();
    let mock = serve(move |seen| {
        log.lock()
            .unwrap()
            .push((seen.path.clone(), Instant::now()));
        match seen.path.as_str() {
            "/v1internal:loadCodeAssist" => {
                Reply::json(r#"{"cloudaicompanionProject":"proj","currentTier":{"name":"Free"}}"#)
            }
            "/v1internal:fetchAvailableModels" => Reply::json(
                r#"{"models":{"gemini-3.8-flash-high":{"quotaInfo":{"remainingFraction":0.5}}}}"#,
            ),
            _ => Reply::status(404),
        }
    })
    .await;
    let mut endpoints = Endpoints::default();
    endpoints.antigravity.dashboard = mock.url.clone();
    endpoints.antigravity.daily = mock.url.clone();
    let rt = std::sync::Arc::new(runtime(endpoints, GAP));
    let ids: Vec<String> = (0..4).map(|i| format!("ag-{i}")).collect();
    for (i, id) in ids.iter().enumerate() {
        seed(
            &state,
            id,
            "antigravity",
            "oauth",
            &json!({"accessToken": format!("tok-{i}"), "projectId": format!("proj-{i}")}),
        );
    }
    let tasks: Vec<_> = ids
        .iter()
        .map(|id| {
            let (state, rt, id) = (state.clone(), rt.clone(), id.clone());
            tokio::spawn(async move { read_usage(&state, &rt, &id).await.0 })
        })
        .collect();
    for task in tasks {
        assert_eq!(task.await.unwrap(), 200);
    }
    // One account's two RPCs stay back to back; the same call for the next
    // account on the same egress IP is what has to be spaced.
    for label in [
        "/v1internal:loadCodeAssist",
        "/v1internal:fetchAvailableModels",
    ] {
        let hits: Vec<Instant> = marks
            .lock()
            .unwrap()
            .iter()
            .filter(|(path, _)| path == label)
            .map(|(_, at)| *at)
            .collect();
        assert_eq!(hits.len(), ids.len(), "{label}");
        assert_spaced(&hits, GAP);
    }
}

// go: internal/handlers/dashboard/usage_throttle_test.go::TestHandleGetConnectionUsage_QueuedClientGoneFetchesNothing
#[tokio::test]
async fn queued_client_gone_fetches_nothing() {
    let (_dir, state) = state();
    let mock = serve(|_| Reply::json("{}")).await;
    let mut endpoints = Endpoints::default();
    endpoints.antigravity.dashboard = mock.url.clone();
    endpoints.antigravity.daily = mock.url.clone();
    let rt = std::sync::Arc::new(runtime(endpoints, Duration::from_secs(30)));
    seed(
        &state,
        "ag-cancel",
        "antigravity",
        "oauth",
        &json!({"accessToken": "tok", "projectId": "proj"}),
    );
    // Occupy the gate so the next request has to queue behind it.
    rt.gate.acquire(None).await.expect("occupy gate");
    let task = {
        let (state, rt) = (state.clone(), rt.clone());
        tokio::spawn(async move { read_usage(&state, &rt, "ag-cancel").await })
    };
    tokio::time::sleep(GAP / 4).await;
    // The client going away drops the request future.
    task.abort();
    let _ = task.await;
    assert!(
        mock.calls().is_empty(),
        "provider was called for a request the client abandoned"
    );
}

fn antigravity_mock(body: &'static str) -> impl std::future::Future<Output = Mock> {
    serve(move |seen| match seen.path.as_str() {
        "/v1internal:loadCodeAssist" => Reply::with_body(200, body),
        "/v1internal:fetchAvailableModels" => Reply::json(
            r#"{"models":{"gemini-3.8-flash-high":{"displayName":"Gemini 3.8 Flash","quotaInfo":{"remainingFraction":0.5,"resetTime":"2026-12-02T00:00:00Z"}}}}"#,
        ),
        _ => Reply::status(404),
    })
}

fn antigravity_endpoints(mock: &Mock) -> Endpoints {
    let mut endpoints = Endpoints::default();
    endpoints.antigravity.dashboard = mock.url.clone();
    endpoints.antigravity.daily = mock.url.clone();
    endpoints
}

// go: internal/handlers/dashboard/usage_antigravity_plan_test.go::TestHandleGetConnectionUsage_AntigravityPlanLabels
#[tokio::test]
async fn antigravity_plan_labels() {
    for (body, plan, ambiguous) in [
        (
            r#"{"cloudaicompanionProject":"proj","currentTier":{"id":"free-tier","name":"Antigravity"},"paidTier":{"id":"g1-pro-tier","name":"Antigravity"}}"#,
            "Pro",
            false,
        ),
        (
            r#"{"cloudaicompanionProject":"proj","currentTier":{"id":"free-tier","name":"Antigravity"}}"#,
            "Free/Plus",
            true,
        ),
    ] {
        let (_dir, state) = state();
        let mock = antigravity_mock(body).await;
        seed(
            &state,
            "ag-plan",
            "antigravity",
            "oauth",
            &json!({"accessToken": "tok", "refreshToken": "refresh", "projectId": "proj"}),
        );
        let (status, out) = read_usage(
            &state,
            &runtime(antigravity_endpoints(&mock), Duration::ZERO),
            "ag-plan",
        )
        .await;
        assert_eq!(status, 200, "{out}");
        assert_eq!(out["plan"], plan);
        assert_eq!(
            out["planAmbiguous"].as_bool().unwrap_or(false),
            ambiguous,
            "{out}"
        );
    }
}

// go: internal/handlers/dashboard/usage_antigravity_hydrogen_test.go::TestHandleGetConnectionUsage_AGYACPShowsHydrogen
#[tokio::test]
async fn agy_acp_shows_hydrogen() {
    let (_dir, state) = state();
    let mock = crate::usage::live::antigravity_test_server().await;
    seed(
        &state,
        "agcpy-hydrogen",
        "agy-acp",
        "oauth",
        &json!({"accessToken": "tok", "refreshToken": "refresh", "projectId": "proj"}),
    );
    let (status, out) = read_usage(
        &state,
        &runtime(antigravity_endpoints(&mock), Duration::ZERO),
        "agcpy-hydrogen",
    )
    .await;
    assert_eq!(status, 200, "{out}");
    for model in [
        "gemini-4-hydrogen-xhigh",
        "gemini-4-hydrogen-high",
        "gemini-4-hydrogen-medium",
        "gemini-4-hydrogen-low",
    ] {
        assert!(has_quota_row(&out, model), "missing {model}: {out}");
    }
}

// go: internal/handlers/dashboard/usage_antigravity_hydrogen_test.go::TestAntigravityUsageToken_AGYACPSourceReference
#[tokio::test]
async fn agy_acp_source_reference() {
    let (_dir, state) = state();
    seed(
        &state,
        "ag-source",
        "antigravity",
        "oauth",
        &json!({"accessToken": "source-tok", "refreshToken": "refresh", "projectId": "source-proj"}),
    );
    let (token, project) = antigravity_usage_token(
        &state,
        "agy-acp",
        &json!({"providerSpecificData": {"sourceConnection": "ag-source"}}),
    )
    .await;
    assert_eq!(
        (token.as_str(), project.as_str()),
        ("source-tok", "source-proj")
    );
}

#[tokio::test]
async fn unknown_connection_and_turned_off_connection_are_refused() {
    let (_dir, state) = state();
    let rt = runtime(Endpoints::default(), Duration::ZERO);
    let (status, _) = body_json(usage_response(&state, &rt, "missing").await).await;
    assert_eq!(status, 404);
    seed(&state, "off", "deepseek", "apikey", &json!({"apiKey": "k"}));
    state.repo.set_connection_active("off", false).unwrap();
    let (status, body) = body_json(usage_response(&state, &rt, "off").await).await;
    assert_eq!(status, 400);
    assert_eq!(body["error"], "Connection is turned off.");
}

#[tokio::test]
async fn unhandled_provider_falls_back_to_locks() {
    let (_dir, state) = state();
    let reset = rfc(chrono::Duration::hours(1));
    seed(
        &state,
        "locked",
        "openai",
        "apikey",
        &json!({"rateLimitedUntil": reset, "modelLock_gpt-4o": reset}),
    );
    let rt = runtime(Endpoints::default(), Duration::ZERO);
    let (status, body) = body_json(usage_response(&state, &rt, "locked").await).await;
    assert_eq!(status, 200);
    assert_eq!(body["plan"], "openai");
    assert_eq!(body["quotas"]["default"]["resetAt"], json!(reset));
    assert_eq!(body["quotas"]["gpt-4o"]["displayName"], "gpt-4o");
    assert!(body.get("connectionId").is_none());
}
