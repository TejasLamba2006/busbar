use super::*;
use crate::usage::live::testutil::{Mock, Reply, client, serve};

fn hosts(mock: &Mock) -> Hosts {
    Hosts {
        dashboard: mock.url.clone(),
        daily: mock.url.clone(),
    }
}

fn rows(res: &UsageResult, key: &str) -> Value {
    res.quotas
        .get(key)
        .cloned()
        .unwrap_or_else(|| panic!("missing {key} in {:?}", res.quotas.keys()))
}

fn pct(value: &Value) -> f64 {
    value["remainingPercentage"].as_f64().unwrap()
}

// go: internal/handlers/dashboard/usage_antigravity_test.go::TestFetchAntigravityDashboardWeekly_HundredScaleAndWindow
#[tokio::test]
async fn weekly_hundred_scale_and_window() {
    let mock = serve(|seen| {
        if seen.path != "/v1internal:retrieveUserQuotaSummary" {
            return Reply::status(404);
        }
        Reply::json(
            r#"{"groups":[
              {"displayName":"Gemini 4 Argon","buckets":[{"bucketId":"gemini-argon-wtu-weekly","displayName":"Gemini 4 Argon Weekly Limit","window":"weekly","remainingFraction":0.98,"resetTime":"2026-10-23T09:42:31Z"}]},
              {"displayName":"Gemini Models","buckets":[
                {"bucketId":"gemini-5h","displayName":"Five Hour Window","window":"5h","remainingFraction":0.85,"resetTime":"2026-10-10T15:00:00Z"},
                {"bucketId":"gemini-weekly","displayName":"Weekly Window","window":"weekly","remainingFraction":0.92,"resetTime":"2026-10-15T00:00:00Z"}]},
              {"displayName":"Claude and GPT Models","buckets":[
                {"bucketId":"claude-5h","displayName":"Five Hour Window","window":"5h","remainingFraction":0.40,"resetTime":"2026-10-10T14:30:00Z"},
                {"bucketId":"claude-weekly","displayName":"Weekly Window","window":"weekly","remainingFraction":0.65,"resetTime":"2026-10-13T08:00:00Z"}]}]}"#,
        )
    })
    .await;
    let weekly = fetch_weekly(&client(), &hosts(&mock), "mock-token", "mock-project").await;
    assert_eq!(weekly.len(), 6, "{weekly:?}");
    for (key, used, rem, window, display) in [
        ("gemini_session", 15.0, 85.0, "5h", "Gemini (5h)"),
        ("gemini_weekly", 8.0, 92.0, "weekly", "Gemini (Weekly)"),
        ("claude_gpt_session", 60.0, 40.0, "5h", "Claude & GPT (5h)"),
        (
            "claude_gpt_weekly",
            35.0,
            65.0,
            "weekly",
            "Claude & GPT (Weekly)",
        ),
        (
            "argon_weekly",
            2.0,
            98.0,
            "weekly",
            "Gemini 4 Argon (Weekly)",
        ),
        (
            "gemini_argon_weekly",
            2.0,
            98.0,
            "weekly",
            "Gemini 4 Argon (Weekly)",
        ),
    ] {
        let row = &weekly[key];
        assert_eq!(row["total"].as_f64(), Some(100.0), "{key}");
        assert_eq!(row["used"].as_f64(), Some(used), "{key}");
        assert_eq!(pct(row), rem, "{key}");
        assert_eq!(row["window"], window, "{key}");
        assert_eq!(row["displayName"], display, "{key}");
    }
}

fn pro_summary_server(
    models: &'static str,
    summary: &'static str,
) -> impl std::future::Future<Output = Mock> {
    serve(move |seen| match seen.path.as_str() {
        "/v1internal:loadCodeAssist" => Reply::json(
            r#"{"cloudaicompanionProject":"proj","currentTier":{"name":"Pro"},"paidTier":{"id":"g1-pro-tier"}}"#,
        ),
        "/v1internal:fetchAvailableModels" => Reply::json(models),
        "/v1internal:retrieveUserQuotaSummary" => Reply::json(summary),
        _ => Reply::status(404),
    })
}

