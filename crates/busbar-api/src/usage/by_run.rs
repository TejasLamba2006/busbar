use axum::{
    Json, Router,
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
};
use serde::Deserialize;
use serde_json::json;

use crate::ApiState;

#[derive(Deserialize, Default)]
pub(super) struct RunQuery {
    run_id: Option<String>,
}

pub(super) fn dashboard_routes() -> Router<ApiState> {
    Router::new().route("/api/usage/by-run", get(usage_by_run))
}

pub(super) async fn usage_by_run(
    State(state): State<ApiState>,
    Query(query): Query<RunQuery>,
) -> Response {
    let run_id = query.run_id.unwrap_or_default();
    if run_id.is_empty() || run_id.chars().count() > 256 {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"run_id is required and must be 1-256 characters"})),
        )
            .into_response();
    }
    match state.repo.get_usage_by_run_tag(&run_id) {
        Ok(rows) => Json(rows).into_response(),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":error.to_string()})),
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;

    #[tokio::test]
    async fn serves_only_exact_run_tagged_rows() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = busbar_db::Db::open(dir.path().join("api.sqlite")).expect("db");
        busbar_db::schema::ensure_core_schema(&db).expect("schema");
        let repo = std::sync::Arc::new(busbar_db::repo::Repo::new(db.clone()));
        for (model, tag) in [("first", "run-a"), ("other", "run-b"), ("second", "run-a")] {
            repo.insert_usage_history(&busbar_db::usage::UsageHistoryWrite {
                provider: "openai".into(),
                model: model.into(),
                prompt_tokens: 10,
                completion_tokens: 4,
                cost: 0.02,
                session_tag: tag.into(),
                tokens:
                    r#"{"cached_tokens":2,"cache_creation_input_tokens":3,"reasoning_tokens":4}"#
                        .into(),
                ..Default::default()
            })
            .expect("insert");
        }
        let auth = busbar_auth::AuthState {
            repo: repo.clone(),
            jwt_secret: std::sync::Arc::from("test-secret"),
            cli_token: std::sync::Arc::from("test-cli-token"),
            initial_password: None,
        };
        let chat_db = busbar_db::Db::open(dir.path().join("chat.sqlite")).expect("chat db");
        let chat_repo = std::sync::Arc::new(busbar_db::repo::Repo::new(chat_db.clone()));
        let state = crate::ApiState::from(crate::ApiParts {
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
        let app = dashboard_routes().with_state(state);
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/usage/by-run?run_id=run-a")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let rows: Vec<busbar_db::usage::UsageByRunRow> = serde_json::from_slice(
            &axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap(),
        )
        .expect("rows");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].model, "second");
        assert_eq!(rows[1].model, "first");
        assert_eq!(rows[0].tokens_cache_read, 2);
        assert_eq!(rows[0].tokens_cache_creation, 3);
        assert_eq!(rows[0].tokens_reasoning, 4);
        let invalid = app
            .oneshot(
                Request::builder()
                    .uri("/api/usage/by-run")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);
    }
}

#[cfg(test)]
mod go_tests {
    use chrono::SecondsFormat;
    use serde_json::Value;

    use crate::admin::test_support::{call, test_state};

    /// Go `seedRunTaggedUsage`: one usageHistory row tagged with `run_tag`.
    fn seed_run_tagged_usage(
        state: &crate::ApiState,
        run_tag: &str,
        model: &str,
        prompt: i64,
        completion: i64,
        cost: f64,
    ) {
        let stamp = chrono::Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true);
        state
            .db
            .with(|conn| {
                conn.execute(
                    "INSERT INTO usageHistory (timestamp, provider, model, connectionId, apiKey, endpoint, promptTokens, completionTokens, cost, status, tokens, meta, sessionTag) \
                     VALUES (?, 'openai', ?, 'conn-1', 'sk-****wxyz', '/v1/chat/completions', ?, ?, ?, 'success', '{}', '{}', ?)",
                    rusqlite::params![stamp, model, prompt, completion, cost, run_tag],
                )
                .map_err(|error| busbar_core::Error::Db(error.to_string()))?;
                Ok(())
            })
            .expect("seed tagged usage row");
    }

    // go: internal/handlers/dashboard/usage_by_run_test.go::TestUsageByRunEndpointServesTaggedCostRows
    #[tokio::test]
    async fn usage_by_run_endpoint_serves_tagged_cost_rows() {
        let (_f, state) = test_state();
        seed_run_tagged_usage(&state, "lane-1/run-42", "gpt-first", 100, 50, 0.021);
        seed_run_tagged_usage(&state, "lane-1/run-42", "gpt-second", 10, 5, 0.002);
        seed_run_tagged_usage(&state, "lane-1/run-43", "gpt-other", 1, 1, 0.0001);

        let (status, body) = call(
            &state,
            "GET",
            "/api/usage/by-run?run_id=lane-1/run-42",
            None,
        )
        .await;
        assert_eq!(status, 200, "{body}");
        let rows = body.as_array().expect("rows");
        assert_eq!(rows.len(), 2, "exactly the two calls tagged lane-1/run-42");
        // Newest first: the later insert answers first.
        assert_eq!(
            (rows[0]["model"].as_str(), rows[1]["model"].as_str()),
            (Some("gpt-second"), Some("gpt-first"))
        );
        for field in [
            "provider",
            "model",
            "tokens_input",
            "tokens_output",
            "tokens_cache_read",
            "tokens_cache_creation",
            "tokens_reasoning",
            "amount_usd",
            "request_id",
            "timestamp",
        ] {
            assert!(
                rows[0].get(field).is_some(),
                "response row missing contract field {field:?}: {}",
                rows[0]
            );
        }
        assert_eq!(rows[0]["tokens_input"], 10);
        assert_eq!(rows[0]["amount_usd"], 0.002);

        // Exact match only: the sibling run's row never joins another run's page.
        let (status, body) = call(
            &state,
            "GET",
            "/api/usage/by-run?run_id=lane-1/run-43",
            None,
        )
        .await;
        assert_eq!(status, 200, "{body}");
        let rows: &Vec<Value> = body.as_array().expect("rows");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["model"], "gpt-other");
    }

    // go: internal/handlers/dashboard/usage_by_run_test.go::TestUsageByRunEndpointValidatesRunID
    #[tokio::test]
    async fn usage_by_run_endpoint_validates_run_id() {
        let (_f, state) = test_state();
        for (run_id, want) in [
            ("", 400),
            ("r".repeat(257).as_str(), 400),
            ("r".repeat(256).as_str(), 200),
        ] {
            let uri = if run_id.is_empty() {
                "/api/usage/by-run".to_owned()
            } else {
                format!("/api/usage/by-run?run_id={run_id}")
            };
            let (status, body) = call(&state, "GET", &uri, None).await;
            assert_eq!(status, want, "run_id len {}: {body}", run_id.len());
        }
    }
}
