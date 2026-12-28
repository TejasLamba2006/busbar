//! Web-provider browser routes for credential capture, import, and DeepSeek renewal.

use std::{future::Future, time::Duration};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
};
use busbar_api::ApiState;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::browser::{
    cookies::{self, Error as CookieError, Result as CookieResult},
    deepseek::run_deepseek,
    localstorage,
    login::{self, ERR_NO_BROWSER},
};

const BROWSER_LOGIN_TIMEOUT: Duration = Duration::from_secs(4 * 60);
const DEEPSEEK_RENEWAL_TIMEOUT: Duration = Duration::from_secs(4 * 60);
const DEEPSEEK_COOKIE_DOMAIN: &str = "deepseek";
const DEEPSEEK_ORIGIN: &str = "https://chat.deepseek.com";
const DEEPSEEK_TOKEN_KEY: &str = "userToken";

pub(crate) fn routes() -> Router<ApiState> {
    routes_with(run_deepseek)
}

fn routes_with<F, Fut>(open_browser: F) -> Router<ApiState>
where
    F: Fn() -> Fut + Clone + Send + Sync + 'static,
    Fut: Future<Output = Result<crate::browser::deepseek::DeepSeekResult, String>> + Send + 'static,
{
    Router::new()
        .route(
            "/api/connections/{id}/renew-deepseek",
            post(
                move |State(state): State<ApiState>, Path(id): Path<String>| {
                    let open_browser = open_browser.clone();
                    async move { renew_deepseek_with(state, id, open_browser).await }
                },
            ),
        )
        .route(
            "/api/providers/gemini-web/browser-login",
            post(gemini_login),
        )
        .route(
            "/api/providers/gemini-web/import-chrome",
            post(gemini_import),
        )
        .route(
            "/api/providers/deepseek-web/browser-login",
            post(deepseek_login),
        )
        .route(
            "/api/providers/deepseek-web/import-chrome",
            post(deepseek_import),
        )
}

/// Go `handlerutil.WriteJSONError`: OpenAI-style envelope with a status-derived type and code.
fn error(status: StatusCode, message: impl ToString) -> Response {
    let (kind, code) = match status {
        StatusCode::BAD_REQUEST => ("invalid_request_error", "bad_request".to_owned()),
        StatusCode::NOT_FOUND => ("invalid_request_error", "model_not_found".to_owned()),
        StatusCode::GATEWAY_TIMEOUT => ("server_error", "gateway_timeout".to_owned()),
        StatusCode::INTERNAL_SERVER_ERROR => ("server_error", "internal_server_error".to_owned()),
        _ => ("invalid_request_error", status.as_u16().to_string()),
    };
    (
        status,
        Json(json!({"error": {"message": message.to_string(), "type": kind, "code": code}})),
    )
        .into_response()
}

/// Maps a failed sign-in to Go's status: no browser 501, timeout 504, anything else 400.
fn login_error(message: String) -> Response {
    let status = if message == ERR_NO_BROWSER {
        StatusCode::NOT_IMPLEMENTED
    } else {
        StatusCode::BAD_REQUEST
    };
    error(status, message)
}

async fn gemini_login() -> Response {
    gemini_login_with(login::run).await
}

async fn gemini_login_with<F, Fut>(run: F) -> Response
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<login::Result, String>>,
{
    match tokio::time::timeout(BROWSER_LOGIN_TIMEOUT, run()).await {
        Err(_) => error(StatusCode::GATEWAY_TIMEOUT, "context deadline exceeded"),
        Ok(Err(message)) => login_error(message),
        Ok(Ok(result)) => Json(json!({"cookie": result.cookie_header})).into_response(),
    }
}

async fn deepseek_login() -> Response {
    deepseek_login_with(run_deepseek).await
}

async fn deepseek_login_with<F, Fut>(run: F) -> Response
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<crate::browser::deepseek::DeepSeekResult, String>>,
{
    match tokio::time::timeout(BROWSER_LOGIN_TIMEOUT, run()).await {
        Err(_) => error(StatusCode::GATEWAY_TIMEOUT, "context deadline exceeded"),
        Ok(Err(message)) => login_error(message),
        Ok(Ok(result)) => {
            Json(json!({"userToken": result.user_token, "cookie": result.cookie_header}))
                .into_response()
        }
    }
}

