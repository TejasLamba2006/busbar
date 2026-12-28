use axum::{body::{Body, to_bytes}, http::{Request, StatusCode}};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::tests::test_state;
use crate::{ApiState, providers};

fn create_antigravity_connection(state: &ApiState, probe_url: &str) {
    state.repo.create_provider_connection(
        "conn-antigravity-tos",
        "antigravity",
        "oauth",
        "Antigravity",
        None,
        &busbar_db::repo::Obj::from_iter([
            ("accessToken".into(), json!("access-token")),
            ("expiresAt".into(), json!("2099-01-01T00:00:00Z")),
            ("providerSpecificData".into(), json!({"projectId":"project-1", "probeUrl":probe_url})),
        ]),
    ).unwrap();
}

async fn post_test(state: &ApiState) -> (StatusCode, Value) {
    let response = providers::dashboard_routes()
        .with_state(state.clone())
        .oneshot(Request::builder()
            .method("POST")
            .uri("/api/providers/conn-antigravity-tos/test")
            .body(Body::empty()).unwrap())
        .await.unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&body).unwrap())
}

// go: internal/handlers/dashboard/connection_probe_tos_test.go::TestTestConnection_AntigravityTOSBanCapturesAppealURL
#[tokio::test]
async fn antigravity_tos_probe_persists_redacted_appeal_url() {
    let (_file, state) = test_state();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, axum::Router::new().fallback(|| async {
            (
                StatusCode::FORBIDDEN,
                r#"{"error":{"status":"PERMISSION_DENIED","message":"This account was disabled; appeal https://forms.gle/secret-token","details":[{"reason":"TOS_VIOLATION","domain":"cloudcode-pa.googleapis.com","metadata":{"appeal_url":"https://forms.gle/secret-token"}}]}}"#,
            )
        })).await.unwrap();
    });
    create_antigravity_connection(&state, &format!("http://{address}/loadCodeAssist"));
    let (status, body) = post_test(&state).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["valid"], false);
    assert_eq!(body["error"], "This account was disabled; appeal [verification-url]");
    server.abort();
    let connection = state.repo.get_provider_connection_by_id("conn-antigravity-tos").unwrap().unwrap();
    let stored: Value = serde_json::from_str(&connection.data).unwrap();
    assert_eq!(stored["providerSpecificData"]["verificationUrl"], "https://forms.gle/secret-token");
    assert_eq!(stored["lastError"], "This account was disabled; appeal [verification-url]");
    assert!(!stored["lastError"].as_str().unwrap().contains("https://forms.gle/secret-token"));
}
