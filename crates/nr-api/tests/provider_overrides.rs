mod support {
    pub(crate) fn state() -> (tempfile::NamedTempFile, nr_api::ApiState) {
        let file = tempfile::NamedTempFile::new().unwrap();
        let db = nr_db::Db::open(file.path()).unwrap();
        nr_db::schema::ensure_core_schema(&db).unwrap();
        let repo = std::sync::Arc::new(nr_db::repo::Repo::new(db.clone()));
        let state = nr_api::ApiState {
            config: std::sync::Arc::new(nr_core::config::Config::isolated()),
            db: db.clone(),
            repo: repo.clone(),
            auth: nr_auth::AuthState {
                repo: repo.clone(),
                jwt_secret: std::sync::Arc::from("test-secret"),
                cli_token: std::sync::Arc::from("cli-token"),
                initial_password: None,
            },
            http: reqwest::Client::new(),
            token_refresher: std::sync::Arc::new(nr_auth::token_refresh::NoRefresher),
            process_runner: nr_api::system::process::default_runner(),
            chat: nr_chat::ChatState::new(db, repo),
            console_log: nr_api::system::install_console_log(),
            shutdown: tokio::sync::broadcast::channel(1).0,
            draining: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        };
        (file, state)
    }
}

use axum::{body::Body, http::Request};
use serde_json::Value;
use tower::ServiceExt;

// go: internal/handlers/dashboard/provider_overrides_test.go::TestProviderOverridesRoundTrip
#[tokio::test]
async fn provider_overrides_route_validates_normalizes_and_clears() {
    let (_file, state) = support::state();
    state
        .repo
        .update_settings_raw(
            &serde_json::from_value(serde_json::json!({
                "comboMemberAttemptCap": 3,
                "providerOverrides": {"openrouter": {"comboMemberAttemptCap": 1}}
            }))
            .unwrap(),
        )
        .unwrap();
    let app = nr_api::routes().dashboard.with_state(state.clone());

    let response = app
        .clone()
        .oneshot(
            Request::put("/api/providers/or/overrides")
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"headers":{"x-team":"bai","x-tenant":"one"}}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 4096)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["provider"], "openrouter");
    assert_eq!(body["headers"]["X-Team"], "bai");
    assert_eq!(body["headers"]["X-Tenant"], "one");
    let saved = nr_db::settings::get_provider_override(&state.db, "openrouter")
        .unwrap()
        .unwrap();
    assert_eq!(saved.headers["X-Team"], "bai");
    assert_eq!(
        nr_db::settings::get_settings(&state.db)
            .unwrap()
            .provider_overrides["openrouter"]
            .combo_member_attempt_cap,
        Some(1)
    );

    let blocked = app
        .clone()
        .oneshot(
            Request::put("/api/providers/openrouter/overrides")
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"headers":{"authorization":"Bearer unsafe"}}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(blocked.status(), axum::http::StatusCode::BAD_REQUEST);
    assert_eq!(
        nr_db::settings::get_provider_override(&state.db, "openrouter")
            .unwrap()
            .unwrap()
            .headers["X-Team"],
        "bai"
    );

    let clear = app
        .oneshot(
            Request::put("/api/providers/openrouter/overrides")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"headers":{}}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(clear.status(), axum::http::StatusCode::OK);
    let cleared = nr_db::settings::get_provider_override(&state.db, "openrouter")
        .unwrap()
        .unwrap();
    assert!(cleared.headers.is_empty());
    assert_eq!(cleared.combo_member_attempt_cap, Some(1));
    assert_eq!(
        nr_db::settings::get_settings(&state.db)
            .unwrap()
            .provider_overrides["openrouter"]
            .combo_member_attempt_cap,
        Some(1)
    );
}
