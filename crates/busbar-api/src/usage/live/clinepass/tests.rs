use super::*;
use crate::usage::live::testutil::{Mock, Reply, client, serve};

async fn server(status: u16, body: &'static str) -> Mock {
    serve(move |_| Reply::with_body(status, body)).await
}

fn num(row: &Value, key: &str) -> f64 {
    row[key].as_f64().unwrap_or(f64::NAN)
}

// go: internal/handlers/dashboard/usage_clinepass_test.go::TestFetchClinePassUsage_MapsThreeWindows
#[tokio::test]
async fn maps_three_windows() {
    let mock = server(
        200,
        r#"{"success":true,"data":{"limits":[
            {"type":"monthly","percentUsed":7,"resetsAt":"2026-12-01T00:00:00Z"},
            {"type":"five_hour","percentUsed":25,"resetsAt":1788000000},
            {"type":"weekly","percentUsed":"40.5","resetsAt":"2026-11-20T00:00:00Z"},
            {"type":"unknown_window","percentUsed":99}]}}"#,
    )
    .await;
    let res = fetch_clinepass_usage(&client(), &mock.url, "", "clp_live_key").await;
    assert_eq!(res.plan, "ClinePass");
    assert_eq!(res.message, "");
    assert_eq!(res.quotas.len(), 3, "{:?}", res.quotas);
    let seen = &mock.calls()[0];
    assert_eq!(seen.header("authorization"), "Bearer clp_live_key");
    assert_eq!(
        seen.header("x-client-type"),
        "",
        "an API key must not carry Cline identity headers"
    );
    let five = &res.quotas["Session (5h)"];
    assert_eq!(
        (
            num(five, "used"),
            num(five, "remaining"),
            num(five, "total")
        ),
        (25.0, 75.0, 100.0)
    );
    assert!(!five["resetAt"].is_null());
    assert_eq!(num(&res.quotas["Weekly (7d)"], "used"), 40.5);
    assert!(res.quotas.contains_key("Monthly"));
}

// go: internal/handlers/dashboard/usage_clinepass_test.go::TestFetchClinePassUsage_OAuthUsesWorkOSIdentity
#[tokio::test]
async fn oauth_uses_workos_identity() {
    let mock = server(
        200,
        r#"{"data":{"limits":[{"type":"five_hour","percentUsed":140}]}}"#,
    )
    .await;
    let jwt = "eyJhbGciOiJSUzI1NiJ9.eyJzdWIiOiIxIn0.sig";
    let res = fetch_clinepass_usage(&client(), &mock.url, jwt, "").await;
    assert_eq!(res.quotas.len(), 1);
    let seen = &mock.calls()[0];
    assert_eq!(seen.header("authorization"), format!("Bearer workos:{jwt}"));
    assert_eq!(seen.header("x-client-type"), "9router");
    let five = &res.quotas["Session (5h)"];
    assert_eq!((num(five, "used"), num(five, "remaining")), (100.0, 0.0));
}

// go: internal/handlers/dashboard/usage_clinepass_test.go::TestFetchClinePassUsage_Failures
#[tokio::test]
async fn failures() {
    let c = client();
    let res = fetch_clinepass_usage(&c, "http://unused", " ", " ").await;
    assert!(res.message.contains("not available"), "{}", res.message);
    let rejected = server(403, r#"{"error":"nope"}"#).await;
    let res = fetch_clinepass_usage(&c, &rejected.url, "", "clp_bad").await;
    assert!(
        res.plan == "ClinePass" && res.message.contains("re-authorize"),
        "{res:?}"
    );
    let empty = server(200, r#"{"success":true,"data":{"limits":[]}}"#).await;
    let res = fetch_clinepass_usage(&c, &empty.url, "", "clp_ok").await;
    assert!(
        res.plan == "ClinePass" && res.message.contains("No usage limits"),
        "{res:?}"
    );
}
