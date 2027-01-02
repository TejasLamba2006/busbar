use serde_json::json;

use super::*;
use crate::usage::live::testutil::{Reply, client, serve};

/// Serves the wallet body plus the spend-history body on one host.
async fn relay(
    balance: &'static str,
    usage: &'static str,
    usage_status: u16,
) -> (crate::usage::live::testutil::Mock, DeepRelayUrls) {
    let mock = serve(move |seen| match seen.path.as_str() {
        "/v1/billing/balance" => Reply::json(balance),
        "/v1/usage" if usage_status != 0 => Reply::status(usage_status),
        "/v1/usage" => Reply::json(usage),
        _ => Reply::status(404),
    })
    .await;
    let urls = DeepRelayUrls {
        balance: format!("{}/v1/billing/balance", mock.url),
        usage: format!("{}/v1/usage?bucket=day", mock.url),
    };
    (mock, urls)
}

fn f(value: &serde_json::Value) -> Option<f64> {
    value.as_f64()
}

// go: internal/handlers/dashboard/usage_deeprelay_test.go::TestFetchDeepRelayUsage_BalanceIsCreditRow
#[tokio::test]
async fn deeprelay_balance_is_credit_row() {
    let (mock, urls) = relay(
        r#"{"balance_cents":12345,"balance_dollars":123.45,"auto_pay_enabled":false,"burn_cents_per_hour":null}"#,
        r#"{"data":[],"next_cursor":null}"#,
        0,
    )
    .await;
    let res = fetch_deeprelay_usage(&client(), &urls, "deeprelay_live_x").await;
    assert_eq!(res.message, "");
    assert_eq!(
        mock.calls_to("/v1/billing/balance")[0].header("authorization"),
        "Bearer deeprelay_live_x"
    );
    assert_eq!(res.plan, "DeepRelay");
    let row = &res.quotas["Wallet Balance"];
    assert_eq!(f(&row["total"]), Some(123.45));
    assert_eq!(row["isCreditBalance"], true);
    assert_eq!(row["currency"], "$");
    assert_eq!(res.quotas.len(), 1);
    let spend = mock.calls_to("/v1/usage");
    assert_eq!(spend.len(), 1);
    assert_eq!(spend[0].query, "bucket=day");
}

