use chrono::DateTime;

use super::*;
use crate::usage::live::testutil::{Mock, Reply, client, serve};

fn urls(mock: &Mock) -> OllamaUrls {
    OllamaUrls {
        usage: format!("{}/api/usage", mock.url),
        me: format!("{}/api/me", mock.url),
        balance: format!("{}/api/balance", mock.url),
    }
}

async fn endpoints(usage: &'static str, me: &'static str) -> (Mock, OllamaUrls) {
    let mock = serve(move |seen| match seen.path.as_str() {
        "/api/usage" => Reply::with_body(200, usage),
        "/api/me" => Reply::with_body(200, me),
        _ => Reply::status(404),
    })
    .await;
    let urls = urls(&mock);
    (mock, urls)
}

fn f(value: &Value) -> f64 {
    value.as_f64().unwrap_or(f64::NAN)
}

// go: internal/handlers/dashboard/usage_ollama_qoder_test.go::TestNextMonthlyResetFromSignup
#[test]
fn next_monthly_reset_from_signup_cases() {
    let cases = [
        (
            "2025-08-14T15:08:01.464687Z",
            "2026-09-27T13:52:00Z",
            "2026-10-14T15:08:01Z",
        ),
        (
            "2025-08-14T15:08:01Z",
            "2025-08-20T00:00:00Z",
            "2025-09-14T15:08:01Z",
        ),
        (
            "2025-01-31T10:00:00Z",
            "2025-01-31T11:00:00Z",
            "2025-02-28T10:00:00Z",
        ),
        (
            "2024-01-31T10:00:00Z",
            "2024-01-31T11:00:00Z",
            "2024-02-29T10:00:00Z",
        ),
        (
            "2025-12-10T00:00:00Z",
            "2025-12-20T00:00:00Z",
            "2026-01-10T00:00:00Z",
        ),
        ("not-a-date", "2026-09-27T00:00:00Z", ""),
    ];
    for (created, now, want) in cases {
        let now = DateTime::parse_from_rfc3339(now)
            .unwrap()
            .with_timezone(&Utc);
        assert_eq!(
            next_monthly_reset_from_signup(created, now),
            want,
            "{created}"
        );
    }
}

// go: internal/handlers/dashboard/usage_ollama_qoder_test.go::TestOllamaRatioQuota
#[test]
fn ratio_quota_cases() {
    let cases = [
        (0.0, 0.0, 100.0, ""),
        (0.25, 25.0, 75.0, ""),
        (0.5, 50.0, 50.0, ""),
        (1.4, 100.0, 0.0, ""),
        (-0.2, 0.0, 100.0, ""),
        (0.25, 25.0, 75.0, "2026-10-14T15:08:01Z"),
    ];
    for (ratio, used, pct, reset) in cases {
        let q = ratio_quota(ratio, reset);
        assert_eq!(f(&q["used"]), used);
        assert_eq!(f(&q["total"]), 100.0);
        assert_eq!(f(&q["remainingPercentage"]), pct);
        if reset.is_empty() {
            assert!(q["resetAt"].is_null());
        } else {
            assert_eq!(q["resetAt"], reset);
        }
    }
}

// go: internal/handlers/dashboard/usage_ollama_qoder_test.go::TestOllamaLimitWindows_CoverUpstreamWindows
#[test]
fn limit_windows_cover_upstream_windows() {
    let keys: Vec<&str> = LIMIT_WINDOWS.iter().map(|(key, _)| *key).collect();
    for want in ["session", "weekly", "monthly"] {
        assert!(keys.contains(&want), "window {want} missing");
    }
    assert_eq!(keys.len(), 3);
}

