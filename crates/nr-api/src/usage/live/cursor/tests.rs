use super::*;
use crate::usage::live::testutil::{Mock, Reply, client, serve};

fn urls(mock: &Mock) -> Urls {
    Urls {
        period: format!("{}/GetCurrentPeriodUsage", mock.url),
        plan_info: format!("{}/GetPlanInfo", mock.url),
        auth_usage: format!("{}/auth/usage", mock.url),
    }
}

fn psd(value: Value) -> Obj {
    value.as_object().cloned().unwrap()
}

fn num(row: &Value, key: &str) -> f64 {
    row[key].as_f64().unwrap_or(f64::NAN)
}

// go: internal/handlers/dashboard/usage_cursor_test.go::TestCursorChecksum
#[test]
fn checksum_pinned_against_upstream() {
    for (minutes, machine, want) in [
        (1_796_000_000, "machine-1", "pabPxhMYmachine-1"),
        (1_796_000_000, "abc123", "pabPxhMYabc123"),
        (0, "x", "paaoq6-0x"),
        (1, "y", "paaoq6-zy"),
        (1_757_123_456, "ZZ9-pl", "pabQbgGGZZ9-pl"),
    ] {
        assert_eq!(checksum_at(minutes, machine), want, "{minutes} {machine}");
    }
}

// go: internal/handlers/dashboard/usage_cursor_test.go::TestCursorCleanToken
#[test]
fn clean_token_strips_the_stored_prefix() {
    assert_eq!(clean_token("workos::cursor-token"), "cursor-token");
    assert_eq!(clean_token("cursor-token"), "cursor-token");
}

