mod support {
    pub(crate) fn state() -> (tempfile::NamedTempFile, busbar_api::ApiState) {
        let file = tempfile::NamedTempFile::new().unwrap();
        let db = busbar_db::Db::open(file.path()).unwrap();
        busbar_db::schema::ensure_core_schema(&db).unwrap();
        let repo = std::sync::Arc::new(busbar_db::repo::Repo::new(db.clone()));
        let state = busbar_api::ApiState::from(busbar_api::ApiParts {
            config: std::sync::Arc::new(busbar_core::config::Config::isolated()),
            db: db.clone(),
            repo: repo.clone(),
            auth: busbar_auth::AuthState {
                repo: repo.clone(),
                jwt_secret: std::sync::Arc::from("test-secret"),
                cli_token: std::sync::Arc::from("cli-token"),
                initial_password: None,
            },
            http: reqwest::Client::new(),
            token_refresher: std::sync::Arc::new(busbar_auth::token_refresh::NoRefresher),
            process_runner: busbar_api::system::process::default_runner(),
            chat: busbar_chat::ChatState::new(db, repo),
            console_log: busbar_api::system::install_console_log(),
            shutdown: tokio::sync::broadcast::channel(1).0,
            draining: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        });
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
    let app = busbar_api::routes().dashboard.with_state(state.clone());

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
    let saved = busbar_db::settings::get_provider_override(&state.db, "openrouter")
        .unwrap()
        .unwrap();
    assert_eq!(saved.headers["X-Team"], "bai");
    assert_eq!(
        busbar_db::settings::get_settings(&state.db)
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
        busbar_db::settings::get_provider_override(&state.db, "openrouter")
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
    let cleared = busbar_db::settings::get_provider_override(&state.db, "openrouter")
        .unwrap()
        .unwrap();
    assert!(cleared.headers.is_empty());
    assert_eq!(cleared.combo_member_attempt_cap, Some(1));
    assert_eq!(
        busbar_db::settings::get_settings(&state.db)
            .unwrap()
            .provider_overrides["openrouter"]
            .combo_member_attempt_cap,
        Some(1)
    );
}
