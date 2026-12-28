use axum::http::StatusCode;
use serde_json::json;

use super::super::test_support::{call, test_state};

// go: internal/handlers/dashboard/blocked_ips_test.go::TestHandleBlockedIPsRoutes
#[tokio::test]
async fn api2_blocked_ips_routes() {
    let (_file, state) = test_state();
    let (status, empty) = call(&state, "GET", "/api/blocked-ips", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(empty["blocked"], json!([]));

    let payload = json!({"ip":"203.0.113.19","country":"US","reason":"scraping"});
    let (status, created) = call(&state, "POST", "/api/blocked-ips", Some(&payload.to_string())).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["ip"], "203.0.113.19");
    assert_eq!(created["country"], "US");
    assert_eq!(created["reason"], "scraping");

    let (status, listed) = call(&state, "GET", "/api/blocked-ips", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed["blocked"].as_array().unwrap().len(), 1);
    assert_eq!(listed["blocked"][0]["ip"], "203.0.113.19");

    let (status, removed) = call(&state, "DELETE", "/api/blocked-ips?ip=203.0.113.19", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(removed["unblocked"], "203.0.113.19");
}