// go: internal/handlers/dashboard/usage_deeprelay_test.go::TestFetchDeepRelayUsage_FallsBackToCents
#[tokio::test]
async fn deeprelay_falls_back_to_cents() {
    let (_mock, urls) = relay(r#"{"balance_cents":500}"#, r#"{"data":[]}"#, 0).await;
    let res = fetch_deeprelay_usage(&client(), &urls, "k").await;
    assert_eq!(
        f(&res.quotas["Wallet Balance"]["total"]),
        Some(5.0),
        "{}",
        res.message
    );
}

// go: internal/handlers/dashboard/usage_deeprelay_test.go::TestFetchDeepRelayUsage_RejectedKey
#[tokio::test]
async fn deeprelay_rejected_key() {
    let mock = serve(|_| Reply::status(401)).await;
    let urls = DeepRelayUrls {
        balance: format!("{}/v1/billing/balance", mock.url),
        ..DeepRelayUrls::default()
    };
    let res = fetch_deeprelay_usage(&client(), &urls, "bad").await;
    assert_eq!(res.plan, "DeepRelay");
    assert!(
        res.message.contains("authentication failed"),
        "{}",
        res.message
    );
}

// go: internal/handlers/dashboard/usage_deeprelay_test.go::TestFetchDeepRelayUsage_403Scope
#[tokio::test]
async fn deeprelay_403_scope() {
    let mock = serve(|_| {
        Reply::with_body(
            403,
            r#"{"error":{"code":"insufficient_scope","message":"billing:read required"}}"#,
        )
    })
    .await;
    let urls = DeepRelayUrls {
        balance: format!("{}/v1/billing/balance", mock.url),
        ..DeepRelayUrls::default()
    };
    let res = fetch_deeprelay_usage(&client(), &urls, "deeprelay_abc").await;
    assert!(res.message.contains("billing:read"), "{}", res.message);
    assert!(res.quotas.is_empty());
}

// go: internal/handlers/dashboard/usage_deeprelay_test.go::TestFetchDeepRelayUsage_NoCredential
#[tokio::test]
async fn deeprelay_no_credential() {
    let res = fetch_deeprelay_usage(&client(), &DeepRelayUrls::default(), "   ").await;
    assert!(!res.message.is_empty());
}

// go: internal/handlers/dashboard/usage_deeprelay_test.go::TestFetchDeepRelayUsage_BurnRowOnlyWhenReported
#[tokio::test]
async fn deeprelay_burn_row_only_when_reported() {
    let (_mock, urls) = relay(
        r#"{"balance_dollars":4.45,"burn_cents_per_hour":250}"#,
        r#"{"data":[]}"#,
        0,
    )
    .await;
    let res = fetch_deeprelay_usage(&client(), &urls, "deeprelay_abc").await;
    let burn = &res.quotas["Burn rate ($/h)"];
    assert_eq!(f(&burn["used"]), Some(2.5));
    assert_eq!(burn["unlimited"], true);
    assert_eq!(burn["limitUnknown"], true);
    assert_eq!(f(&burn["remainingPercentage"]), Some(100.0));
    assert_eq!(f(&burn["total"]), Some(0.0));
}

// go: internal/handlers/dashboard/usage_deeprelay_test.go::TestFetchDeepRelayUsage_ZeroBurnHasNoRow
#[tokio::test]
async fn deeprelay_zero_burn_has_no_row() {
    let (_mock, urls) = relay(
        r#"{"balance_dollars":4.45,"burn_cents_per_hour":0}"#,
        r#"{"data":[]}"#,
        0,
    )
    .await;
    let res = fetch_deeprelay_usage(&client(), &urls, "deeprelay_abc").await;
    assert!(!res.quotas.contains_key("Burn rate ($/h)"));
}

// go: internal/handlers/dashboard/usage_deeprelay_test.go::TestFetchDeepRelayUsage_SpendRowSumsCostCents
#[tokio::test]
async fn deeprelay_spend_row_sums_cost_cents() {
    let (_mock, urls) = relay(
        r#"{"balance_cents":445,"balance_dollars":4.45,"burn_cents_per_hour":0}"#,
        r#"{"data":[{"bucket_start":"2026-11-09T00:00:00.000Z","cost_cents":120},{"bucket_start":"2026-11-10T00:00:00.000Z","cost_cents":355}],"next_cursor":null}"#,
        0,
    )
    .await;
    let res = fetch_deeprelay_usage(&client(), &urls, "deeprelay_abc").await;
    let spend = &res.quotas["Spend (30d)"];
    assert_eq!(f(&spend["used"]), Some(4.75));
    assert_eq!(spend["unlimited"], true);
    assert_eq!(spend["limitUnknown"], true);
    assert_eq!(f(&spend["remainingPercentage"]), Some(100.0));
}

// go: internal/handlers/dashboard/usage_deeprelay_test.go::TestFetchDeepRelayUsage_EmptyHistoryHasNoRow
#[tokio::test]
async fn deeprelay_empty_history_has_no_row() {
    let (_mock, urls) = relay(
        r#"{"balance_dollars":4.45}"#,
        r#"{"data":[],"next_cursor":null}"#,
        0,
    )
    .await;
    let res = fetch_deeprelay_usage(&client(), &urls, "deeprelay_abc").await;
    assert!(!res.quotas.contains_key("Spend (30d)"));
    assert_eq!(res.message, "");
}

// go: internal/handlers/dashboard/usage_deeprelay_test.go::TestFetchDeepRelayUsage_SpendFailureKeepsBalance
#[tokio::test]
async fn deeprelay_spend_failure_keeps_balance() {
    let (_mock, urls) = relay(r#"{"balance_dollars":4.45}"#, "", 500).await;
    let res = fetch_deeprelay_usage(&client(), &urls, "deeprelay_abc").await;
    assert!(res.quotas.contains_key("Wallet Balance"), "{}", res.message);
    assert!(!res.quotas.contains_key("Spend (30d)"));
}

async fn synthetic(
    body: &'static str,
    status: u16,
) -> (crate::usage::live::testutil::Mock, String) {
    let mock = serve(move |seen| {
        if seen.path != "/v2/quotas" {
            Reply::status(404)
        } else if status != 0 {
            Reply::status(status)
        } else {
            Reply::with_body(200, body)
        }
    })
    .await;
    let url = format!("{}/v2/quotas", mock.url);
    (mock, url)
}

// go: internal/handlers/dashboard/usage_synthetic_test.go::TestFetchSyntheticUsage_RendersAllThreeWindows
#[tokio::test]
async fn synthetic_renders_all_three_windows() {
    let (mock, url) = synthetic(
        r#"{"subscription":{"limit":500,"requests":0,"renewsAt":"2026-11-11T20:20:15.616Z"},
            "search":{"hourly":{"limit":250,"requests":0,"renewsAt":"2026-11-11T16:20:15.616Z"}},
            "planWeeklyLimit":{"nextRegenAt":"2026-11-11T18:29:44.000Z","percentRemaining":84.23147714285714,"nextRegenPercent":2}}"#,
        0,
    )
    .await;
    let res = fetch_synthetic_usage(&client(), &url, "syn_key_123").await;
    assert_eq!(res.message, "");
    assert_eq!(res.plan, "Synthetic");
    assert_eq!(
        mock.calls()[0].header("authorization"),
        "Bearer syn_key_123"
    );
    assert_eq!(res.quotas.len(), 3);
    let sub = &res.quotas["Requests"];
    assert_eq!(
        (
            f(&sub["used"]),
            f(&sub["total"]),
            f(&sub["remainingPercentage"])
        ),
        (Some(0.0), Some(500.0), Some(100.0))
    );
    assert_eq!(sub["resetAt"], "2026-11-11T20:20:15Z");
    let hourly = &res.quotas["Search (hourly)"];
    assert_eq!(
        (
            f(&hourly["used"]),
            f(&hourly["total"]),
            f(&hourly["remainingPercentage"])
        ),
        (Some(0.0), Some(250.0), Some(100.0))
    );
    assert_eq!(hourly["resetAt"], "2026-11-11T16:20:15Z");
    let weekly = &res.quotas["Weekly"];
    assert_eq!(f(&weekly["used"]), Some(15.77));
    assert_eq!(f(&weekly["total"]), Some(100.0));
    assert_eq!(f(&weekly["remainingPercentage"]), Some(84.23147714285714));
    assert_eq!(weekly["resetAt"], "2026-11-11T18:29:44Z");
}

// go: internal/handlers/dashboard/usage_synthetic_test.go::TestFetchSyntheticUsage_CountsUsedAgainstLimit
#[tokio::test]
async fn synthetic_counts_used_against_limit() {
    let (_mock, url) = synthetic(
        r#"{"subscription":{"limit":500,"requests":125,"renewsAt":"2026-11-11T20:20:15.616Z"},
            "search":{"hourly":{"limit":250,"requests":250,"renewsAt":"2026-11-11T16:20:15.616Z"}}}"#,
        0,
    )
    .await;
    let res = fetch_synthetic_usage(&client(), &url, "k").await;
    let sub = &res.quotas["Requests"];
    assert_eq!(
        (f(&sub["used"]), f(&sub["remainingPercentage"])),
        (Some(125.0), Some(75.0))
    );
    let hourly = &res.quotas["Search (hourly)"];
    assert_eq!(
        (f(&hourly["used"]), f(&hourly["remainingPercentage"])),
        (Some(250.0), Some(0.0))
    );
    assert!(!res.quotas.contains_key("Weekly"));
}