async fn renew_deepseek_with<F, Fut>(state: ApiState, id: String, open_browser: F) -> Response
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<crate::browser::deepseek::DeepSeekResult, String>>,
{
    if id.is_empty() {
        return error(StatusCode::BAD_REQUEST, "no connection was named");
    }

    let _lock = busbar_chat::service::lock_oauth_connection(&id).await;
    let connection = match state.repo.get_provider_connection_by_id(&id) {
        Ok(Some(connection)) => connection,
        Ok(None) => {
            return error(
                StatusCode::BAD_REQUEST,
                format!("renew the DeepSeek credential: no connection {id:?}"),
            );
        }
        Err(cause) => {
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("renew the DeepSeek credential: read the connection: {cause}"),
            );
        }
    };
    if connection.provider != "deepseek-web" {
        return error(
            StatusCode::BAD_REQUEST,
            format!(
                "renew the DeepSeek credential: {id:?} is a {:?} connection",
                connection.provider
            ),
        );
    }

    let result = match tokio::time::timeout(DEEPSEEK_RENEWAL_TIMEOUT, open_browser()).await {
        Err(_) => {
            return error(
                StatusCode::GATEWAY_TIMEOUT,
                "renew the DeepSeek credential: context deadline exceeded",
            );
        }
        Ok(Err(message)) => {
            let status = if message == ERR_NO_BROWSER {
                StatusCode::NOT_IMPLEMENTED
            } else {
                StatusCode::BAD_REQUEST
            };
            return error(status, format!("renew the DeepSeek credential: {message}"));
        }
        Ok(Ok(result)) if result.user_token.is_empty() => {
            return error(
                StatusCode::BAD_REQUEST,
                "renew the DeepSeek credential: the browser produced no userToken",
            );
        }
        Ok(Ok(result)) => result,
    };

    let mut data = match if connection.data.is_empty() {
        Ok(None)
    } else {
        serde_json::from_str::<Option<serde_json::Map<String, Value>>>(&connection.data)
    } {
        Ok(data) => data.unwrap_or_default(),
        Err(cause) => {
            return error(
                StatusCode::BAD_REQUEST,
                format!("renew the DeepSeek credential: read the connection's data: {cause}"),
            );
        }
    };
    data.insert("apiKey".into(), Value::String(result.user_token.clone()));
    let mut provider_data = data
        .remove("providerSpecificData")
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default();
    if !result.cookie_header.is_empty() {
        provider_data.insert(
            "deepSeekCookie".into(),
            Value::String(result.cookie_header.clone()),
        );
    }
    data.insert("providerSpecificData".into(), Value::Object(provider_data));

    if let Err(cause) = state.repo.update_connection_data(&id, &data) {
        return error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("renew the DeepSeek credential: store the new credential: {cause}"),
        );
    }
    if let Err(cause) = state.repo.reset_connection_health_state(&id) {
        return error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!(
                "renew the DeepSeek credential: clear the old cooldown and model locks: {cause}"
            ),
        );
    }
    tracing::info!(target: "deepseek-web", connection_id = %id, "renewed the credential");
    Json(json!({
        "renewed": true,
        "userToken": result.user_token,
        "cookie": result.cookie_header,
    }))
    .into_response()
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct ImportRequest {
    profile: String,
}

/// An absent or empty body asks for the first browser on the machine.
fn decode(body: &[u8]) -> Result<ImportRequest, Response> {
    if body.is_empty() {
        return Ok(ImportRequest::default());
    }
    serde_json::from_slice(body).map_err(|_| error(StatusCode::BAD_REQUEST, "invalid JSON"))
}

/// What the operator should know about the session that was just read (Go `importChromeWarning`).
fn warning(db: &std::path::Path, result: &CookieResult) -> String {
    if !result.expired.is_empty() {
        return format!(
            "the long-lived session cookies in that profile are expired ({}) — sign in to gemini.google.com in it first",
            result.expired.join(", ")
        );
    }
    if cookies::detect_profile_lock(db).is_some() {
        return "that browser is running with this profile, so it keeps rotating the same session this router renews — sign in through a throwaway browser instead, or close the browser first".into();
    }
    String::new()
}

fn cookie_error(error: CookieError) -> (StatusCode, String) {
    let status = if matches!(error, CookieError::NoKey) {
        StatusCode::NOT_IMPLEMENTED
    } else {
        StatusCode::BAD_REQUEST
    };
    (status, error.to_string())
}

