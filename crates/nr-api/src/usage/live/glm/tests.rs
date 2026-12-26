use serde_json::json;

use super::*;
use crate::usage::live::testutil::{Mock, Reply, client, serve};

const CREDIT: &str = r#"{"code":200,"msg":"Operation successful","data":{"limits":[
    {"type":"CREDIT_LIMIT","unit":3,"number":5,"usage":2000,"percentage":25,"nextResetTime":1787905548392},
    {"type":"CREDIT_LIMIT","unit":6,"number":1,"percentage":10,"nextResetTime":1788492142997}],"level":"lite"},"success":true}"#;
const TOKENS: &str = r#"{"code":200,"data":{"limits":[{"type":"TOKENS_LIMIT","percentage":40,"nextResetTime":1787905548392}],"level":"standard"},"success":true}"#;

fn f(value: &serde_json::Value) -> Option<f64> {
    value.as_f64()
}

fn urls(mock: &Mock) -> GlmUrls {
    GlmUrls {
        quota_international: mock.url.clone(),
        quota_china: format!("{}/cn-quota", mock.url),
        reset_list: format!("{}/api/biz/customer-package-reset/list", mock.url),
        reset_use: format!("{}/api/biz/customer-package-reset/use", mock.url),
    }
}

fn parse(raw: &str) -> UsageResult {
    parse_glm_quota_response(
        serde_json::from_str::<serde_json::Value>(raw)
            .unwrap()
            .as_object(),
    )
}

// go: internal/handlers/dashboard/usage_glm_test.go::TestGLMUsage_ParseAndFetch
#[tokio::test]
async fn parse_and_fetch() {
    let res = parse(CREDIT);
    assert_eq!(res.plan, "Lite");
    let session = &res.quotas["Session (5h)"];
    assert_eq!(
        (f(&session["used"]), f(&session["remaining"])),
        (Some(25.0), Some(75.0))
    );
    let weekly = &res.quotas["Weekly (7d)"];
    assert_eq!(
        (f(&weekly["used"]), f(&weekly["remaining"])),
        (Some(10.0), Some(90.0))
    );
    assert_eq!(session["resetAt"], "2026-08-28T08:25:48.392Z");

    let res = parse(TOKENS);
    assert_eq!(res.plan, "Standard");
    assert_eq!(
        (
            f(&res.quotas["Tokens"]["used"]),
            f(&res.quotas["Tokens"]["remaining"])
        ),
        (Some(40.0), Some(60.0))
    );

    // Live fetch: bearer header, 401 message, missing key, China URL, dispatch.
    let mock = serve(|seen| match seen.path.as_str() {
        "/cn-quota" => Reply::json(CREDIT),
        "/api/biz/customer-package-reset/list" => Reply::status(500),
        _ => Reply::json(CREDIT),
    })
    .await;
    let c = client();
    let res = fetch_glm_usage(&c, &urls(&mock), "glm", "test-token-123").await;
    assert_eq!(
        mock.calls()[0].header("authorization"),
        "Bearer test-token-123"
    );
    assert_eq!(res.plan, "Lite");
    let _ = fetch_glm_usage(&c, &urls(&mock), "glm-cn", "test-key").await;
    assert!(mock.calls().iter().any(|seen| seen.path == "/cn-quota"));

    let unauthorized = serve(|_| Reply::status(401)).await;
    let res = fetch_glm_usage(&c, &urls(&unauthorized), "glm", "bad-key").await;
    assert_eq!(res.message, "GLM API key invalid or expired.");
    assert_eq!(
        fetch_glm_usage(&c, &urls(&mock), "glm", "").await.message,
        "GLM API key not available."
    );
}

// go: internal/handlers/dashboard/usage_glm_reset_test.go::TestParseGLMResetExpireTime
#[test]
fn parse_reset_expire_time_cases() {
    for (input, want) in [
        ("2026-12-31T23:59:59Z", Some("2026-12-31T23:59:59Z")),
        ("2026-12-31T23:59:59+08:00", Some("2026-12-31T15:59:59Z")),
        ("2026-12-31 23:59:59", Some("2026-12-31T15:59:59Z")),
        ("2026-12-31", Some("2026-12-30T16:00:00Z")),
        ("", None),
        ("not-a-date", None),
    ] {
        let got = parse_reset_expire_time(Some(&json!(input))).map(|(text, _)| text);
        assert_eq!(got.as_deref(), want, "{input}");
    }
}

fn wrap(data: serde_json::Value) -> Obj {
    json!({"success": true, "code": 200, "data": data})
        .as_object()
        .cloned()
        .unwrap()
}

fn cards_of(input: serde_json::Value) -> serde_json::Value {
    parse_glm_reset_cards_response(Some(&wrap(input))).unwrap()
}

