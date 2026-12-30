use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use serde_json::Value;
use tower::ServiceExt;

use super::guardrails_prompts::validate_guardrail_config;
use crate::{ApiState, admin};

fn state() -> (tempfile::TempDir, ApiState) {
    let dir = tempfile::tempdir().unwrap();
    let db = busbar_db::Db::open(dir.path().join("api.sqlite")).unwrap();
    busbar_db::schema::ensure_core_schema(&db).unwrap();
    let repo = std::sync::Arc::new(busbar_db::repo::Repo::new(db.clone()));
    let auth = busbar_auth::AuthState {
        repo: repo.clone(),
        jwt_secret: std::sync::Arc::from("secret"),
        cli_token: std::sync::Arc::from("cli"),
        initial_password: None,
    };
    let chat_db = busbar_db::Db::open(dir.path().join("chat.sqlite")).unwrap();
    let chat_repo = std::sync::Arc::new(busbar_db::repo::Repo::new(chat_db.clone()));
    let state = ApiState::from(crate::ApiParts {
        config: std::sync::Arc::new(busbar_core::config::Config::isolated()),
        db,
        repo,
        auth,
        http: reqwest::Client::new(),
        token_refresher: std::sync::Arc::new(busbar_auth::token_refresh::NoRefresher),
        process_runner: crate::system::process::default_runner(),
        chat: busbar_chat::ChatState::new(chat_db, chat_repo),
        console_log: crate::system::install_console_log(),
        shutdown: tokio::sync::broadcast::channel(1).0,
        draining: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
    });
    (dir, state)
}

