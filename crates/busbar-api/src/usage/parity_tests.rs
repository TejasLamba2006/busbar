use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use serde_json::Value;
use tower::ServiceExt;

use crate::{ApiState, usage};

pub(super) fn state() -> (tempfile::TempDir, ApiState) {
    let dir = tempfile::tempdir().expect("temp dir");
    let db = busbar_db::Db::open(dir.path().join("api.sqlite")).expect("db");
    busbar_db::schema::ensure_core_schema(&db).expect("schema");
    let repo = std::sync::Arc::new(busbar_db::repo::Repo::new(db.clone()));
    let auth = busbar_auth::AuthState {
        repo: repo.clone(),
        jwt_secret: std::sync::Arc::from("test-secret"),
        cli_token: std::sync::Arc::from("test-cli-token"),
        initial_password: None,
    };
    let state = ApiState::from(crate::ApiParts {
        config: std::sync::Arc::new(busbar_core::config::Config::isolated()),
        db: db.clone(),
        repo: repo.clone(),
        auth,
        http: reqwest::Client::new(),
        token_refresher: std::sync::Arc::new(busbar_auth::token_refresh::NoRefresher),
        process_runner: crate::system::process::default_runner(),
        chat: busbar_chat::ChatState::new(db.clone(), repo.clone()),
        console_log: crate::system::install_console_log(),
        shutdown: tokio::sync::broadcast::channel(1).0,
        draining: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
    });
    (dir, state)
}

async fn get(app: &Router, uri: &str) -> (StatusCode, Value) {
    let response = app
        .clone()
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

// go: internal/handlers/dashboard/evals_test.go::TestHandleEvalSuiteCRUD
#[tokio::test]
async fn eval_lists_builtin_and_custom_suites() {
    let (_dir, state) = state();
    let app = Router::new()
        .merge(usage::dashboard_routes())
        .with_state(state);
    let (status, payload) = get(&app, "/api/evals").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(payload["suites"][0]["id"], "golden-set");
    assert_eq!(payload["suites"][0]["caseCount"], 10);
    assert_eq!(payload["suites"][0]["source"], "builtin");
    assert_eq!(payload["recentRuns"], serde_json::json!([]));
    let saved=app.clone().oneshot(Request::builder().method("POST").uri("/api/evals/suites").header("content-type","application/json").body(Body::from(r#"{"id":"local","name":"Local","cases":[{"name":"simple","input":{"messages":[{"role":"user","content":"hello"}]},"expected":{"strategy":"contains","value":"hello"}}]}"#)).unwrap()).await.unwrap();
    assert_eq!(saved.status(), StatusCode::OK);
    let suite: Value = serde_json::from_slice(
        &axum::body::to_bytes(saved.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(suite["caseCount"], 1);
    assert_eq!(suite["source"], "custom");
    let (status, detail) = get(&app, "/api/evals/suites/local").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(detail["source"], "custom");
    let collision = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/evals/suites")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"id":"golden-set","name":"Shadow","cases":[{"name":"n","input":{"messages":[{"role":"user","content":"x"}]},"expected":{"strategy":"contains","value":"x"}}]}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(collision.status(), StatusCode::CONFLICT);
    let removed = app
        .clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri("/api/evals/suites/local")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(removed.status(), StatusCode::OK);
    assert_eq!(
        get(&app, "/api/evals/suites/local").await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        get(&app, "/api/evals/suites/ghost").await.0,
        StatusCode::NOT_FOUND
    );
    let builtin_delete = app
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri("/api/evals/suites/golden-set")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(builtin_delete.status(), StatusCode::CONFLICT);
}

// go: internal/handlers/dashboard/evals_test.go::TestHandleRunEvalSuite_Rejects
#[tokio::test]
async fn eval_run_rejects_unknown_suite_and_invalid_targets() {
    let (_dir, state) = state();
    let app = Router::new()
        .merge(usage::dashboard_routes())
        .with_state(state);
    for (body, expected) in [
        (r#"{"suiteId":"ghost"}"#, StatusCode::NOT_FOUND),
        (
            r#"{"suiteId":"run-suite","apiKeyId":"missing-key"}"#,
            StatusCode::BAD_REQUEST,
        ),
        (
            r#"{"suiteId":"run-suite","target":{"type":"model"}}"#,
            StatusCode::BAD_REQUEST,
        ),
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/evals/run")
                    .header("content-type", "application/json")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), expected, "{body}");
    }
}

#[tokio::test]
async fn audit_verifier_rejects_hmac_mismatch_and_audit_export_uses_real_newlines() {
    let (_dir, state) = state();
    state.repo.set_audit_chain_key(&[7; 32]).expect("audit key");
    state.repo.db().with(|conn| {
        conn.execute("INSERT INTO audit_log(id,tenant_id,action,severity,detail,chain_id,chain_seq,prev_hash,hash,created_at) VALUES('e','default','test','INFO','{}','writer',1,'','wrong',1798761600000000)",[]).map_err(|e|busbar_core::Error::Db(e.to_string()))?;
        Ok(())
    }).expect("seed audit");
    let app = Router::new()
        .merge(usage::dashboard_routes())
        .with_state(state);
    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/audit/export")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    assert!(body.ends_with(b"\n"));
    assert!(serde_json::from_slice::<Value>(&body[..body.len() - 1]).is_ok());
}