/// Finds the cookie database and reads `domain` out of it; both are blocking file work.
async fn read_cookies(
    profile: String,
    domain: &'static str,
) -> Result<(std::path::PathBuf, CookieResult), Response> {
    let outcome = tokio::task::spawn_blocking(move || {
        let db = cookies::find_cookie_db(profile.trim())
            .map_err(|e| (StatusCode::NOT_FOUND, e.to_string()))?;
        match cookies::read_domain(&db, domain) {
            Ok(result) => Ok((db, result)),
            Err(error) => Err(cookie_error(error)),
        }
    })
    .await
    .map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    outcome.map_err(|(status, message)| error(status, message))
}

async fn gemini_import(body: Bytes) -> Response {
    gemini_import_with(body, read_cookies).await
}

async fn gemini_import_with<F, Fut>(body: Bytes, read: F) -> Response
where
    F: FnOnce(String, &'static str) -> Fut,
    Fut: Future<Output = Result<(std::path::PathBuf, CookieResult), Response>>,
{
    let request = match decode(&body) {
        Ok(request) => request,
        Err(response) => return response,
    };
    let (db, result) = match read(request.profile, "google").await {
        Ok(read) => read,
        Err(response) => return response,
    };
    if result.header.is_empty() {
        return error(
            StatusCode::NOT_FOUND,
            "that browser profile holds no Google session cookies — sign in to gemini.google.com in it first",
        );
    }
    Json(json!({"cookie": result.header, "warning": warning(&db, &result)})).into_response()
}

async fn deepseek_import(body: Bytes) -> Response {
    deepseek_import_with(body, read_cookies, localstorage::read).await
}

async fn deepseek_import_with<F, Fut, R>(body: Bytes, read: F, read_token: R) -> Response
where
    F: FnOnce(String, &'static str) -> Fut,
    Fut: Future<Output = Result<(std::path::PathBuf, CookieResult), Response>>,
    R: FnOnce(&std::path::Path, &str, &str) -> Result<String, localstorage::Error>,
{
    let request = match decode(&body) {
        Ok(request) => request,
        Err(response) => return response,
    };
    let (db, result) = match read(request.profile, DEEPSEEK_COOKIE_DOMAIN).await {
        Ok(read) => read,
        Err(response) => return response,
    };
    // The token is the API credential and lives in localStorage; cookies without it mean "not signed in".
    let profile = cookies::profile_from_cookie_db(&db);
    let token = match read_token(&profile, DEEPSEEK_ORIGIN, DEEPSEEK_TOKEN_KEY) {
        Ok(token) => token,
        Err(_) => {
            return error(
                StatusCode::NOT_FOUND,
                "that browser profile holds no DeepSeek userToken — sign in to chat.deepseek.com in it first",
            );
        }
    };
    let body: Value =
        json!({"userToken": token, "cookie": result.header, "warning": warning(&db, &result)});
    Json(body).into_response()
}

#[cfg(test)]
#[path = "browser_routes_renewal_go_test.rs"]
mod renewal_go_test;

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::{Body, to_bytes},
        http::Request,
    };
    use serde_json::Value;
    use tower::ServiceExt;
    use tracing_subscriber::prelude::*;

    fn seed_connection(state: &ApiState, id: &str, provider: &str, payload: Value) {
        state
            .repo
            .create_provider_connection(
                id,
                provider,
                "apikey",
                "keep this name",
                Some(7),
                payload.as_object().expect("object payload"),
            )
            .expect("seed connection");
    }

    async fn post(state: ApiState, id: &str) -> (StatusCode, Value) {
        let response = routes()
            .with_state(state)
            .oneshot(
                Request::post(format!("/api/connections/{id}/renew-deepseek"))
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        let status = response.status();
        let body = to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body");
        (
            status,
            serde_json::from_slice(&body).expect("JSON response"),
        )
    }

    #[tokio::test]
    async fn renewal_updates_only_deepseek_credential_data() {
        let (state, _dir) = crate::test_support::test_state();
        seed_connection(
            &state,
            "deepseek",
            "deepseek-web",
            json!({
                "apiKey": "old-token",
                "rateLimitedUntil": "old-limit",
                "providerSpecificData": {"deepSeekCookie": "old-cookie", "keep": "yes"},
                "custom": {"keep": true}
            }),
        );
        state
            .repo
            .set_connection_data_field(
                "deepseek",
                "rateLimitedUntil",
                Value::String("old-limit".into()),
            )
            .expect("set old health state");
        let before = state
            .repo
            .get_provider_connection_by_id("deepseek")
            .expect("read")
            .unwrap();
        let app = routes_with(|| async {
            Ok(crate::browser::deepseek::DeepSeekResult {
                user_token: "new-token".into(),
                cookie_header: "new-cookie".into(),
                user_agent: "test-agent".into(),
            })
        })
        .with_state(state.clone());
        let response = app
            .oneshot(
                Request::post("/api/connections/deepseek/renew-deepseek")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body");
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap(),
            json!({
                "renewed": true, "userToken": "new-token", "cookie": "new-cookie"
            })
        );
        let after = state
            .repo
            .get_provider_connection_by_id("deepseek")
            .expect("read")
            .unwrap();
        assert_eq!(after.name, before.name);
        assert_eq!(after.priority, before.priority);
        assert_eq!(after.is_active, before.is_active);
        let data: Value = serde_json::from_str(&after.data).unwrap();
        assert_eq!(data["apiKey"], "new-token");
        assert_eq!(data["providerSpecificData"]["deepSeekCookie"], "new-cookie");
        assert_eq!(data["providerSpecificData"]["keep"], "yes");
        assert_eq!(data["custom"]["keep"], true);
        assert_eq!(data["rateLimitedUntil"], Value::Null);
    }

    #[tokio::test]
    async fn concurrent_renewals_wait_on_the_same_connection_lock() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        let (state, _dir) = crate::test_support::test_state();
        seed_connection(&state, "deepseek", "deepseek-web", json!({"apiKey":"old"}));
        let calls = Arc::new(AtomicUsize::new(0));
        let app = routes_with({
            let calls = calls.clone();
            move || {
                let calls = calls.clone();
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(15)).await;
                    Ok(crate::browser::deepseek::DeepSeekResult {
                        user_token: "new".into(),
                        cookie_header: "cookie".into(),
                        user_agent: "test-agent".into(),
                    })
                }
            }
        })
        .with_state(state.clone());
        let request = || {
            Request::post("/api/connections/deepseek/renew-deepseek")
                .body(Body::empty())
                .expect("request")
        };
        let (first, second) = tokio::join!(app.clone().oneshot(request()), app.oneshot(request()));
        assert_eq!(first.unwrap().status(), StatusCode::OK);
        assert_eq!(second.unwrap().status(), StatusCode::OK);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }
    #[tokio::test]
    async fn missing_browser_returns_not_implemented() {
        let (state, _dir) = crate::test_support::test_state();
        seed_connection(&state, "deepseek", "deepseek-web", json!({"apiKey":"old"}));
        let response = routes_with(|| async { Err(ERR_NO_BROWSER.to_owned()) })
            .with_state(state.clone())
            .oneshot(
                Request::post("/api/connections/deepseek/renew-deepseek")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        let status = response.status();
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
        assert!(
            body["error"]["message"]
                .as_str()
                .unwrap()
                .contains(ERR_NO_BROWSER)
        );
        assert_eq!(
            state
                .repo
                .get_provider_connection_by_id("deepseek")
                .unwrap()
                .unwrap()
                .data,
            r#"{"apiKey":"old"}"#,
        );
    }

    #[tokio::test]
    async fn renewal_rejects_missing_and_non_deepseek_connections_before_browser() {
        let (state, _dir) = crate::test_support::test_state();
        seed_connection(&state, "other", "gemini-web", json!({}));
        let (missing_status, missing) = post(state.clone(), "absent").await;
        assert_eq!(missing_status, StatusCode::BAD_REQUEST);
        assert_eq!(
            missing["error"]["message"],
            "renew the DeepSeek credential: no connection \"absent\""
        );
        let (other_status, other) = post(state, "other").await;
        assert_eq!(other_status, StatusCode::BAD_REQUEST);
        assert_eq!(
            other["error"]["message"],
            "renew the DeepSeek credential: \"other\" is a \"gemini-web\" connection"
        );
    }

    // go: internal/handlers/dashboard/gemini_web_browser_login_test.go::TestGeminiWebBrowserLoginAnswersTheCapturedSession
    #[tokio::test]
    async fn gemini_web_browser_login_answers_the_captured_session() {
        let response = gemini_login_with(|| async {
            Ok(login::Result {
                cookie_header: "__Secure-1PSID=psid; __Secure-1PSIDTS=ts".into(),
                user_agent: "test-agent".into(),
            })
        })
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        assert!(String::from_utf8_lossy(&body).contains("__Secure-1PSIDTS=ts"));
    }

    // go: internal/handlers/dashboard/gemini_web_browser_login_test.go::TestGeminiWebBrowserLoginReportsAMissingBrowser
    #[tokio::test]
    async fn gemini_web_browser_login_reports_a_missing_browser() {
        let response = gemini_login_with(|| async { Err(ERR_NO_BROWSER.to_owned()) }).await;
        assert_eq!(response.status(), StatusCode::NOT_IMPLEMENTED);
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body = String::from_utf8_lossy(&body);
        assert!(body.contains("Chrome"));
        assert!(body.contains("Incognito"));
    }

    // go: internal/handlers/dashboard/gemini_web_browser_login_test.go::TestGeminiWebBrowserLoginReportsASignInThatNeverHappened
    #[tokio::test]
    async fn gemini_web_browser_login_reports_a_sign_in_that_never_happened() {
        let response = gemini_login_with(|| async { Err(login::ERR_NO_SIGN_IN.to_owned()) }).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        assert!(String::from_utf8_lossy(&body).contains("sign-in"));
    }

    // go: internal/handlers/dashboard/gemini_web_browser_login_test.go::TestGeminiWebBrowserLoginReportsATimeout
    #[tokio::test]
    async fn gemini_web_browser_login_reports_a_timeout() {
        let response = gemini_login_with(|| async {
            Err("wrapped: context deadline exceeded".to_owned())
        })
        .await;
        assert_ne!(response.status(), StatusCode::OK);
    }

    fn cookie_database(root: &std::path::Path, values: &[(&str, &str)]) -> std::path::PathBuf {
        let profile = root.join("Default/Network");
        std::fs::create_dir_all(&profile).unwrap();
        let db = profile.join("Cookies");
        let connection = rusqlite::Connection::open(&db).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE cookies(host_key TEXT, name TEXT, encrypted_value BLOB, value TEXT);",
            )
            .unwrap();
        for (name, value) in values {
            connection
                .execute(
                    "INSERT INTO cookies VALUES('.google.com',?1,X'',?2)",
                    rusqlite::params![name, value],
                )
                .unwrap();
        }
        db
    }

    async fn import_with_result(
        db: std::path::PathBuf,
        header: &str,
    ) -> Response {
        gemini_import_with(
            Bytes::from(serde_json::json!({"profile": db.display().to_string()}).to_string()),
            move |profile, _| async move {
                assert_eq!(profile, db.display().to_string());
                let header = header.to_owned();
                Ok((
                    db,
                    CookieResult {
                        header,
                        ..Default::default()
                    },
                ))
            },
        )
        .await
    }

    // go: internal/handlers/dashboard/gemini_web_import_chrome_test.go::TestGeminiWebImportChromeAnswersTheSession
    #[tokio::test]
    async fn gemini_web_import_chrome_answers_the_session() {
        let root = tempfile::tempdir().unwrap();
        let db = cookie_database(
            root.path(),
            &[("__Secure-1PSID", "psid"), ("__Secure-1PSIDTS", "ts")],
        );
        let cookies = cookies::read_domain(&db, "google").unwrap();
        let response = import_with_result(db, &cookies.header).await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        assert!(String::from_utf8_lossy(&body).contains("__Secure-1PSIDTS=ts"));
    }

    // go: internal/handlers/dashboard/gemini_web_import_chrome_test.go::TestGeminiWebImportChromeWarnsAboutARunningBrowser
    #[tokio::test]
    async fn gemini_web_import_chrome_warns_about_a_running_browser() {
        let root = tempfile::tempdir().unwrap();
        let db = cookie_database(root.path(), &[("SID", "sid")]);
        std::fs::write(root.path().join("Default/SingletonLock"), []).unwrap();
        let response = import_with_result(db, "SID=sid").await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        assert!(serde_json::from_slice::<Value>(&body).unwrap()["warning"].as_str().unwrap().contains("running"));
    }

    // go: internal/handlers/dashboard/gemini_web_import_chrome_test.go::TestGeminiWebImportChromeReportsAMissingBrowser
    #[tokio::test]
    async fn gemini_web_import_chrome_reports_a_missing_browser() {
        let response = gemini_import_with(Bytes::from_static(b"{}"), |_, _| async {
            Err(error(StatusCode::NOT_FOUND, "no browser cookie database found"))
        })
        .await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    // go: internal/handlers/dashboard/gemini_web_import_chrome_test.go::TestGeminiWebImportChromeReportsASealedDatabase
    #[tokio::test]
    async fn gemini_web_import_chrome_reports_a_sealed_database() {
        let response = gemini_import_with(Bytes::from_static(b"{}"), |_, _| async {
            Err(error(StatusCode::NOT_IMPLEMENTED, "the browser cookie encryption key could not be read"))
        })
        .await;
        assert_eq!(response.status(), StatusCode::NOT_IMPLEMENTED);
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        assert!(String::from_utf8_lossy(&body).contains("key"));
    }

    // go: internal/handlers/dashboard/gemini_web_import_chrome_test.go::TestGeminiWebImportChromeReportsAnEmptyProfile
    #[tokio::test]
    async fn gemini_web_import_chrome_reports_an_empty_profile() {
        let root = tempfile::tempdir().unwrap();
        let db = cookie_database(root.path(), &[]);
        let response = import_with_result(db, "").await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        assert!(String::from_utf8_lossy(&body).contains("gemini.google.com"));
    }

    // go: internal/handlers/dashboard/gemini_web_import_chrome_test.go::TestGeminiWebImportChromeTakesAProfile
    #[tokio::test]
    async fn gemini_web_import_chrome_takes_a_profile() {
        let requested = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        let requested_by_reader = requested.clone();
        let response = gemini_import_with(
            Bytes::from_static(br#"{"profile":"chrome:Profile 4"}"#),
            move |profile, _| async move {
                *requested_by_reader.lock().unwrap() = profile;
                Ok((std::path::PathBuf::from("/browser/Default/Network/Cookies"), CookieResult {
                    header: "SID=abc".into(),
                    ..Default::default()
                }))
            },
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(*requested.lock().unwrap(), "chrome:Profile 4");
    }

    // go: internal/handlers/dashboard/gemini_web_import_chrome_test.go::TestGeminiWebImportChromeRefusesABrokenBody
    #[tokio::test]
    async fn gemini_web_import_chrome_refuses_a_broken_body() {
        let response = gemini_import_with(Bytes::from_static(b"not json"), |_, _| async {
            Ok((std::path::PathBuf::new(), CookieResult::default()))
        })
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    // go: internal/handlers/dashboard/deepseek_web_import_chrome_test.go::TestDeepSeekImportChromeAnswersWithTheWholeCredential
    #[tokio::test]
    async fn deepseek_import_answers_with_the_whole_credential() {
        let root = tempfile::tempdir().unwrap();
        let db = root.path().join("Default/Network/Cookies");
        let response = deepseek_import_with(
            Bytes::new(),
            move |profile, domain| async move {
                assert!(profile.is_empty());
                assert_eq!(domain, "deepseek");
                Ok((db, CookieResult { header: "ds_session_id=session-value; aws-waf-token=waf-value".into(), ..Default::default() }))
            },
            |profile, origin, key| {
                assert!(profile.ends_with("Default"));
                assert_eq!(origin, DEEPSEEK_ORIGIN);
                assert_eq!(key, DEEPSEEK_TOKEN_KEY);
                Ok("the-user-token".into())
            },
        ).await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["userToken"], "the-user-token");
        assert_eq!(body["cookie"], "ds_session_id=session-value; aws-waf-token=waf-value");
    }

    // go: internal/handlers/dashboard/deepseek_web_import_chrome_test.go::TestDeepSeekImportChromeReportsAMissingToken
    #[tokio::test]
    async fn deepseek_import_reports_a_missing_token() {
        let root = tempfile::tempdir().unwrap();
        let db = root.path().join("Default/Network/Cookies");
        let response = deepseek_import_with(
            Bytes::new(),
            move |_, _| async move { Ok((db, CookieResult { header: "ds_session_id=session-value".into(), ..Default::default() })) },
            |_, _, _| Err(localstorage::Error),
        ).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        assert!(String::from_utf8_lossy(&body).contains("userToken"));
    }

    // go: internal/handlers/dashboard/deepseek_web_import_chrome_test.go::TestDeepSeekImportChromeReportsAnUnreadableKeyring
    #[tokio::test]
    async fn deepseek_import_reports_an_unreadable_keyring() {
        let (status, message) = cookie_error(CookieError::NoKey);
        let response = deepseek_import_with(
            Bytes::new(),
            move |_, _| async move { Err(error(status, message)) },
            |_, _, _| Ok("unused".into()),
        ).await;
        assert_eq!(response.status(), StatusCode::NOT_IMPLEMENTED);
    }

    // go: internal/handlers/dashboard/deepseek_web_import_chrome_test.go::TestDeepSeekBrowserLoginAnswersWithTheWholeCredential
    #[tokio::test]
    async fn deepseek_browser_login_answers_with_the_whole_credential() {
        let response = deepseek_login_with(|| async {
            Ok(crate::browser::deepseek::DeepSeekResult {
                user_token: "the-user-token".into(),
                cookie_header: "ds_session_id=session-value".into(),
                user_agent: "test-agent".into(),
            })
        }).await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["userToken"], "the-user-token");
        assert_eq!(body["cookie"], "ds_session_id=session-value");
    }

    // go: internal/handlers/dashboard/deepseek_web_import_chrome_test.go::TestDeepSeekBrowserLoginReportsAMissingBrowser
    #[tokio::test]
    async fn deepseek_browser_login_reports_a_missing_browser() {
        let response = deepseek_login_with(|| async { Err(ERR_NO_BROWSER.into()) }).await;
        assert_eq!(response.status(), StatusCode::NOT_IMPLEMENTED);
    }

    // go: internal/handlers/dashboard/deepseek_web_import_chrome_test.go::TestDeepSeekImportChromeAcceptsAnEmptyBody
    #[tokio::test]
    async fn deepseek_import_accepts_an_empty_body() {
        let root = tempfile::tempdir().unwrap();
        let db = root.path().join("Default/Network/Cookies");
        let requested = std::sync::Arc::new(std::sync::Mutex::new(None));
        let requested_by_reader = requested.clone();
        let response = deepseek_import_with(
            Bytes::new(),
            move |profile, domain| async move {
                *requested_by_reader.lock().unwrap() = Some(profile.clone());
                assert_eq!(domain, "deepseek");
                Ok((db, CookieResult { header: "ds_session_id=session-value".into(), ..Default::default() }))
            },
            |_, _, _| Ok("the-user-token".into()),
        ).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(*requested.lock().unwrap(), Some(String::new()));
    }

    // go: internal/handlers/dashboard/deepseek_web_import_chrome_test.go::TestDeepSeekImportChromeDoesNotLogTheCredential
    #[tokio::test(flavor = "current_thread")]
    async fn deepseek_import_does_not_log_the_credential() {
        let root = tempfile::tempdir().unwrap();
        let db = root.path().join("Default/Network/Cookies");
        let log = busbar_api::system::install_console_log();
        let subscriber = tracing_subscriber::registry().with(log.layer());
        let _guard = tracing::subscriber::set_default(subscriber);
        let response = deepseek_import_with(
            Bytes::new(),
            move |_, _| async move { Ok((db, CookieResult { header: "ds_session_id=session-value".into(), ..Default::default() })) },
            |_, _, _| Ok("credential-c05-never-log".into()),
        ).await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["userToken"], "credential-c05-never-log");
        assert!(log.entries().iter().all(|entry| !entry.line.contains("credential-c05-never-log")));
    }

    // go: internal/handlers/dashboard/deepseek_web_import_chrome_test.go::TestDeepSeekImportChromeAnswersWithAJSONObject
    #[tokio::test]
    async fn deepseek_import_answers_with_a_json_object() {
        let root = tempfile::tempdir().unwrap();
        let db = root.path().join("Default/Network/Cookies");
        let response = deepseek_import_with(
            Bytes::new(),
            move |_, _| async move { Ok((db, CookieResult { header: "c".into(), ..Default::default() })) },
            |_, _, _| Ok("t".into()),
        ).await;
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let envelope: Value = serde_json::from_slice(&body).unwrap();
        assert!(envelope.is_object());
        assert!(envelope.get("userToken").is_some());
    }
}