// go: internal/handlers/dashboard/usage_synthetic_test.go::TestFetchSyntheticUsage_SkipsZeroLimitBuckets
#[tokio::test]
async fn synthetic_skips_zero_limit_buckets() {
    let (_mock, url) = synthetic(
        r#"{"subscription":{"limit":0,"requests":0,"renewsAt":"2026-11-11T20:20:15.616Z"}}"#,
        0,
    )
    .await;
    let res = fetch_synthetic_usage(&client(), &url, "k").await;
    assert!(res.quotas.is_empty());
    assert!(!res.message.is_empty());
}

// go: internal/handlers/dashboard/usage_synthetic_test.go::TestFetchSyntheticUsage_ClampsOverLimit
#[tokio::test]
async fn synthetic_clamps_over_limit() {
    let (_mock, url) = synthetic(r#"{"subscription":{"limit":100,"requests":180}}"#, 0).await;
    let res = fetch_synthetic_usage(&client(), &url, "k").await;
    let sub = &res.quotas["Requests"];
    assert_eq!(
        (f(&sub["used"]), f(&sub["remainingPercentage"])),
        (Some(100.0), Some(0.0))
    );
}

// go: internal/handlers/dashboard/usage_synthetic_test.go::TestFetchSyntheticUsage_Messages
#[tokio::test]
async fn synthetic_messages() {
    let c = client();
    assert!(
        !fetch_synthetic_usage(&c, "http://unused", "  ")
            .await
            .message
            .is_empty()
    );
    let (_m1, url) = synthetic(r#"{"error":"unauthorized"}"#, 401).await;
    assert!(
        !fetch_synthetic_usage(&c, &url, "bad")
            .await
            .message
            .is_empty()
    );
    let (_m2, url) = synthetic("<html>oops</html>", 0).await;
    assert!(
        !fetch_synthetic_usage(&c, &url, "k")
            .await
            .message
            .is_empty()
    );
}

#[tokio::test]
async fn deepseek_reports_credit_balance_and_insufficient_plan() {
    let mock = serve(|_| {
        Reply::json(
            r#"{"is_available":false,"balance_infos":[{"currency":"usd","total_balance":"12.5"}]}"#,
        )
    })
    .await;
    let res = fetch_deepseek_usage(&client(), &format!("{}/user/balance", mock.url), "k").await;
    assert_eq!(res.plan, "DeepSeek (Insufficient Balance)");
    assert_eq!(res.quotas["Balance (USD)"]["total"], json!(12.5));
}
