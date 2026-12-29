use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use serde_json::{Value, json};
use tower::ServiceExt;

use crate::{ApiState, usage};

fn state() -> (tempfile::TempDir, ApiState) {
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
    let chat_db = busbar_db::Db::open(dir.path().join("chat.sqlite")).expect("chat db");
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

#[tokio::test]
async fn usage_stats_and_request_details_match_wire_shapes() {
    let (_dir, state) = state();
    let now = chrono::Utc::now().to_rfc3339();
    let daily = json!({"byProvider":{"openai":{"requests":1,"errors":0,"promptTokens":100,"completionTokens":50,"cachedTokens":25,"cost":0.0042}},"byModel":{"gpt-4o|openai":{"requests":1,"promptTokens":100,"completionTokens":50,"cachedTokens":25,"cost":0.0042,"rawModel":"gpt-4o","provider":"openai"}}}).to_string();
    state.repo.db().with(|conn| {
        conn.execute("INSERT INTO usageHistory(timestamp,provider,model,connectionId,apiKey,endpoint,promptTokens,completionTokens,cost,status,tokens,meta) VALUES(?,'openai','gpt-4o','conn-12345678','long-api-key-value','/v1/chat/completions',100,50,0.0042,'success','{\"cached_tokens\":25}','{\"latency\":{\"total\":100}}')", [&now]).map_err(|error| busbar_core::Error::Db(error.to_string()))?;
        conn.execute("INSERT INTO requestDetails(id,timestamp,provider,model,connectionId,status,data) VALUES('detail-1',?,'openai','gpt-4o','conn-12345678','success','{\"latency\":{\"ttft\":12,\"total\":100},\"tokens\":{\"prompt_tokens\":100,\"completion_tokens\":50}}')", [&now]).map_err(|error| busbar_core::Error::Db(error.to_string()))?;
        conn.execute("INSERT INTO usageDaily(dateKey,data) VALUES(date('now'),?)", [&daily]).map_err(|error| busbar_core::Error::Db(error.to_string()))?;
        Ok(())
    }).expect("seed history");
    let app = Router::new()
        .merge(usage::engine_routes())
        .merge(usage::dashboard_routes())
        .with_state(state);
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/usage/stats?period=24h")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let payload: Value = serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(payload["totalRequests"], 1);
    assert_eq!(payload["totalPromptTokens"], 100);
    assert_eq!(payload["totalCachedTokens"], 25);
    assert_eq!(
        payload["byEndpoint"]["/v1/chat/completions|gpt-4o|openai"]["requests"],
        1
    );

    let stats = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/usage/stats")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(stats.status(), StatusCode::OK);
    let stats: Value = serde_json::from_slice(
        &axum::body::to_bytes(stats.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(stats["totalRequests"], 1);
    let recent = stats["recentRequests"].as_array().unwrap();
    assert_eq!(recent.len(), 1);
    // Go `usage_stats.go`: ledger rows carry tokens and status; `latencyMs` belongs to the live ring only.
    assert_eq!(recent[0]["promptTokens"], 100);
    assert_eq!(recent[0]["cachedTokens"], 25);
    assert_eq!(recent[0]["status"], "ok");
    assert!(recent[0].get("latencyMs").is_none());

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/usage/request-details?period=all&limit=50")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let payload: Value = serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(payload["total"], 1);
    assert_eq!(payload["details"].as_array().unwrap().len(), 1);
    assert!(payload["details"][0].get("request").is_none());
}

async fn get(state: &ApiState, uri: &str) -> Value {
    let app = Router::new()
        .merge(usage::dashboard_routes())
        .with_state(state.clone());
    let response = app
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK, "{uri}");
    let body = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
    serde_json::from_slice(&body).unwrap()
}

/// Zero cost means two things: a free model, or a model nobody has priced.
#[tokio::test]
async fn a_request_without_a_price_is_marked() {
    let (_dir, state) = state();
    let now = chrono::Utc::now().to_rfc3339();
    state.repo.db().with(|conn| {
        for (id, model, cost) in [("priced", "gpt-4o", 0.0042), ("unknown", "nobody-priced-this", 0.0), ("free", "some-model:free", 0.0)] {
            conn.execute("INSERT INTO usageHistory(timestamp,provider,model,connectionId,apiKey,endpoint,promptTokens,completionTokens,cost,status,tokens,meta) VALUES(?,'openai',?,'','','/v1/chat/completions',100,50,?,'success','{}','{}')", (&now, model, cost)).map_err(|error| busbar_core::Error::Db(error.to_string()))?;
            conn.execute("INSERT INTO requestDetails(id,timestamp,provider,model,connectionId,status,data) VALUES(?,?,'openai',?,'','success',?)", (id, &now, model, json!({"cost":cost,"provider":"openai","model":model,"tokens":{"prompt_tokens":100,"completion_tokens":50}}).to_string())).map_err(|error| busbar_core::Error::Db(error.to_string()))?;
        }
        Ok(())
    }).expect("seed history");
    let marked = |rows: &Value| {
        let mut names: Vec<_> = rows.as_array().unwrap().iter()
            .filter(|row| row["unpriced"] == true)
            .map(|row| row["model"].as_str().unwrap().to_owned())
            .collect();
        names.sort();
        names
    };
    let list = get(&state, "/api/usage/request-details?period=all").await;
    assert_eq!(marked(&list["details"]), ["nobody-priced-this"]);
    for (id, unpriced) in [("priced", false), ("unknown", true), ("free", false)] {
        let detail = get(&state, &format!("/api/usage/request-details/{id}")).await;
        assert_eq!(detail["detail"]["unpriced"], unpriced, "{id}");
    }
    let stats = get(&state, "/api/usage/stats?period=24h").await;
    let by_model = stats["byModel"].as_object().unwrap();
    for (name, row) in by_model {
        assert_eq!(row["unpriced"] == true, name.contains("nobody-priced-this"), "{name}: {row}");
    }
    assert_eq!(by_model.len(), 3);
}

#[tokio::test]
async fn subday_stats_counts_failures_without_a_usage_row() {
    let (_dir, state) = state();
    let timestamp = chrono::Utc::now().to_rfc3339();
    state.repo.db().with(|conn| {
        conn.execute(
            "INSERT INTO usageHistory(timestamp,provider,model,connectionId,apiKey,endpoint,promptTokens,completionTokens,cost,status,tokens,meta) VALUES(?,'openai','gpt-4o','','','/v1/chat/completions',0,0,0,'success','{}','{}')",
            [&timestamp],
        ).map_err(|error| busbar_core::Error::Db(error.to_string()))?;
        Ok(())
    }).expect("seed usage history");
    busbar_db::usage::upsert_daily_usage_error(&state.repo, "openai", "gpt-4o", "error", false);
    let app = Router::new()
        .merge(usage::dashboard_routes())
        .with_state(state);
    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/usage/stats?period=24h")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let payload: Value = serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    // Go `applyUsageStatsTotals`: totalRequests = successful requests + errors.
    assert_eq!(payload["totalRequests"], 2);
    assert_eq!(payload["totalErrors"], 1);
}

#[tokio::test]
async fn invalid_export_format_uses_go_error_envelope() {
    let (_dir, state) = state();
    let app = Router::new()
        .merge(usage::dashboard_routes())
        .with_state(state);
    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/usage/export?format=xml")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let payload: Value = serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(payload["error"]["message"], "format must be csv or json");
    assert_eq!(payload["error"]["type"], "invalid_request_error");
    assert_eq!(payload["error"]["code"], "bad_request");
}