// go: internal/handlers/dashboard/usage_ollama_qoder_test.go::TestFetchOllamaUsage_ReportsMonthlyForFreePlan
#[tokio::test]
async fn reports_monthly_for_free_plan() {
    let (_mock, urls) = endpoints(
        r#"{"limits":{"monthly":{"usage":0.25,"models":[]}},"activity":{"cost":"0.1"}}"#,
        r#"{"Plan":"free","CreatedAt":"2025-08-14T15:08:01.464687Z"}"#,
    )
    .await;
    let res = fetch_ollama_usage(&client(), &urls, "ollama-key").await;
    assert_eq!(res.message, "");
    let row = &res.quotas["Monthly"];
    assert_eq!(f(&row["used"]), 25.0);
    assert!(!res.quotas.contains_key("Session (5h)"));
    let reset = row["resetAt"].as_str().expect("derived monthly reset");
    assert!(DateTime::parse_from_rfc3339(reset).is_ok(), "{reset}");
}

// go: internal/handlers/dashboard/usage_ollama_qoder_test.go::TestFetchOllamaUsage_PaidPlanHasSessionAndWeekly
#[tokio::test]
async fn paid_plan_has_session_and_weekly() {
    let (_mock, urls) = endpoints(
        r#"{"limits":{"session":{"usage":0.1},"weekly":{"usage":0.2},"monthly":{"usage":0.3}}}"#,
        r#"{"Plan":"pro","CreatedAt":"2025-01-01T00:00:00Z"}"#,
    )
    .await;
    let res = fetch_ollama_usage(&client(), &urls, "ollama-key").await;
    for label in ["Session (5h)", "Weekly (7d)", "Monthly"] {
        assert!(res.quotas.contains_key(label), "{label}");
    }
    assert!(res.quotas["Monthly"]["resetAt"].is_null());
}