fn header(headers: &[(&'static str, String)], name: &str) -> String {
    headers
        .iter()
        .find(|(key, _)| *key == name)
        .map(|(_, value)| value.clone())
        .unwrap_or_default()
}

// go: internal/handlers/dashboard/usage_cursor_test.go::TestCursorUsageHeaders
#[test]
fn usage_headers_deterministic_half() {
    let headers = usage_headers("workos::tok-123", "machine-1");
    assert_eq!(header(&headers, "authorization"), "Bearer tok-123");
    assert_eq!(header(&headers, "x-cursor-client-version"), "3.12.17");
    assert_eq!(header(&headers, "x-cursor-client-type"), "ide");
    assert_eq!(header(&headers, "x-ghost-mode"), "true");
    assert!(!header(&headers, "x-cursor-checksum").is_empty());
    // No machine id stored: the IDE's sha256 derivation is the fallback.
    let derived = usage_headers("tok-123", "");
    let want_key = hashed_64_hex("tok-123", "machineId");
    let derived_checksum = header(&derived, "x-cursor-checksum");
    assert!(derived_checksum.ends_with(&want_key), "{derived_checksum}");
    assert_eq!(
        header(&derived, "x-session-id"),
        header(&headers, "x-session-id"),
        "session id is the deterministic uuidv5"
    );
    assert_eq!(
        header(&headers, "x-client-key"),
        hashed_64_hex("tok-123", "")
    );
    let json_headers = connect_json_headers("tok-123", "machine-1");
    assert_eq!(header(&json_headers, "content-type"), "application/json");
    assert_eq!(header(&json_headers, "accept"), "application/json");
}

#[test]
fn session_id_is_a_v5_uuid() {
    let id = uuid_v5_dns("example.com");
    assert_eq!(
        id, "cfbff0d1-9375-5685-968c-48ce8b15ae17",
        "RFC 4122 reference value for DNS/example.com"
    );
}

fn cursor_mock(
    period: &'static str,
    plan: Option<&'static str>,
    auth: Option<&'static str>,
) -> impl std::future::Future<Output = Mock> {
    serve(move |seen| match seen.path.as_str() {
        "/GetCurrentPeriodUsage" => Reply::with_body(200, period),
        "/GetPlanInfo" => {
            plan.map_or_else(|| Reply::status(500), |body| Reply::with_body(200, body))
        }
        "/auth/usage" => {
            auth.map_or_else(|| Reply::status(404), |body| Reply::with_body(200, body))
        }
        _ => Reply::status(404),
    })
}

// go: internal/handlers/dashboard/usage_cursor_test.go::TestFetchCursorUsage_PlanSpendQuotas
#[tokio::test]
async fn plan_spend_quotas() {
    let mock = cursor_mock(
        r#"{"planUsage":{"limit":2000,"includedSpend":1200,"remaining":800,"totalPercentUsed":65,"autoPercentUsed":40,"apiPercentUsed":25},
            "spendLimitUsage":{"individualLimit":5000,"individualUsed":1200,"individualRemaining":3800},
            "billingCycleEnd":"2026-12-31T00:00:00Z","displayMessage":"ignored when rows exist"}"#,
        Some(r#"{"planInfo":{"planName":"Pro+"}}"#),
        None,
    )
    .await;
    let res = fetch_cursor_usage(
        &client(),
        &urls(&mock),
        "workos::tok-123",
        &psd(json!({"machineId": "machine-1"})),
    )
    .await;
    assert_eq!(res.message, "", "{:?}", res.quotas);
    assert_eq!(res.plan, "Cursor Pro+");
    let period = &mock.calls_to("/GetCurrentPeriodUsage")[0];
    assert_eq!(period.header("authorization"), "Bearer tok-123");
    assert_eq!(period.header("content-type"), "application/json");
    let plan = &res.quotas["Plan (USD)"];
    assert_eq!((num(plan, "used"), num(plan, "total")), (12.0, 20.0));
    assert_eq!(num(plan, "remainingPercentage"), 35.0);
    let auto = &res.quotas["Auto models (%)"];
    assert_eq!(
        (num(auto, "used"), num(auto, "remainingPercentage")),
        (40.0, 60.0)
    );
    let demand = &res.quotas["On-demand (USD)"];
    assert_eq!((num(demand, "used"), num(demand, "total")), (12.0, 50.0));
}

// go: internal/handlers/dashboard/usage_cursor_test.go::TestFetchCursorUsage_IncludedUsagePercent
#[tokio::test]
async fn included_usage_percent() {
    let mock = cursor_mock(
        r#"{"planUsage":{"totalPercentUsed":72},"billingCycleEnd":"2026-12-31T00:00:00Z"}"#,
        Some(r#"{"planInfo":{"planName":"Ultra"}}"#),
        None,
    )
    .await;
    let res = fetch_cursor_usage(&client(), &urls(&mock), "tok", &Obj::new()).await;
    let row = &res.quotas["Included usage"];
    assert_eq!(
        (num(row, "used"), num(row, "remainingPercentage")),
        (72.0, 28.0)
    );
    assert_eq!(res.plan, "Cursor Ultra");
}

// go: internal/handlers/dashboard/usage_cursor_test.go::TestFetchCursorUsage_TeamOnDemand
#[tokio::test]
async fn team_on_demand() {
    let mock = cursor_mock(
        r#"{"spendLimitUsage":{"pooledLimit":10000,"pooledUsed":3000},"billingCycleEnd":"2026-12-31T00:00:00Z"}"#,
        None,
        None,
    )
    .await;
    let res = fetch_cursor_usage(&client(), &urls(&mock), "tok", &Obj::new()).await;
    assert!(
        res.quotas.contains_key("Team on-demand (USD)"),
        "{:?}",
        res.quotas
    );
    assert!(!res.quotas.contains_key("On-demand (USD)"));
    assert_eq!(res.plan, "Cursor", "the label read fails open");
}

// go: internal/handlers/dashboard/usage_cursor_test.go::TestFetchCursorUsage_AuthUsageFallback
#[tokio::test]
async fn auth_usage_fallback() {
    let mock = cursor_mock(
        r#"{"displayMessage":"No data for this plan"}"#,
        None,
        Some(r#"{"startOfMonth":"2026-12-01T00:00:00Z","premium":{"maxRequestUsage":500,"numRequests":200},"free":{"maxRequestUsage":100,"numRequests":90}}"#),
    )
    .await;
    let res = fetch_cursor_usage(&client(), &urls(&mock), "tok", &Obj::new()).await;
    assert_eq!(res.message, "");
    assert_eq!(
        mock.calls_to("/auth/usage")[0].header("authorization"),
        "Bearer tok"
    );
    let premium = &res.quotas["premium requests"];
    assert_eq!(
        (num(premium, "used"), num(premium, "total")),
        (200.0, 500.0)
    );
    assert_eq!(
        num(&res.quotas["free requests"], "remainingPercentage"),
        10.0
    );
}

// go: internal/handlers/dashboard/usage_cursor_test.go::TestFetchCursorUsage_NoQuotaData
#[tokio::test]
async fn no_quota_data() {
    let legacy = cursor_mock(
        r#"{"displayMessage":"You are on a legacy plan."}"#,
        None,
        Some(r#"{"startOfMonth":"2026-12-01T00:00:00Z"}"#),
    )
    .await;
    let res = fetch_cursor_usage(&client(), &urls(&legacy), "tok", &Obj::new()).await;
    assert_eq!(res.message, "You are on a legacy plan.");
    assert!(res.quotas.is_empty());
    let empty = cursor_mock("{}", None, Some("{}")).await;
    let res = fetch_cursor_usage(&client(), &urls(&empty), "tok", &Obj::new()).await;
    assert_eq!(
        res.message,
        "Cursor connected. No quota data returned for this plan."
    );
}

// go: internal/handlers/dashboard/usage_cursor_test.go::TestFetchCursorUsage_AuthFailures
#[tokio::test]
async fn auth_failures() {
    for status in [401u16, 403] {
        let mock = serve(move |_| Reply::status(status)).await;
        let res = fetch_cursor_usage(&client(), &urls(&mock), "tok", &Obj::new()).await;
        assert_eq!(
            res.message, "Cursor authentication failed. Reconnect the Cursor provider.",
            "{status}"
        );
    }
}

// go: internal/handlers/dashboard/usage_cursor_test.go::TestFetchCursorUsage_MissingToken
#[tokio::test]
async fn missing_token() {
    let res = fetch_cursor_usage(&client(), &Urls::default(), "", &Obj::new()).await;
    assert_eq!(res.plan, "Cursor");
    assert_eq!(
        res.message,
        "Cursor access token not available. Reconnect Cursor to view quota."
    );
}

// go: internal/handlers/dashboard/usage_cursor_test.go::TestFetchCursorUsage_IntegerTypedCounts
#[tokio::test]
async fn integer_typed_counts() {
    let mock = cursor_mock(
        r#"{"planUsage":{"limit":2000,"includedSpend":1200,"totalPercentUsed":65},"spendLimitUsage":{"individualLimit":5000,"individualUsed":1200,"individualRemaining":3800}}"#,
        Some("{}"),
        None,
    )
    .await;
    let res = fetch_cursor_usage(&client(), &urls(&mock), "tok", &Obj::new()).await;
    let plan = &res.quotas["Plan (USD)"];
    assert_eq!((num(plan, "used"), num(plan, "total")), (12.0, 20.0));
    let demand = &res.quotas["On-demand (USD)"];
    assert_eq!((num(demand, "total"), num(demand, "used")), (50.0, 12.0));
}

// go: internal/handlers/dashboard/usage_cursor_test.go::TestFetchCursorUsage_BillingCycleResetAt
#[tokio::test]
async fn billing_cycle_reset_at() {
    let mock = cursor_mock(
        r#"{"planUsage":{"limit":100,"includedSpend":10},"billingCycleEnd":"2026-12-31T00:00:00Z"}"#,
        Some("{}"),
        None,
    )
    .await;
    let res = fetch_cursor_usage(&client(), &urls(&mock), "tok", &Obj::new()).await;
    assert_eq!(
        res.quotas["Plan (USD)"]["resetAt"],
        usage_reset_time(Some(&json!("2026-12-31T00:00:00Z")))
    );
}
