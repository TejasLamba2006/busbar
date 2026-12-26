use super::*;
use crate::usage::live::testutil::{Reply, client, serve};

fn f(value: &serde_json::Value) -> Option<f64> {
    value.as_f64()
}

// go: internal/handlers/dashboard/usage_providers_test.go::TestParseGroqDurationMs
#[test]
fn parse_groq_duration_ms_cases() {
    let ms = parse_groq_duration_ms("2m59.56s").unwrap();
    assert!((179_000..=180_000).contains(&ms), "{ms}");
    assert!(parse_groq_duration_ms("").is_none());
    assert!(parse_groq_duration_ms("tomorrow").is_none());
}

async fn command_code(
    credits: &'static str,
    subscriptions: &'static str,
    whoami: &'static str,
) -> crate::usage::live::testutil::Mock {
    serve(move |seen| match seen.path.as_str() {
        "/alpha/whoami" => Reply::with_body(200, whoami),
        "/alpha/billing/credits" => Reply::with_body(200, credits),
        "/alpha/billing/subscriptions" => Reply::with_body(200, subscriptions),
        _ => Reply::status(404),
    })
    .await
}

// go: internal/handlers/dashboard/usage_commandcode_test.go::TestFetchCommandCodeUsage_BarePlanIDResolves
#[tokio::test]
async fn bare_plan_id_resolves() {
    let mock = command_code(
        r#"{"credits":{"monthlyCredits":7,"purchasedCredits":0,"freeCredits":0},"windowLimits":{"fiveHour":{"used":2,"cap":10}}}"#,
        r#"{"data":{"planId":"go","currentPeriodEnd":"2026-11-01T00:00:00Z"}}"#,
        r#"{"org":{"id":"org-1"}}"#,
    )
    .await;
    let res = fetch_command_code_usage(&client(), &mock.url, "k").await;
    assert_eq!(res.plan, "Go");
    let credits = &res.quotas["Credits"];
    assert_eq!(f(&credits["total"]), Some(10.0));
    assert_eq!(credits["name"], "Monthly");
    assert_eq!(
        (f(&credits["percentage"]), f(&credits["colorPercentage"])),
        (Some(30.0), Some(70.0))
    );
    let session = &res.quotas["Session (5h)"];
    assert_eq!(session["name"], "5-hour limit");
    assert_eq!(
        (f(&session["percentage"]), f(&session["colorPercentage"])),
        (Some(20.0), Some(80.0))
    );
    assert!(session["emptyMessage"].is_null());
    assert_eq!(
        mock.calls_to("/alpha/billing/credits")[0].query,
        "orgId=org-1"
    );
}

// go: internal/handlers/dashboard/usage_commandcode_test.go::TestFetchCommandCodeUsage_V1PlanIDAndIdleWindow
#[tokio::test]
async fn v1_plan_id_and_idle_window() {
    let mock = command_code(
        r#"{"credits":{"monthlyCredits":10,"purchasedCredits":0,"freeCredits":0},"windowLimits":{"weekly":{"used":0,"cap":10}}}"#,
        r#"{"data":{"planId":"individual-go-v1"}}"#,
        "{}",
    )
    .await;
    let res = fetch_command_code_usage(&client(), &mock.url, "k").await;
    assert_eq!(res.plan, "Go");
    let weekly = &res.quotas["Weekly"];
    assert_eq!(weekly["name"], "Weekly limit");
    assert_eq!(weekly["emptyMessage"], "No usage in this window");
}

#[test]
fn free_tier_regex_matches_unpaid_tiers_only() {
    for tier in ["free", "FREE", "None", "null"] {
        assert!(FREE_TIER_RE.is_match(tier), "{tier}");
    }
    assert!(!FREE_TIER_RE.is_match("pro"));
}

#[tokio::test]
async fn groq_reports_header_windows() {
    let mock = serve(|_| {
        Reply::with_body(200, "{}")
            .header("x-ratelimit-limit-requests", "100")
            .header("x-ratelimit-remaining-requests", "40")
            .header("x-ratelimit-reset-requests", "2m")
    })
    .await;
    let res = fetch_groq_usage(&client(), &mock.url, "k").await;
    assert_eq!(res.plan, "Groq");
    assert_eq!(
        f(&res.quotas["Requests"]["remainingPercentage"]),
        Some(40.0)
    );
    assert!(!res.quotas.contains_key("Tokens"));
}