// go: internal/handlers/dashboard/usage_ollama_qoder_test.go::TestFetchOllamaUsage_NoWindowsStillReportsMessage
#[tokio::test]
async fn no_windows_still_reports_message() {
    let (_mock, urls) = endpoints(r#"{"limits":{}}"#, r#"{"Plan":"free"}"#).await;
    let res = fetch_ollama_usage(&client(), &urls, "ollama-key").await;
    assert!(!res.message.is_empty());
    assert!(res.quotas.is_empty());
}

// go: internal/handlers/dashboard/usage_ollama_balance_test.go::TestFetchOllamaUsage_BalanceFallback
#[tokio::test]
async fn balance_fallback() {
    let mock = serve(|seen| match seen.path.as_str() {
        "/api/usage" => Reply::with_body(200, r#"{"activity":{}}"#),
        "/api/me" => Reply::with_body(200, r#"{"Plan":"pro","CreatedAt":"2026-01-01T00:00:00Z"}"#),
        "/api/balance" => Reply::with_body(
            200,
            r#"{"included":{"session":{"remaining_percent":85.5,"resets_at":"2026-10-19T18:00:00Z"},
                "weekly":{"remaining_percent":92,"resets_at":"2026-10-25T00:00:00Z"}}}"#,
        ),
        _ => Reply::status(404),
    })
    .await;
    let res = fetch_ollama_usage(&client(), &urls(&mock), "k").await;
    assert_eq!(res.message, "");
    assert_eq!(res.plan, "Pro");
    let session = &res.quotas["Session (5h)"];
    assert_eq!(
        (f(&session["used"]), f(&session["remainingPercentage"])),
        (14.5, 85.5)
    );
    assert_eq!(session["resetAt"], "2026-10-19T18:00:00Z");
    let weekly = &res.quotas["Weekly (7d)"];
    assert_eq!(
        (f(&weekly["used"]), f(&weekly["remainingPercentage"])),
        (8.0, 92.0)
    );
}

// go: internal/handlers/dashboard/usage_ollama_balance_test.go::TestFetchOllamaUsage_BalanceAllowanceAndPurchased
#[tokio::test]
async fn balance_allowance_and_purchased() {
    let mock = serve(|seen| match seen.path.as_str() {
        "/api/usage" => Reply::with_body(200, r#"{"activity":{}}"#),
        "/api/me" => Reply::with_body(200, r#"{"Plan":"free","CreatedAt":"2026-01-01T00:00:00Z"}"#),
        "/api/balance" => Reply::with_body(
            200,
            r#"{"included":{"allowance_usd":"2.50","balance_usd":"1.25","period":{"until":"2026-11-01T00:00:00Z"}},
                "purchased":{"balance_usd":"10.00"}}"#,
        ),
        _ => Reply::status(404),
    })
    .await;
    let res = fetch_ollama_usage(&client(), &urls(&mock), "k").await;
    assert_eq!(res.message, "");
    let allowance = &res.quotas["Allowance ($)"];
    assert_eq!((f(&allowance["used"]), f(&allowance["total"])), (1.25, 2.5));
    assert_eq!(f(&allowance["remainingPercentage"]), 50.0);
    assert_eq!(allowance["unit"], "USD");
    assert_eq!(allowance["resetAt"], "2026-11-01T00:00:00Z");
    let credits = &res.quotas["Purchased Credits"];
    assert_eq!(f(&credits["total"]), 10.0);
    assert_eq!(credits["isCreditBalance"], true);
    assert_eq!(credits["currency"], "$");
}

// go: internal/handlers/dashboard/usage_ollama_balance_test.go::TestFetchOllamaUsage_BalanceUnreachableKeepsMessage
#[tokio::test]
async fn balance_unreachable_keeps_message() {
    let mock = serve(|seen| match seen.path.as_str() {
        "/api/usage" => Reply::with_body(200, r#"{"activity":{}}"#),
        "/api/me" => Reply::with_body(200, "{}"),
        _ => Reply::status(404),
    })
    .await;
    let res = fetch_ollama_usage(&client(), &urls(&mock), "k").await;
    assert!(!res.message.is_empty());
}

// go: internal/handlers/dashboard/usage_ollama_unreported_test.go::TestOllamaQuotaAggregationToleratesUnreportedConnection
#[tokio::test]
async fn quota_aggregation_tolerates_unreported_connection() {
    let mock = serve(|seen| {
        let key = seen.header("authorization").trim_start_matches("Bearer ").to_owned();
        let usage = seen.path == "/api/usage";
        match key.as_str() {
            "silent" => Reply::with_body(200, r#"{"activity":{}}"#),
            "depleted" if usage => Reply::with_body(200, r#"{"limits":{"session":{"usage":1},"weekly":{"usage":1}}}"#),
            "depleted" => Reply::with_body(200, r#"{"Plan":"pro","CreatedAt":"2026-01-01T00:00:00Z"}"#),
            _ if usage => Reply::with_body(
                200,
                r#"{"limits":{"session":{"usage":0.25},"weekly":{"usage":0.5},"monthly":{"usage":0.1}}}"#,
            ),
            _ => Reply::with_body(200, r#"{"Plan":"pro","CreatedAt":"2026-01-01T00:00:00Z"}"#),
        }
    })
    .await;
    let urls = urls(&mock);
    let mut aggregate = std::collections::HashMap::new();
    for key in ["reported", "silent", "depleted"] {
        let res = fetch_ollama_usage(&client(), &urls, key).await;
        let lower = res.message.to_lowercase();
        assert!(
            !lower.contains("error") && !lower.contains("invalid"),
            "{key}: {}",
            res.message
        );
        aggregate.insert(key, res.to_response());
    }
    let reported = &aggregate["reported"];
    assert!(!reported["quotas"].as_object().unwrap().is_empty());
    assert!(reported.get("message").is_none());
    assert!((f(&reported["quotas"]["Session (5h)"]["remainingPercentage"]) - 75.0).abs() < 0.01);
    let silent = &aggregate["silent"];
    assert_eq!(
        silent["message"],
        "Ollama Cloud did not report quota data for this connection."
    );
    assert!(silent["quotas"].as_object().unwrap().is_empty());
    assert!(silent.get("plan").is_some());
    let depleted = &aggregate["depleted"];
    assert_eq!(
        f(&depleted["quotas"]["Session (5h)"]["remainingPercentage"]),
        0.0
    );
    assert!(depleted.get("message").is_none());
}
