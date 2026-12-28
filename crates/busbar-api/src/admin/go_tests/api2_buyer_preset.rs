use super::super::test_support::{call, test_state};
use axum::http::StatusCode;
use serde_json::json;

// go: internal/handlers/dashboard/apikeys_preset_test.go::TestIssueBuyerKeyPresetInOneRequest
#[tokio::test]
async fn api2_issue_buyer_key_preset_in_one_request() {
    let (_file, state) = test_state();
    state
        .repo
        .update_settings_raw(json!({"requireLogin":false}).as_object().unwrap())
        .unwrap();
    let (status, created) = call(
        &state,
        "POST",
        "/api/keys",
        Some(r#"{"name":"buyer-acme"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let id = created["id"].as_str().unwrap();
    let request = json!({
        "rateLimitRpm":60,"tokenQuota":0,"queueTimeoutMs":0,"expiresAt":"2026-12-19T12:00:00Z",
        "metadata":"{\"customerId\":\"buyer-acme\",\"notes\":\"chat-only, $10/month\",\"priceCents\":1000,\"billingCycle\":\"monthly\"}",
        "name":"buyer-acme","limitMicros":10000000,"limitTokens":0,"budgetPeriod":"monthly","hardCutoff":true
    });
    let (status, body) = call(
        &state,
        "PUT",
        &format!("/api/keys/{id}"),
        Some(&request.to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = call(
        &state,
        "PUT",
        &format!("/api/keys/{id}/models"),
        Some(r#"{"models":["*/deepseek-chat","*/claude-sonnet*"]}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let key = state.repo.get_api_key_by_id(id).unwrap().unwrap();
    assert_eq!(key.extra["limitMicros"], 10000000);
    assert_eq!(key.extra["budgetPeriod"], "monthly");
    assert_eq!(key.extra["hardCutoff"], true);
    assert_eq!(key.extra["expiresAt"], "2026-12-19T12:00:00Z");
    assert_eq!(key.extra["metadata"], request["metadata"]);
    let allowed = state.repo.get_allowed_models(id).unwrap();
    assert!(!allowed.is_empty());
    let (status, response) = call(&state, "GET", &format!("/api/keys/{id}/models"), None).await;
    assert_eq!(status, StatusCode::OK);
    let listed: Vec<String> = serde_json::from_value(response["models"].clone()).unwrap();
    assert_eq!(listed, allowed);
}
