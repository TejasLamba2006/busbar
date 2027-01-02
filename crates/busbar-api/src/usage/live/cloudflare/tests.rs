use serde_json::{Value, json};

use super::*;
use crate::usage::live::testutil::{Reply, client, serve};

fn groups(rows: Value) -> String {
    json!({"data":{"viewer":{"accounts":[{"aiInferenceAdaptiveGroups": rows}]}}}).to_string()
}

fn psd(value: Value) -> Obj {
    value.as_object().cloned().unwrap()
}

// go: internal/handlers/dashboard/usage_cloudflare_test.go::TestFetchCloudflareAiUsageSuccess
#[tokio::test]
async fn success() {
    let body = groups(json!([
        {"count": 7, "sum": {"totalNeurons": 1200}},
        {"count": 5, "sum": {"totalNeurons": 321}},
    ]));
    let mock = serve(move |_| Reply::json(&body)).await;
    let res = fetch_cloudflare_ai_usage(
        &client(),
        &mock.url,
        " cf-token ",
        &psd(json!({"accountId":" acct-123 "})),
    )
    .await;
    assert_eq!(res.message, "");
    let seen = &mock.calls()[0];
    assert_eq!(seen.header("authorization"), "Bearer cf-token");
    let body = seen.json();
    let query = body["query"].as_str().unwrap();
    assert!(query.contains("aiInferenceAdaptiveGroups") && query.contains("totalNeurons"));
    assert!(!query.contains("acct-123"), "account id must be a variable");
    assert_eq!(body["variables"]["accountTag"], "acct-123");
    assert_eq!(
        body["variables"]["since"],
        Utc::now().format("%Y-%m-%d").to_string()
    );
    let neurons = &res.quotas["neurons"];
    assert_eq!(neurons["used"].as_f64(), Some(1521.0));
    assert_eq!(neurons["total"].as_f64(), Some(10000.0));
    assert!(neurons.get("remaining").is_none());
    assert_eq!(neurons["remainingPercentage"].as_f64(), Some(84.79));
    assert_eq!(neurons["unlimited"], false);
    assert_eq!(neurons["name"], "Neurons (daily)");
    let reset_at = neurons["resetAt"].as_str().unwrap().to_owned();
    let want = (Utc::now() + Duration::days(1))
        .format("%Y-%m-%dT00:00:00Z")
        .to_string();
    assert_eq!(reset_at, want);
    let requests = &res.quotas["requests"];
    assert_eq!(requests["used"].as_f64(), Some(12.0));
    assert_eq!(requests["unlimited"], true);
    assert_eq!(requests["limitUnknown"], true);
    assert!(res.plan.contains("best-effort"));
    assert_eq!(res.extra["resetDate"], reset_at);
}

// go: internal/handlers/dashboard/usage_cloudflare_test.go::TestFetchCloudflareAiUsageMissingCredentials
#[tokio::test]
async fn missing_credentials() {
    let mock = serve(|_| Reply::status(200)).await;
    let c = client();
    let no_account = fetch_cloudflare_ai_usage(&c, &mock.url, "token", &Obj::new()).await;
    assert!(
        no_account.message.contains("Account ID missing"),
        "{}",
        no_account.message
    );
    let no_token =
        fetch_cloudflare_ai_usage(&c, &mock.url, "", &psd(json!({"accountId":"acct"}))).await;
    assert!(
        no_token.message.contains("API token not available"),
        "{}",
        no_token.message
    );
    assert!(
        mock.calls().is_empty(),
        "no network calls with missing credentials"
    );
}

// go: internal/handlers/dashboard/usage_cloudflare_test.go::TestFetchCloudflareAiUsageAuthFailures
#[tokio::test]
async fn auth_failures() {
    for status in [401, 403] {
        let mock = serve(move |_| Reply::status(status)).await;
        let res = fetch_cloudflare_ai_usage(
            &client(),
            &mock.url,
            "token",
            &psd(json!({"accountId":"acct"})),
        )
        .await;
        assert_eq!(res.message, PERMISSION_MESSAGE);
    }
}

// go: internal/handlers/dashboard/usage_cloudflare_test.go::TestFetchCloudflareAiUsageGraphQLErrors
#[tokio::test]
async fn graphql_errors() {
    let auth =
        serve(|_| Reply::json(r#"{"errors":[{"message":"Not authorized to access analytics"}]}"#))
            .await;
    let res = fetch_cloudflare_ai_usage(
        &client(),
        &auth.url,
        "token",
        &psd(json!({"accountId":"acct"})),
    )
    .await;
    assert_eq!(res.message, PERMISSION_MESSAGE);
    let other =
        serve(|_| Reply::json(r#"{"errors":[{"message":"dataset temporarily unavailable"}]}"#))
            .await;
    let res = fetch_cloudflare_ai_usage(
        &client(),
        &other.url,
        "token",
        &psd(json!({"accountId":"acct"})),
    )
    .await;
    assert!(
        res.message.contains("dataset temporarily unavailable"),
        "{}",
        res.message
    );
}

// go: internal/handlers/dashboard/usage_cloudflare_test.go::TestFetchCloudflareAiUsageLimitOverride
#[tokio::test]
async fn limit_override() {
    let body = groups(json!([{"count": 1, "sum": {"totalNeurons": 250}}]));
    let mock = serve(move |_| Reply::json(&body)).await;
    let res = fetch_cloudflare_ai_usage(
        &client(),
        &mock.url,
        "token",
        &psd(json!({"accountId":"acct","dailyNeuronLimit":2000})),
    )
    .await;
    let neurons = &res.quotas["neurons"];
    assert_eq!(neurons["total"].as_f64(), Some(2000.0));
    assert_eq!(neurons["remainingPercentage"].as_f64(), Some(87.5));
    assert!(res.plan.contains("2,000 neurons/day"), "{}", res.plan);
}