// go: internal/handlers/dashboard/usage_glm_reset_test.go::TestParseGLMResetCardsResponse
#[test]
fn parse_reset_cards_response_cases() {
    let standard = cards_of(json!({
        "fiveHourResets": [{"recordId":"card-1","available":true,"expireTime":"2099-12-31 23:59:59"}],
        "weekResets": [{"recordId":"card-2","available":true,"expireTime":"2099-12-31T23:59:59Z"}],
    }));
    assert_eq!(standard["availableCount"], 2);
    assert_eq!(standard["cards"][0]["recordId"], "card-1");
    assert_eq!(standard["cards"][0]["type"], "FIVE_HOUR");

    let unavailable = cards_of(json!({"fiveHourResets":[
        {"recordId":"card-1","available":true,"expireTime":"2099-12-31 23:59:59"},
        {"recordId":"card-2","available":false,"expireTime":"2099-12-31 23:59:59"}]}));
    assert_eq!(unavailable["availableCount"], 1);

    let no_id = cards_of(json!({"fiveHourResets":[
        {"recordId":"","available":true,"expireTime":"2099-12-31 23:59:59"},
        {"recordId":"card-1","available":true,"expireTime":"2099-12-31 23:59:59"}]}));
    assert_eq!(no_id["cards"][0]["recordId"], "card-1");
    assert_eq!(no_id["availableCount"], 1);

    let bad_expiry = cards_of(json!({"fiveHourResets":[
        {"recordId":"card-1","available":true,"expireTime":"invalid"},
        {"recordId":"card-2","available":true,"expireTime":"2099-12-31 23:59:59"}]}));
    assert_eq!(bad_expiry["cards"][0]["recordId"], "card-2");

    let sorted = cards_of(json!({"fiveHourResets":[
        {"recordId":"card-later","available":true,"expireTime":"2099-12-31 23:59:59"},
        {"recordId":"card-sooner","available":true,"expireTime":"2098-12-31 23:59:59"}]}));
    assert_eq!(sorted["cards"][0]["recordId"], "card-sooner");
    assert_eq!(sorted["availableCount"], 2);

    let numeric = cards_of(
        json!({"fiveHourResets":[{"recordId":12345,"available":true,"expireTime":"2099-12-31 23:59:59"}]}),
    );
    assert_eq!(numeric["cards"][0]["recordId"], "12345");
}

// go: internal/handlers/dashboard/usage_glm_reset_test.go::TestParseGLMResetCardsResponse_MissingRecordID
#[test]
fn parse_reset_cards_missing_record_id() {
    for (name, item, want) in [
        (
            "missing",
            json!({"available":true,"expireTime":"2099-12-31 23:59:59"}),
            0,
        ),
        (
            "null",
            json!({"recordId":null,"available":true,"expireTime":"2099-12-31 23:59:59"}),
            0,
        ),
        (
            "empty",
            json!({"recordId":"","available":true,"expireTime":"2099-12-31 23:59:59"}),
            0,
        ),
        (
            "valid",
            json!({"recordId":"valid-card","available":true,"expireTime":"2099-12-31 23:59:59"}),
            1,
        ),
    ] {
        let result = cards_of(json!({"fiveHourResets": [item]}));
        assert_eq!(result["availableCount"], want, "{name}");
    }
}

// go: internal/handlers/dashboard/usage_glm_reset_test.go::TestParseGLMResetCardsResponse_LargeNumericRecordID
#[test]
fn parse_reset_cards_large_numeric_record_id() {
    let result = cards_of(json!({"fiveHourResets":[
        {"recordId": 1735689600000.0_f64, "available": true, "expireTime": "2099-12-31 23:59:59"}]}));
    assert_eq!(result["availableCount"], 1);
    assert_eq!(result["cards"][0]["recordId"], "1735689600000");
}

// go: internal/handlers/dashboard/usage_glm_reset_test.go::TestFetchGLMResetCards_Integration
#[tokio::test]
async fn fetch_reset_cards_integration() {
    let mock = serve(|seen| {
        if seen.path == "/api/biz/customer-package-reset/list" && seen.query == "targetType=PERSONAL" {
            if seen.header("authorization") != "Bearer test-token" {
                return Reply::status(401);
            }
            Reply::json(
                r#"{"success":true,"code":200,"data":{"fiveHourResets":[
                    {"recordId":"fh-1","available":true,"expireTime":"2099-12-31 23:59:59"},
                    {"recordId":"fh-2","available":false,"expireTime":"2099-12-31 23:59:59"}],
                    "weekResets":[{"recordId":"wk-1","available":true,"expireTime":"2099-01-15T23:59:59Z"}]}}"#,
            )
        } else {
            Reply::status(404)
        }
    })
    .await;
    let result = fetch_glm_reset_cards(
        &client(),
        &format!("{}/api/biz/customer-package-reset/list", mock.url),
        "test-token",
    )
    .await
    .unwrap();
    assert_eq!(result["availableCount"], 2);
    assert_eq!(result["cards"].as_array().unwrap().len(), 2);
}