// go: internal/handlers/dashboard/usage_antigravity_test.go::TestFetchAntigravityDashboardUsage_Exhausted5hPreservesWeekly
#[tokio::test]
async fn exhausted_5h_preserves_weekly() {
    let mock = pro_summary_server(
        r#"{"models":{"gemini-3.8-flash-high":{"quotaInfo":{"remainingFraction":0,"resetTime":"2026-12-11T09:00:00Z"}},
            "claude-sonnet-5-5":{"quotaInfo":{"remainingFraction":0,"resetTime":"2026-12-11T09:00:00Z"}}}}"#,
        r#"{"groups":[
            {"displayName":"Gemini Models","buckets":[
              {"bucketId":"gemini-5h","window":"5h","remainingFraction":0,"resetTime":"2026-12-11T09:00:00Z"},
              {"bucketId":"gemini-weekly","window":"weekly","remainingFraction":0.72,"resetTime":"2026-12-16T00:00:00Z"}]},
            {"displayName":"Claude and GPT Models","buckets":[
              {"bucketId":"claude-5h","window":"5h","remainingFraction":0,"resetTime":"2026-12-11T09:00:00Z"},
              {"bucketId":"claude-weekly","window":"weekly","remainingFraction":0.65,"resetTime":"2026-12-16T00:00:00Z"}]}]}"#,
    )
    .await;
    let res = fetch_dashboard_usage(&client(), &hosts(&mock), "tok", "proj").await;
    for (key, want) in [
        ("gemini_session", 0.0),
        ("gemini_weekly", 72.0),
        ("claude_gpt_session", 0.0),
        ("claude_gpt_weekly", 65.0),
    ] {
        assert_eq!(pct(&rows(&res, key)), want, "{key}");
    }
}

// go: internal/handlers/dashboard/usage_antigravity_test.go::TestFetchAntigravityDashboardUsage_WeeklyOnlyStillReconcilesExhaustedFamily
#[tokio::test]
async fn weekly_only_still_reconciles_exhausted_family() {
    let mock = pro_summary_server(
        r#"{"models":{"gemini-3.8-flash-high":{"quotaInfo":{"remainingFraction":0,"resetTime":"2026-12-16T00:00:00Z"}}}}"#,
        r#"{"groups":[{"displayName":"Gemini Models","buckets":[
            {"bucketId":"gemini-weekly","window":"weekly","remainingFraction":1,"resetTime":"2026-12-16T00:00:00Z"}]}]}"#,
    )
    .await;
    let res = fetch_dashboard_usage(&client(), &hosts(&mock), "tok", "proj").await;
    assert_eq!(pct(&rows(&res, "gemini_weekly")), 0.0);
}

async fn tier_server(load: &'static str) -> Mock {
    serve(move |seen| match seen.path.as_str() {
        "/v1internal:loadCodeAssist" => Reply::with_body(200, load),
        "/v1internal:fetchAvailableModels" => Reply::json(
            r#"{"models":{"gemini-3.8-flash-high":{"displayName":"Gemini 3.8 Flash","quotaInfo":{"remainingFraction":0.5,"resetTime":"2026-12-02T00:00:00Z"}}}}"#,
        ),
        _ => Reply::status(404),
    })
    .await
}

// go: internal/handlers/dashboard/usage_antigravity_plan_test.go::TestAntigravityPlanLabel
#[tokio::test]
async fn plan_label_cases() {
    let cases = [
        (
            r#"{"cloudaicompanionProject":"proj","currentTier":{"id":"free-tier","name":"Antigravity"},"paidTier":{"id":"g1-pro-tier","name":"Antigravity"}}"#,
            "Pro",
        ),
        (
            r#"{"currentTier":{"id":"free-tier","name":"Antigravity"},"paidTier":{"id":"g1-ultra-tier","name":"Antigravity"}}"#,
            "Ultra",
        ),
        (
            r#"{"currentTier":{"id":"free-tier","name":"Antigravity"},"paidTier":{"id":"g1-ultra-lite-tier","name":"Antigravity"}}"#,
            "Ultra Lite",
        ),
        (
            r#"{"currentTier":{"id":"free-tier","name":"Antigravity"}}"#,
            "Free/Plus",
        ),
        (
            r#"{"currentTier":{"id":"free-tier","name":"Antigravity"},"paidTier":{"id":"g1-mystery-tier","name":"Mystery Seat"}}"#,
            "Mystery Seat",
        ),
        (
            r#"{"currentTier":{"id":"free-tier","name":"Antigravity"},"paidTier":{"id":"g1-plus-tier","name":"Antigravity"}}"#,
            "Antigravity",
        ),
        (
            r#"{"currentTier":{"id":"free-tier","name":"Antigravity"},"paidTier":{"id":"g1-mystery-tier"}}"#,
            "Antigravity",
        ),
        (
            r#"{"paidTier":{"id":"g1-pro-tier","name":"Antigravity"}}"#,
            "Pro",
        ),
        ("{}", ""),
    ];
    for (body, want) in cases {
        let mock = tier_server(body).await;
        let sub = fetch_sub_info(&client(), &hosts(&mock), "tok").await;
        assert_eq!(sub.plan, want, "{body}");
        assert_eq!(sub.ambiguous_plan, want == "Free/Plus", "{body}");
    }
}

