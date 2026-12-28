use super::*;
use crate::usage::live::testutil::{Mock, Reply, client, serve};

async fn server(status: u16, body: &'static str) -> (Mock, Endpoints) {
    let mock = serve(move |seen| {
        if seen.path == "/usage" {
            Reply::with_body(status, body)
        } else {
            Reply::status(404)
        }
    })
    .await;
    let endpoints = Endpoints {
        usage: format!("{}/usage", mock.url),
        subscription: format!("{}/subscription", mock.url),
        ..Endpoints::default()
    };
    (mock, endpoints)
}

fn num(row: &Value, key: &str) -> f64 {
    row[key].as_f64().unwrap_or(f64::NAN)
}

// go: internal/handlers/dashboard/usage_codex_test.go::TestFetchCodexUsage_RendersBothWindows
#[tokio::test]
async fn renders_both_windows() {
    let (mock, endpoints) = server(
        200,
        r#"{"plan_type":"plus","rate_limit":{"primary_window":{"used_percent":65,"reset_at":1712345678},
            "secondary_window":{"used_percent":100,"reset_at":1712432078}},"rate_limit_reset_credits":{"available_count":2}}"#,
    )
    .await;
    let res = fetch_codex_usage_for(&client(), &endpoints, "tok", "").await;
    assert_eq!(res.message, "");
    assert_eq!(res.plan, "plus");
    assert_eq!(res.quotas.len(), 2, "{:?}", res.quotas);
    assert_eq!(
        mock.calls_to("/usage")[0].header("authorization"),
        "Bearer tok"
    );
    let session = &res.quotas["session"];
    assert_eq!(
        (
            num(session, "used"),
            num(session, "remaining"),
            num(session, "total")
        ),
        (65.0, 35.0, 100.0)
    );
    assert_eq!(session["resetAt"], "2024-04-05T19:34:38Z");
    let weekly = &res.quotas["weekly"];
    assert_eq!(
        (num(weekly, "used"), num(weekly, "remaining")),
        (100.0, 0.0)
    );
    assert_eq!(res.extra["resetCredits"]["availableCount"], 2);
}

// go: internal/handlers/dashboard/usage_codex_test.go::TestFetchCodexUsage_OmitsAbsentWindow
#[tokio::test]
async fn omits_absent_window() {
    let (_mock, endpoints) = server(
        200,
        r#"{"rate_limit":{"primary_window":{"used_percent":0}}}"#,
    )
    .await;
    let res = fetch_codex_usage_for(&client(), &endpoints, "tok", "").await;
    assert!(!res.quotas.contains_key("weekly"), "{:?}", res.quotas);
    assert!(res.quotas.contains_key("session"));
}

// go: internal/handlers/dashboard/usage_codex_test.go::TestFetchCodexUsage_Non2xxIsBareMessage
#[tokio::test]
async fn non_2xx_is_bare_message() {
    let (_mock, endpoints) = server(503, "{}").await;
    let res = fetch_codex_usage_for(&client(), &endpoints, "tok", "").await;
    assert!(res.bare);
    assert!(
        res.message.contains("temporarily unavailable (503)"),
        "{}",
        res.message
    );
    assert!(res.to_response().get("quotas").is_none());
}

// go: internal/handlers/dashboard/usage_codex_test.go::TestFetchCodexUsage_NoWindows
#[tokio::test]
async fn no_windows() {
    let (_mock, endpoints) = server(200, r#"{"plan_type":"pro","rate_limit":{}}"#).await;
    let res = fetch_codex_usage_for(&client(), &endpoints, "tok", "").await;
    assert!(!res.message.is_empty());
    assert!(res.quotas.is_empty());
}

// go: internal/handlers/dashboard/usage_codex_test.go::TestFetchCodexUsage_RequiresToken
#[tokio::test]
async fn requires_token() {
    let res = fetch_codex_usage_for(&client(), &Endpoints::default(), "", "").await;
    assert!(!res.message.is_empty());
}

// go: internal/handlers/dashboard/usage_codex_test.go::TestFetchProviderUsage_DispatchesCodex
#[tokio::test]
async fn dispatches_codex() {
    let (_mock, endpoints) = server(
        200,
        r#"{"rate_limit":{"primary_window":{"used_percent":1}}}"#,
    )
    .await;
    let all = crate::usage::live::Endpoints {
        codex: endpoints,
        ..Default::default()
    };
    let res = crate::usage::live::fetch_provider_usage(
        &client(),
        &all,
        "codex",
        &json!({"accessToken": "tok", "apiKey": "tok"}),
    )
    .await
    .expect("codex handled");
    assert!(res.quotas.contains_key("session"), "{:?}", res.quotas);
}

// go: internal/handlers/dashboard/usage_codex_test.go::TestFetchCodexUsage_KeepsResetCreditsWhenNoWindowsParse
#[tokio::test]
async fn keeps_reset_credits_when_no_windows_parse() {
    let (_mock, endpoints) = server(
        200,
        r#"{"plan_type":"plus","rate_limit_reset_credits":{"available_count":3}}"#,
    )
    .await;
    let res = fetch_codex_usage_for(&client(), &endpoints, "tok", "").await;
    assert!(res.quotas.is_empty());
    assert_eq!(res.extra["resetCredits"]["availableCount"], 3);
}
