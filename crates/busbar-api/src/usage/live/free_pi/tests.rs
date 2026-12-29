use super::*;
use crate::usage::live::testutil::{Mock, Reply, client, serve};

async fn stats_server(status: u16, body: &'static str) -> Mock {
    serve(move |seen| {
        if seen.path == "/me/stats" {
            Reply::json(body).status_of(status)
        } else {
            Reply::status(404)
        }
    })
    .await
}

// go: internal/handlers/dashboard/usage_free_pi_test.go::TestFreePiStatsURLFromBase
#[test]
fn stats_url_from_base() {
    for (base, want) in [
        (
            "https://api.freepi.ai/v1/chat/completions",
            "https://api.freepi.ai/me/stats",
        ),
        ("https://api.freepi.ai/v1", "https://api.freepi.ai/me/stats"),
        ("https://api.freepi.ai/", "https://api.freepi.ai/me/stats"),
        (
            "http://127.0.0.1:8080/v1/chat/completions",
            "http://127.0.0.1:8080/me/stats",
        ),
        ("", "https://api.freepi.ai/me/stats"),
    ] {
        assert_eq!(stats_url(base), want, "{base}");
    }
}

// go: internal/handlers/dashboard/usage_free_pi_test.go::TestFetchFreePiUsage_MapsCreditsAndTokens
#[tokio::test]
async fn maps_credits_and_tokens() {
    let mock = stats_server(
        200,
        r#"{"tier":"free","spent_usd_today":0.0123,"cap_usd_today":0.5,"prompt_tokens_today":41234,"completion_tokens_today":8192,
            "lifetime":{"prompt_tokens":990234,"completion_tokens":148920},"credit_credits":120,"remaining_credits_today":380,
            "allowance_credits":400,"refill_at":"2026-11-10T00:00:00.000Z","lane":"fallback"}"#,
    )
    .await;
    let res = fetch_free_pi_usage(
        &client(),
        "free-pi-jwt",
        &format!("{}/v1/chat/completions", mock.url),
    )
    .await;
    assert_eq!(
        mock.calls()[0].header("authorization"),
        "Bearer free-pi-jwt"
    );
    assert_eq!(res.message, "");
    assert_eq!(res.plan, "free");
    let daily = &res.quotas["daily"];
    assert_eq!(daily["used"].as_i64(), Some(20));
    assert_eq!(daily["total"].as_i64(), Some(400));
    assert_eq!(daily["unit"], "credits");
    assert_eq!(daily["resetsAt"], "2026-11-10T00:00:00.000Z");
    assert_eq!(res.quotas["purchased"]["remaining"].as_i64(), Some(120));
    // What the Quota Tracker page needs for the reset time and for a balance that is no percentage.
    assert_eq!(daily["resetAt"], "2026-11-10T00:00:00.000Z");
    assert_eq!(res.quotas["purchased"]["total"].as_i64(), Some(120));
    assert_eq!(res.quotas["purchased"]["isCreditBalance"], true);
    assert!(res.quotas.contains_key("lane"));
    let tokens = &res.extra["tokensToday"];
    assert_eq!(
        (tokens["prompt"].as_i64(), tokens["completion"].as_i64()),
        (Some(41234), Some(8192))
    );
}

// go: internal/handlers/dashboard/usage_free_pi_test.go::TestFetchFreePiUsage_ToleratesOlderServer
#[tokio::test]
async fn tolerates_older_server() {
    let mock = stats_server(
        200,
        r#"{"tier":"free","prompt_tokens_today":10,"completion_tokens_today":5}"#,
    )
    .await;
    let res = fetch_free_pi_usage(&client(), "free-pi-jwt", &mock.url).await;
    assert_eq!(res.message, "");
    assert!(res.quotas.is_empty());
    assert_eq!(res.plan, "free");
    assert!(!res.extra.contains_key("lifetimeTokens"));
}

// go: internal/handlers/dashboard/usage_free_pi_test.go::TestFetchFreePiUsage_ExpiredCredentialSaysSo
#[tokio::test]
async fn expired_credential_says_so() {
    let mock = stats_server(401, r#"{"error":"unauthorized"}"#).await;
    let res = fetch_free_pi_usage(&client(), "free-pi-jwt", &mock.url).await;
    assert!(res.message.contains("sign in again"), "{}", res.message);
}

// go: internal/handlers/dashboard/usage_free_pi_test.go::TestFetchFreePiUsage_NoCredential
#[tokio::test]
async fn no_credential() {
    let res = fetch_free_pi_usage(&client(), "", "https://api.freepi.ai/v1/chat/completions").await;
    assert!(!res.message.is_empty());
}
