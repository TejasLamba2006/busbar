use super::*;
use crate::usage::live::testutil::{Mock, Reply, client, serve};

async fn server(status: u16, body: &'static str) -> Mock {
    serve(move |_| Reply::with_body(status, body)).await
}

// go: internal/handlers/dashboard/usage_opencode_zen_test.go::TestFetchOpenCodeZenUsage_MapsPeriods
#[tokio::test]
async fn maps_periods() {
    let mock = server(
        200,
        r#"{"usage":{"rolling":{"percent":12.5,"resetsAt":"2026-10-02T00:00:00Z"},"weekly":{"percent":"40","resetsAt":1788000000},"monthly":{"percent":7}}}"#,
    )
    .await;
    let res = fetch_opencode_zen_usage(
        &client(),
        &format!("{}/zen/v1/usage", mock.url),
        "sk-zen",
        "",
    )
    .await;
    assert_eq!(res.quotas.len(), 3, "{:?}", res.quotas);
    assert_eq!(res.plan, "OpenCode Zen");
    assert_eq!(mock.calls()[0].header("authorization"), "Bearer sk-zen");
    let rolling = &res.quotas["Rolling"];
    assert_eq!(rolling["used"].as_f64(), Some(12.5));
    assert_eq!(rolling["remaining"].as_f64(), Some(87.5));
    assert_eq!(rolling["total"].as_i64(), Some(100));
    assert_eq!(rolling["resetAt"], "2026-10-02T00:00:00Z");
    assert_eq!(res.quotas["Weekly"]["used"].as_f64(), Some(40.0));
    assert!(res.quotas.contains_key("Monthly"));
}

// go: internal/handlers/dashboard/usage_opencode_zen_test.go::TestFetchOpenCodeZenUsage_ClampsAndReports
#[tokio::test]
async fn clamps_and_reports() {
    let cases: [(&str, u16, &str, &str); 8] = [
        ("no key", 200, "{}", "API key not available"),
        ("unauthorized", 401, "{}", "authentication failed"),
        (
            "entitlement",
            403,
            r#"{"error":{"type":"EntitlementError"}}"#,
            "billing required",
        ),
        (
            "forbidden",
            403,
            r#"{"error":{"type":"Nope"}}"#,
            "access forbidden",
        ),
        ("server error", 502, "{}", "usage API error (502)"),
        (
            "no usage block",
            200,
            r#"{"ok":true}"#,
            "did not contain quota data",
        ),
        (
            "no usable periods",
            200,
            r#"{"usage":{"rolling":{}}}"#,
            "valid quota data",
        ),
        (
            "out of range percent",
            200,
            r#"{"usage":{"rolling":{"percent":150}}}"#,
            "",
        ),
    ];
    for (name, status, body, want) in cases {
        let mock = server(status, body).await;
        let key = if name == "no key" { "  " } else { "sk-zen" };
        let res =
            fetch_opencode_zen_usage(&client(), &format!("{}/zen/v1/usage", mock.url), key, "")
                .await;
        if want.is_empty() {
            assert_eq!(
                res.quotas["Rolling"]["used"].as_f64(),
                Some(100.0),
                "{name}"
            );
        } else {
            assert!(res.message.contains(want), "{name}: {}", res.message);
        }
    }
}

#[test]
fn usage_url_derives_from_chat_endpoints() {
    assert_eq!(
        usage_url_from_base("https://x.test/zen/v1/chat/completions"),
        "https://x.test/zen/v1/usage"
    );
    assert_eq!(
        usage_url_from_base("https://x.test/zen/v1/messages/"),
        "https://x.test/zen/v1/usage"
    );
    assert_eq!(usage_url_from_base("https://x.test/zen/v1"), "");
}
