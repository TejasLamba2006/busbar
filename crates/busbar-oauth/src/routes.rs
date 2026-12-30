use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post},
};
use busbar_api::ApiState;
use busbar_executor::mcodelease;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use uuid::Uuid;

#[path = "browser_routes.rs"]
mod browser_routes;

pub fn public_routes(state: ApiState) -> Router {
    Router::new()
        .route("/callback", get(crate::callback::callback_page).head(crate::callback::callback_head))
        .with_state(state)
}

pub fn engine_routes(state: ApiState) -> Router {
    Router::new().with_state(state)
}

pub fn dashboard_routes(state: ApiState) -> Router {
    Router::new()
        .route("/api/oauth/{provider}/import", post(import_tokens))
        .route("/api/oauth/{provider}/lease-status", get(lease_status))
        .route("/api/oauth/{provider}/lease-connect", post(lease_connect))
        .route("/api/oauth/callback-result", get(crate::callback::callback_result))
        .route(
            "/api/oauth/relay",
            get(crate::callback::relay_get).post(crate::callback::relay_post),
        )
        .merge(browser_routes::routes())
        .with_state(state.clone())
        .merge(crate::flows::dashboard_routes(state))
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct LeaseConnectBody {
    data_dir: String,
}

fn is_lease_provider(provider: &str) -> bool {
    matches!(provider, "minimax-code" | "minimax-code-global")
}

fn find_lease_connection(
    connections: &[busbar_db::repo::ProviderConnection],
    data_dir: &str,
) -> Option<String> {
    connections
        .iter()
        .find(|connection| {
            connection.auth_type == "mcode-lease"
                && serde_json::from_str::<Value>(&connection.data)
                    .ok()
                    .and_then(|data| {
                        data.get("mcodeDataDir")
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                    })
                    .is_some_and(|existing| existing == data_dir)
        })
        .map(|connection| connection.id.clone())
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct ImportBody {
    access_token: Option<String>,
    refresh_token: Option<String>,
    api_key: Option<String>,
    machine_id: Option<String>,
    name: Option<String>,
}

async fn import_tokens(
    State(state): State<ApiState>,
    Path(provider): Path<String>,
    body: axum::body::Bytes,
) -> axum::response::Response {
    import_for_provider(&state, &provider, &body)
}

/// Stores a pasted credential as an API-key connection (Go `HandleOAuthImport`).
pub(crate) fn import_for_provider(state: &ApiState, provider: &str, body: &[u8]) -> axum::response::Response {
    let error = |status: StatusCode, message: String| (status, Json(json!({"error": message}))).into_response();
    if provider.is_empty() {
        return error(StatusCode::BAD_REQUEST, "missing provider".into());
    }
    let Ok(request) = serde_json::from_slice::<ImportBody>(body) else {
        return error(StatusCode::BAD_REQUEST, "invalid JSON body".into());
    };
    let non_empty = |value: Option<String>| value.filter(|value| !value.is_empty());
    let Some(credential) = non_empty(request.access_token).or_else(|| non_empty(request.api_key)) else {
        return error(StatusCode::BAD_REQUEST, "missing accessToken or apiKey".into());
    };
    let id = format!("{provider}-import-{}", crate::flows::random_id(12));
    let name = non_empty(request.name).unwrap_or_else(|| format!("{provider} import"));
    let mut data = Map::from_iter([("apiKey".into(), json!(credential))]);
    if let Some(refresh_token) = non_empty(request.refresh_token) {
        data.insert("refreshToken".into(), json!(refresh_token));
    }
    if let Some(machine_id) = non_empty(request.machine_id) {
        data.insert("providerSpecificData".into(), json!({"machineId": machine_id}));
    }
    if let Err(failure) = state.repo.create_provider_connection(&id, provider, "apikey", &name, None, &data) {
        return error(StatusCode::INTERNAL_SERVER_ERROR, format!("save connection: {failure}"));
    }
    Json(json!({"id": id, "provider": provider, "name": name, "connection": id})).into_response()
}

async fn lease_connect(
    State(state): State<ApiState>,
    Path(provider): Path<String>,
    body: axum::body::Bytes,
) -> axum::response::Response {
    if provider != "minimax-code" && provider != "minimax-code-global" {
        return (StatusCode::BAD_REQUEST, Json(json!({"error":"lease-connect only supported for minimax-code/minimax-code-global"}))).into_response();
    }
    let body = match serde_json::from_slice::<LeaseConnectBody>(&body) {
        Ok(body) => body,
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error":"invalid JSON body"})),
            )
                .into_response();
        }
    };
    let requested_dir = body.data_dir.trim();
    let data_dir = match mcodelease::resolve_data_dir(Some(&Map::from_iter([(
        "mcodeDataDir".to_owned(),
        json!(requested_dir),
    )]))) {
        Ok(data_dir) => data_dir,
        Err(error) => {
            return (StatusCode::BAD_REQUEST, Json(json!({"error":error.to_string()})))
                .into_response();
        }
    };
    let data_dir = data_dir.to_string_lossy().into_owned();
    if let Err(error) = mcodelease::lease(
        std::path::Path::new(&data_dir),
        mcodelease::MAX_MIN_VALIDITY_MS,
    )
    .await
    {
        return (
            StatusCode::CONFLICT,
            Json(json!({
                "error":error.to_string(),
                "code":error.code,
                "dataDir":data_dir
            })),
        )
            .into_response();
    }
    let mut payload = Map::new();
    payload.insert("mcodeDataDir".into(), json!(data_dir));
    let name = match provider.as_str() {
        "minimax-code" => "MiniMax Desktop (Lease)",
        "minimax-code-global" => "MiniMax Desktop (Lease, Global)",
        _ => return (StatusCode::BAD_REQUEST, Json(json!({"error":"lease-connect only supported for minimax-code/minimax-code-global"}))).into_response(),
    };
    let connections = match state.repo.get_provider_connections(&provider, false) {
        Ok(connections) => connections,
        Err(_) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error":"failed to read lease connections"})),
            )
                .into_response();
        }
    };
    if let Some(id) = find_lease_connection(&connections, &data_dir) {
        return Json(json!({"success":true,"connection":{"id":id,"provider":provider},"reused":true})).into_response();
    }
    let id = format!(
        "{provider}-lease-{}",
        &Uuid::new_v4().simple().to_string()[..12]
    );
    if let Err(error) =
        state
            .repo
            .create_provider_connection(&id, &provider, "mcode-lease", name, None, &payload)
    {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":format!("failed to save lease connection: {error}")})),
        )
            .into_response();
    }
    Json(json!({"success":true,"connection":{"id":id,"provider":provider}})).into_response()
}

