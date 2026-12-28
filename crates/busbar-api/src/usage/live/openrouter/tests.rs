use super::*;
use crate::usage::live::testutil::{Mock, Reply, client, serve};

/// Serves the key body plus the credits reply on one host.
async fn openrouter(key: &'static str, credits: Option<&'static str>) -> (Mock, OpenRouterUrls) {
    let mock = serve(move |seen| match (seen.path.as_str(), credits) {
        ("/api/v1/key", _) => Reply::json(key),
        ("/api/v1/credits", Some(credits)) => Reply::json(credits),
        _ => Reply::status(500),
    })
    .await;
    let urls = OpenRouterUrls {
        key: format!("{}/api/v1/key", mock.url),
        credits: format!("{}/api/v1/credits", mock.url),
    };
    (mock, urls)
}

#[tokio::test]
async fn a_paid_key_shows_credits_budget_and_free_requests() {
    let (mock, urls) = openrouter(
        r#"{"data":{"is_free_tier":false,"effective_budget":{"limit_usd":20,"spend_usd":5,"resets_at":"2026-12-29T00:00:00Z"},"free_model_daily_requests":{"used":250,"limit":1000}}}"#,
        Some(r#"{"data":{"total_credits":50,"total_usage":12.5}}"#),
    )
    .await;
    let res = fetch_openrouter_usage(&client(), &urls, " sk-or ").await;
    assert_eq!((res.plan.as_str(), res.message.as_str()), ("OpenRouter", ""));
    for path in ["/api/v1/key", "/api/v1/credits"] {
        assert_eq!(mock.calls_to(path)[0].header("authorization"), "Bearer sk-or");
    }
    let credits = &res.quotas["Credits (USD)"];
    assert_eq!((credits["used"].as_f64(), credits["total"].as_f64()), (Some(12.5), Some(50.0)));
    assert_eq!(credits["remainingPercentage"].as_f64(), Some(75.0));
    let budget = &res.quotas["Budget (USD)"];
    assert_eq!((budget["used"].as_f64(), budget["total"].as_f64()), (Some(5.0), Some(20.0)));
    assert_eq!(budget["resetAt"], "2026-12-29T00:00:00Z");
    let free = &res.quotas["Free requests"];
    assert_eq!((free["used"].as_f64(), free["total"].as_f64()), (Some(250.0), Some(1000.0)));
    assert_eq!(free["resetAt"], next_utc_midnight());
}

#[tokio::test]
async fn a_free_key_shows_only_its_daily_requests() {
    let (mock, urls) = openrouter(
        r#"{"data":{"is_free_tier":true,"effective_budget":{"limit_usd":1},"free_model_daily_requests":{"used":3,"limit":50}}}"#,
        Some(r#"{"data":{"total_credits":0,"total_usage":0}}"#),
    )
    .await;
    let res = fetch_openrouter_usage(&client(), &urls, "k").await;
    assert_eq!(res.quotas.keys().collect::<Vec<_>>(), ["Free requests"]);
    assert!(mock.calls_to("/api/v1/credits").is_empty());
}

#[tokio::test]
async fn unreadable_credits_and_an_unlimited_budget_only_drop_their_rows() {
    let (_mock, urls) = openrouter(
        r#"{"data":{"is_free_tier":false,"effective_budget":{"limit_usd":null,"spend_usd":2},"free_model_daily_requests":{"used":1,"limit":1000}}}"#,
        None,
    )
    .await;
    let res = fetch_openrouter_usage(&client(), &urls, "k").await;
    assert_eq!(res.quotas.keys().collect::<Vec<_>>(), ["Free requests"]);
}

#[tokio::test]
async fn a_failing_key_says_why() {
    let message = async |reply: fn() -> Reply| {
        let mock = serve(move |_| reply()).await;
        let urls = OpenRouterUrls { key: mock.url.clone(), credits: mock.url.clone() };
        fetch_openrouter_usage(&client(), &urls, "k").await.message
    };
    assert_eq!(message(|| Reply::status(401)).await, "OpenRouter authentication failed. Check the API key.");
    assert!(message(|| Reply::status(502)).await.starts_with("OpenRouter usage API error (502)"));
    assert_eq!(message(|| Reply::json("{}")).await, "OpenRouter usage response was not JSON.");
    assert_eq!(
        message(|| Reply::json(r#"{"data":{"is_free_tier":true}}"#)).await,
        "OpenRouter connected. No quota data reported for this key."
    );
    let none = fetch_openrouter_usage(&client(), &OpenRouterUrls::default(), " ").await;
    assert_eq!(none.message, "OpenRouter API key not available. Add a key to view usage.");
}