async fn request(state: &ApiState, method: &str, uri: &str, body: &str) -> (StatusCode, Value) {
    let response = admin::dashboard_routes()
        .with_state(state.clone())
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .header("content-type", "application/json")
                .body(Body::from(body.to_owned()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

// go: internal/handlers/dashboard/guardrails_test.go::TestValidateGuardrailConfig_AcceptsCustomPatterns
#[test]
fn guardrail_config_accepts_and_rejects_custom_patterns() {
    for (config, valid) in [
        (
            r#"{"action":"block","customPatterns":[{"name":"proj","regex":"PROJ-[0-9]+"}]}"#,
            true,
        ),
        (
            r#"{"action":"mask","detectors":["custom"],"customPatterns":[{"name":"ssn","regex":"\\d{3}-\\d{2}-\\d{4}","replacement":"[SSN]"}]}"#,
            true,
        ),
        (
            r#"{"action":"block","customPatterns":[{"name":"broken","regex":"[invalid("}]}"#,
            false,
        ),
        (
            r#"{"action":"block","customPatterns":[{"name":"empty","regex":"   "}]}"#,
            false,
        ),
        (r#"{"action":"block"}"#, false),
        (r#"{"action":"mask","detectors":["secrets"]}"#, true),
        (r#"{"action":"mask","detectors":["credentials"]}"#, false),
    ] {
        let result = validate_guardrail_config(&Value::String(config.to_owned()));
        assert_eq!(result.is_ok(), valid, "{config}");
    }
}

// go: internal/handlers/dashboard/guardrails_test.go::TestHandleCreateGuardrailPolicy_ValidatesCustomPatterns
#[tokio::test]
async fn guardrail_policy_create_keeps_config_and_rejects_bad_json() {
    let (_dir, state) = state();
    let (status, created) = request(&state, "POST", "/api/guardrails/policies", r#"{"name":"Project Codes","scope":"global","config":"{\"action\":\"block\",\"customPatterns\":[{\"name\":\"proj\",\"regex\":\"PROJ-[0-9]+\"}]}"}"#).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        created["config"]["customPatterns"][0]["regex"],
        "PROJ-[0-9]+"
    );
    let (status, _) = request(&state, "POST", "/api/guardrails/policies", "{").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

// go: internal/handlers/dashboard/guardrails_test.go::TestHandleUpdateGuardrailPolicy
#[tokio::test]
async fn guardrail_policy_update_preserves_row_identity_and_enabled_state() {
    let (_dir, state) = state();
    let (status, seeded) = request(&state, "POST", "/api/guardrails/policies", r#"{"name":"Old name","scope":"global","config":"{\"action\":\"log_only\",\"detectors\":[\"pii\"]}"}"#).await;
    assert_eq!(status, StatusCode::OK);
    let id = seeded["id"].as_str().unwrap();
    // updates in place, keeps id and created_at
    let (status, updated) = request(&state, "PUT", &format!("/api/guardrails/policies/{id}"), r#"{"name":"New name","scope":"global","config":"{\"action\":\"block\",\"detectors\":[\"pii\",\"injection\"]}"}"#).await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["id"], id);
    assert_eq!(updated["name"], "New name");
    assert_eq!(updated["createdAt"], seeded["createdAt"], "createdAt must be unchanged");
    assert!(updated["updatedAt"].as_str() >= seeded["updatedAt"].as_str(), "updatedAt moved backwards");
    let (status, listed) = request(&state, "GET", "/api/guardrails/policies?scope=global", "").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed.as_array().map(Vec::len), Some(1), "no duplicate row: {listed}");
    // preserves enabled state from payload
    let (status, updated) = request(&state, "PUT", &format!("/api/guardrails/policies/{id}"), r#"{"name":"New name","scope":"global","enabled":false,"config":"{\"action\":\"block\",\"detectors\":[\"pii\"]}"}"#).await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["enabled"], false);
    // invalid payloads rejected
    for (name, body) in [
        ("missing name", r#"{"scope":"global","config":"{\"action\":\"allow\"}"}"#),
        ("broken config", r#"{"name":"X","scope":"global","config":"{\"action\":\"block\",\"customPatterns\":[{\"name\":\"b\",\"regex\":\"[unclosed\"}]}"}"#),
        ("bad scope", r#"{"name":"X","scope":"galaxy","config":"{\"action\":\"allow\"}"}"#),
    ] {
        let (status, response) = request(&state, "PUT", &format!("/api/guardrails/policies/{id}"), body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{name}: {response}");
    }
    let (status, _) = request(
        &state,
        "PUT",
        "/api/guardrails/policies/ghost",
        r#"{"name":"Ghost","scope":"global","config":"{\"action\":\"allow\"}"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = request(
        &state,
        "PUT",
        "/api/guardrails/policies/ghost",
        "{\"name\":\"Ghost\",\"scope\":\"global\",\"config\":\"{\\\"action\\\":\\\"block\\\",\\\"detectors\\\":[\\\"pii\\\"]}\"}",
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

// go: internal/handlers/dashboard/guardrails_test.go::TestHandleGuardrailStats
#[tokio::test]
async fn guardrail_stats_default_and_query_bounds_match_go() {
    let (_dir, state) = state();
    for detector in ["injection", "injection", "pii"] {
        state
            .repo
            .insert_guardrail_log(&busbar_db::repo::GuardrailLog {
                id: String::new(),
                tenant_id: String::new(),
                request_id: String::new(),
                api_key_id: String::new(),
                provider: String::new(),
                model: String::new(),
                chain_id: String::new(),
                detector: detector.into(),
                direction: "inbound".into(),
                action: "block".into(),
                severity: String::new(),
                reason: String::new(),
                findings: String::new(),
                created_at: String::new(),
            })
            .unwrap();
    }
    let (status, payload) = request(&state, "GET", "/api/guardrails/stats", "").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(payload["days"], 14);
    assert_eq!(payload["totals"]["injection"], 2);
    assert_eq!(payload["totals"]["pii"], 1);
    for (query, expected) in [("30", 30), ("0", 1), ("-5", 1), ("1000", 90), ("abc", 14)] {
        let (status, payload) = request(
            &state,
            "GET",
            &format!("/api/guardrails/stats?days={query}"),
            "",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(payload["days"], expected);
    }
}