// go: internal/handlers/dashboard/usage_antigravity_plan_test.go::TestAntigravityPlanAmbiguityReachesResponse
#[tokio::test]
async fn plan_ambiguity_reaches_response() {
    let mock = tier_server(r#"{"currentTier":{"id":"free-tier","name":"Antigravity"}}"#).await;
    let res = fetch_dashboard_usage(&client(), &hosts(&mock), "tok", "proj").await;
    assert_eq!(res.plan, "Free/Plus");
    assert_eq!(res.to_response()["planAmbiguous"], true);
}

// go: internal/handlers/dashboard/usage_antigravity_plan_test.go::TestAntigravityPlanAmbiguitySurvivesQuotaErrors
#[tokio::test]
async fn plan_ambiguity_survives_quota_errors() {
    for (code, want) in [
        (403u16, "forbidden"),
        (401, "authentication expired"),
        (502, "quota API returned 502"),
    ] {
        let mock = serve(move |seen| match seen.path.as_str() {
            "/v1internal:loadCodeAssist" => Reply::with_body(
                200,
                r#"{"currentTier":{"id":"free-tier","name":"Antigravity"}}"#,
            ),
            _ => Reply::status(code),
        })
        .await;
        let out = fetch_dashboard_usage(&client(), &hosts(&mock), "tok", "proj")
            .await
            .to_response();
        assert_eq!(out["plan"], "Free/Plus");
        assert_eq!(out["planAmbiguous"], true);
        assert!(out["message"].as_str().unwrap().contains(want), "{out}");
    }
}

// go: internal/handlers/dashboard/usage_antigravity_plan_test.go::TestAntigravityPlanLabelLeavesQuotaGateAlone
#[tokio::test]
async fn plan_label_leaves_quota_gate_alone() {
    for (body, rows_expected, label) in [
        (
            r#"{"currentTier":{"id":"free-tier","name":"Antigravity"},"paidTier":null}"#,
            false,
            "Free/Plus",
        ),
        (
            r#"{"currentTier":{"id":"free-tier","name":"Antigravity"},"paidTier":{"id":"g1-pro-tier","name":"Antigravity"}}"#,
            true,
            "Pro",
        ),
    ] {
        let mock = tier_server(body).await;
        let res = fetch_dashboard_usage(&client(), &hosts(&mock), "tok", "proj").await;
        assert_eq!(res.plan, label);
        assert_eq!(
            res.quotas.contains_key("gemini-3.8-flash-high"),
            rows_expected,
            "{body}"
        );
    }
}

// go: internal/handlers/dashboard/usage_antigravity_hydrogen_test.go::TestFetchAntigravityDashboardUsage_HydrogenTiers
#[tokio::test]
async fn hydrogen_tiers() {
    let mock = hydrogen_server().await;
    let res = fetch_dashboard_usage(&client(), &hosts(&mock), "tok", "proj").await;
    assert!(!res.quotas.is_empty());
    for model in [
        "gemini-4-hydrogen-xhigh",
        "gemini-4-hydrogen-high",
        "gemini-4-hydrogen-medium",
        "gemini-4-hydrogen-low",
    ] {
        assert!(res.quotas.contains_key(model), "missing {model}");
    }
}

pub(in crate::usage::live) async fn hydrogen_server() -> Mock {
    serve(|seen| match seen.path.as_str() {
        "/v1internal:loadCodeAssist" => Reply::json(r#"{"cloudaicompanionProject":"proj","currentTier":{"name":"Pro"},"paidTier":{"id":"pro"}}"#),
        "/v1internal:fetchAvailableModels" => Reply::json(
            r#"{"models":{"gemini-4-hydrogen-xhigh":{"quotaInfo":{"remainingFraction":0.9}},
                "gemini-4-hydrogen-high":{"quotaInfo":{"remainingFraction":0.8}},
                "gemini-4-hydrogen-medium":{"quotaInfo":{"remainingFraction":0.7}},
                "gemini-4-hydrogen-low":{"quotaInfo":{"remainingFraction":0.6}},
                "gemini-4-carbon-high":{"quotaInfo":{"remainingFraction":0.5}}}}"#,
        ),
        _ => Reply::status(404),
    })
    .await
}

// go: internal/handlers/dashboard/usage_antigravity_hydrogen_test.go::TestAntigravityDashboardHeaders_ClientVersionMatchesUA
#[test]
fn dashboard_headers_client_version_matches_ua() {
    let headers = dashboard_headers("tok");
    let get = |name: &str| {
        headers
            .iter()
            .find(|(k, _)| *k == name)
            .map(|(_, v)| v.clone())
            .unwrap()
    };
    assert_eq!(get("User-Agent"), CLI_USER_AGENT);
    assert_eq!(get("X-Client-Version"), CLI_VERSION);
    assert!(CLI_USER_AGENT.contains(&format!("antigravity/cli/{CLI_VERSION} ")));
}