async fn lease_status(
    Path(provider): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> axum::response::Response {
    if !is_lease_provider(&provider) {
        return (
            StatusCode::BAD_REQUEST,
            Json(
                json!({"error":"lease-status only supported for minimax-code/minimax-code-global"}),
            ),
        )
            .into_response();
    }
    let requested_dir = query
        .get("data_dir")
        .or_else(|| query.get("dataDir"))
        .map(String::as_str)
        .unwrap_or_default()
        .trim();
    let config = Map::from_iter([("mcodeDataDir".to_owned(), json!(requested_dir))]);
    let data_dir = match mcodelease::resolve_data_dir(Some(&config)) {
        Ok(data_dir) => data_dir,
        Err(error) => {
            return (
                StatusCode::OK,
                Json(json!({
                    "found":false,
                    "dataDir":requested_dir,
                    "error":error.code,
                    "message":error.to_string()
                })),
            )
                .into_response();
        }
    };
    let data_dir = data_dir.to_string_lossy().into_owned();
    match mcodelease::status(std::path::Path::new(&data_dir)).await {
        Ok(status) => Json(json!({
            "found":true,
            "dataDir":data_dir,
            "status":status.status,
            "generation":status.generation,
            "expiresAtMs":status.expires_at_ms
        }))
        .into_response(),
        Err(error) => (
            StatusCode::OK,
            Json(json!({
                "found":false,
                "dataDir":data_dir,
                "error":error.code,
                "message":error.to_string()
            })),
        )
            .into_response(),
    }
}



#[cfg(test)]
mod tests {
    use axum::{body::Body, http::Request};
    use serde_json::Value;
    use tower::ServiceExt;

    // go: internal/handlers/oauth/lease_test.go::TestLeaseStatusWithoutBroker
    #[tokio::test]
    async fn lease_status_without_broker_returns_operator_error() {
        let (state, dir) = test_state();
        let data_dir = dir.path().to_string_lossy();
        let response = super::dashboard_routes(state)
            .oneshot(
                Request::builder()
                    .uri(format!("/api/oauth/minimax-code/lease-status?data_dir={data_dir}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), 4096).await.unwrap();
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["found"], false);
        assert_eq!(value["error"], busbar_executor::mcodelease::CODE_BROKER_UNAVAILABLE);
        assert!(value["message"].as_str().is_some_and(|message| !message.is_empty()));
    }

    // go: internal/handlers/oauth/lease_test.go::TestLeaseStatusRejectsOtherProviders
    #[tokio::test]
    async fn lease_status_rejects_other_providers() {
        let (state, _dir) = test_state();
        let response = super::dashboard_routes(state)
            .oneshot(
                Request::builder()
                    .uri("/api/oauth/codex/lease-status")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::BAD_REQUEST);
    }

    // go: internal/handlers/oauth/lease_test.go::TestLeaseConnectWithoutBroker
    #[tokio::test]
    async fn lease_connect_without_broker_does_not_save_connection() {
        let (state, dir) = test_state();
        let response = super::dashboard_routes(state.clone())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/oauth/minimax-code/lease-connect")
                    .header("content-type", "application/json")
                    .body(Body::from(serde_json::json!({"dataDir": dir.path()}).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::CONFLICT);
        let bytes = axum::body::to_bytes(response.into_body(), 4096).await.unwrap();
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["code"], busbar_executor::mcodelease::CODE_BROKER_UNAVAILABLE);
        assert!(state.repo.get_provider_connections("minimax-code", false).unwrap().is_empty());
    }

    // go: internal/handlers/oauth/lease_test.go::TestLeaseConnectRejectsRelativeDataDir
    #[tokio::test]
    async fn lease_connect_rejects_relative_data_dir_before_broker_probe() {
        let (state, _dir) = test_state();
        let response = super::dashboard_routes(state)
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/oauth/minimax-code/lease-connect")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"dataDir":"relative/path"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::BAD_REQUEST);
    }

    // go: internal/handlers/oauth/lease_test.go::TestLeaseProviders
    #[test]
    fn lease_provider_classification_matches_supported_lanes() {
        for provider in ["minimax-code", "minimax-code-global"] {
            assert!(super::is_lease_provider(provider));
        }
        for provider in ["codex", "claude", ""] {
            assert!(!super::is_lease_provider(provider));
        }
    }

    // go: internal/handlers/oauth/lease_test.go::TestFindLeaseConnectionDistinguishesAuthType
    #[test]
    fn lease_lookup_ignores_key_connection_at_same_data_dir() {
        let connections = [
            busbar_db::repo::ProviderConnection {
                id: "key".into(), provider: "minimax-code".into(), auth_type: "apikey".into(),
                name: None, email: None, priority: None, is_active: 1, data: r#"{"mcodeDataDir":"/desktop"}"#.into(),
                last_used_at: None, consecutive_use_count: None, expires_at: None, expiry_type: None,
                alert_days: None, last_checked: None, note: None, created_at: String::new(),
                updated_at: String::new(), extra: Default::default(),
            },
            busbar_db::repo::ProviderConnection {
                id: "lease".into(), provider: "minimax-code".into(), auth_type: "mcode-lease".into(),
                name: None, email: None, priority: None, is_active: 1, data: r#"{"mcodeDataDir":"/desktop"}"#.into(),
                last_used_at: None, consecutive_use_count: None, expires_at: None, expiry_type: None,
                alert_days: None, last_checked: None, note: None, created_at: String::new(),
                updated_at: String::new(), extra: Default::default(),
            },
        ];
        assert_eq!(super::find_lease_connection(&connections[..1], "/desktop"), None);
        assert_eq!(super::find_lease_connection(&connections, "/desktop"), Some("lease".into()));
    }

    // go: internal/handlers/oauth/oauth_test.go::TestHandleOAuthImport_missingProvider
    #[test]
    fn oauth_import_rejects_missing_provider() {
        let (state, _dir) = test_state();
        let response = super::import_for_provider(&state, "", br#"{"accessToken":"test"}"#);
        assert_eq!(response.status(), axum::http::StatusCode::BAD_REQUEST);
    }

    // go: internal/handlers/oauth/oauth_test.go::TestHandleOAuthImport_missingToken
    #[test]
    fn oauth_import_rejects_missing_token() {
        let (state, _dir) = test_state();
        let response = super::import_for_provider(&state, "codex", b"{}");
        assert_eq!(response.status(), axum::http::StatusCode::BAD_REQUEST);
    }

    // go: internal/handlers/oauth/oauth_test.go::TestHandleOAuthImport_codex
    #[test]
    fn oauth_import_saves_codex_provider_connection() {
        let (state, _dir) = test_state();
        let response = super::import_for_provider(&state, "codex", br#"{"accessToken":"sk-codex-test","name":"My Codex"}"#);
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        let connections = state.repo.get_provider_connections("codex", false).unwrap();
        assert_eq!(connections.len(), 1);
        assert_eq!(connections[0].auth_type, "apikey");
        let data: Value = serde_json::from_str(&connections[0].data).unwrap();
        assert_eq!(data["apiKey"], "sk-codex-test");
    }

    // go: internal/handlers/oauth/oauth_test.go::TestHandleKiroAutoImport_MissingCache
    #[tokio::test]
    async fn kiro_auto_import_reports_missing_cache() {
        let (state, dir) = test_state();
        let response = super::dashboard_routes(state)
            .oneshot(
                Request::builder()
                    .uri("/api/oauth/kiro/auto-import")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), 4096).await.unwrap();
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["found"], false);
        drop(dir);
    }

    // go: internal/handlers/oauth/oauth_test.go::TestHandleKiroImport_MissingToken
    #[tokio::test]
    async fn kiro_import_rejects_missing_refresh_token() {
        let (state, _dir) = test_state();
        let response = super::dashboard_routes(state)
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/oauth/kiro/import")
                    .header("content-type", "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::BAD_REQUEST);
    }

    // go: internal/handlers/oauth/oauth_test.go::TestHandleKiroImportCliProxy_InvalidJSON
    #[tokio::test]
    async fn kiro_cli_proxy_import_rejects_invalid_auth_json() {
        let (state, _dir) = test_state();
        let response = super::dashboard_routes(state)
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/oauth/kiro/import-cli-proxy")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"json":"not-json"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::BAD_REQUEST);
    }
    #[tokio::test]
    async fn callback_result_is_one_shot_and_preserves_multi_param_raw() {
        let (state, _dir) = test_state();
        let app = super::dashboard_routes(state.clone()).merge(super::public_routes(state.clone()));
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/callback?code=abc&scope=email&state=relay-state")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/oauth/callback-result?state=relay-state")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let bytes = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["raw"], "code=abc&scope=email&state=relay-state");
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/api/oauth/callback-result?state=relay-state")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let bytes = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["found"], false);
    }

    #[tokio::test]
    async fn callback_result_rejects_missing_state() {
        let (state, _dir) = test_state();
        let response = super::dashboard_routes(state)
            .oneshot(
                Request::builder()
                    .uri("/api/oauth/callback-result")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn callback_page_is_public_html() {
        let (state, _dir) = test_state();
        let response = super::public_routes(state)
            .oneshot(
                Request::builder()
                    .uri("/callback?code=abc")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        assert_eq!(
            response
                .headers()
                .get(axum::http::header::CONTENT_TYPE)
                .unwrap(),
            "text/html; charset=utf-8"
        );
        let bytes = axum::body::to_bytes(response.into_body(), 16_384)
            .await
            .unwrap();
        let page = String::from_utf8(bytes.to_vec()).unwrap();
        assert!(page.contains("location.search"));
        assert!(page.contains("textContent"));
    }

    fn test_state() -> (busbar_api::ApiState, tempfile::TempDir) {
        use std::sync::Arc;
        let dir = tempfile::tempdir().unwrap();
        let db = busbar_db::Db::open(dir.path().join("test.sqlite")).unwrap();
        busbar_db::schema::ensure_core_schema(&db).unwrap();
        let repo = Arc::new(busbar_db::repo::Repo::new(db.clone()));
        let chat_db = db.clone();
        let chat_repo = repo.clone();
        (
            busbar_api::ApiState::from(busbar_api::ApiParts {
                config: Arc::new(busbar_core::config::Config::isolated()),
                db,
                repo,
                auth: busbar_auth::AuthState {
                    repo: chat_repo.clone(),
                    jwt_secret: Arc::from("secret"),
                    cli_token: Arc::from("cli"),
                    initial_password: None,
                },
                http: reqwest::Client::new(),
                token_refresher: Arc::new(busbar_auth::token_refresh::NoRefresher),
                chat: busbar_chat::ChatState::new(chat_db, chat_repo),
                console_log: busbar_api::system::install_console_log(),
                shutdown: tokio::sync::broadcast::channel(1).0,
                draining: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                process_runner: busbar_api::system::process::default_runner(),
            }),
            dir,
        )
    }
}
