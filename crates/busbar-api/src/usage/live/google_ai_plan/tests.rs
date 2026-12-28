use super::*;
use crate::usage::live::testutil::{Reply, client, serve};
use crate::usage::live::{Endpoints, fetch_provider_usage};

const QUOTA_BODY: &str = r#"{"quotaItems":[{"type":"tokens","remainingPercentage":75,"resetTime":"2026-01-01T00:00:00Z"},{"type":"requests","remainingPercentage":10,"resetTime":"2026-01-01T00:00:00Z"}]}"#;

async fn dispatch(base: &str, data: Value) -> UsageResult {
    let endpoints = Endpoints {
        google_ai_plan: base.to_owned(),
        ..Endpoints::default()
    };
    fetch_provider_usage(&client(), &endpoints, "google-ai-plan", &data)
        .await
        .expect("dispatcher handles google-ai-plan")
}

// go: internal/handlers/dashboard/usage_google_ai_plan_test.go::TestFetchGoogleAiPlanUsageQuotaRows
#[tokio::test]
async fn quota_rows() {
    let mock = serve(|seen| {
        if seen.path != "/gemini-4-hydrogen:getUsagePerUserQuota" {
            Reply::status(404)
        } else if seen.header("authorization") != "Bearer tok" {
            Reply::status(401)
        } else {
            Reply::json(QUOTA_BODY)
        }
    })
    .await;
    let res = dispatch(&mock.url, json!({"accessToken": "tok"})).await;
    assert_eq!(res.plan, "Google AI Ultra");
    let tokens = &res.quotas["gemini-4-hydrogen"];
    assert_eq!(
        (
            tokens["total"].as_f64(),
            tokens["used"].as_f64(),
            tokens["remaining"].as_f64()
        ),
        (Some(100.0), Some(25.0), Some(75.0))
    );
    assert_eq!(tokens["remainingPercentage"].as_f64(), Some(75.0));
    assert_eq!(tokens["resetAt"], "2026-01-01T00:00:00Z");
    let requests = &res.quotas["gemini-4-hydrogen:requests"];
    assert_eq!(requests["name"], "Gemini 4 Hydrogen (requests)");
    assert_eq!(requests["used"].as_f64(), Some(90.0));
}

// go: internal/handlers/dashboard/usage_google_ai_plan_test.go::TestFetchGoogleAiPlanUsageMessages
#[tokio::test]
async fn messages() {
    let res = dispatch("http://127.0.0.1:0/unused", json!({})).await;
    assert_eq!(res.message, "Google AI Ultra access token not available.");
    for (status, want) in [
        (
            401,
            "Google AI Ultra authentication failed. Reconnect the account.",
        ),
        (
            403,
            "This Google account doesn't have an eligible Google AI Ultra plan.",
        ),
    ] {
        let mock = serve(move |_| Reply::status(status)).await;
        let res = dispatch(&mock.url, json!({"accessToken": "tok"})).await;
        assert_eq!(res.message, want, "status {status}");
        assert!(res.quotas.is_empty(), "status {status}: {:?}", res.quotas);
    }
}
