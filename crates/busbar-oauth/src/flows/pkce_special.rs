use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use base64::Engine;
use busbar_api::ApiState;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::cursor_session;

const CURSOR_ENCRYPTED_PREFIX: &str = "cursor-safe-storage:v1:";

pub(super) fn routes(state: ApiState) -> axum::Router {
    axum::Router::new()
        .route(
            "/api/oauth/cursor/import",
            axum::routing::post(cursor_import),
        )
        .route(
            "/api/oauth/cursor/auto-import",
            axum::routing::get(cursor_auto_import),
        )
        .route(
            "/api/oauth/kimchi/authorize",
            axum::routing::get(kimchi_authorize),
        )
        .route(
            "/api/oauth/kimchi/exchange",
            axum::routing::post(kimchi_exchange),
        )
        .route("/api/oauth/gitlab/pat", axum::routing::post(gitlab_pat))
        .route("/api/oauth/iflow/cookie", axum::routing::post(iflow_cookie))
        .route(
            "/api/oauth/xiaomi-mimo/authorize",
            axum::routing::get(mimo_authorize),
        )
        .route(
            "/api/oauth/xiaomi-mimo/exchange",
            axum::routing::post(mimo_exchange),
        )
        .with_state(state)
}

async fn cursor_import(State(state): State<ApiState>, body: axum::body::Bytes) -> Response {
    let request: Value = match serde_json::from_slice(&body) {
        Ok(request) => request,
        Err(_) => return error(StatusCode::BAD_REQUEST, "invalid JSON body"),
    };
    let token = request
        .get("accessToken")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    let machine = request
        .get("machineId")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    let refresh = request
        .get("refreshToken")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    if token.is_empty() {
        return error(StatusCode::BAD_REQUEST, "access token is required");
    }
    if is_cursor_encrypted_secret(token) || is_cursor_encrypted_secret(refresh) {
        return error(
            StatusCode::BAD_REQUEST,
            "This Cursor login is encrypted at rest. Auto-import decrypts the Cursor Safe Storage keychain item; pasting the database value will not work.",
        );
    }
    if !valid_cursor_refresh(refresh) {
        return error(
            StatusCode::BAD_REQUEST,
            "Cursor refresh token must be a session_rt_ token",
        );
    }
    if machine.is_empty() {
        return error(StatusCode::BAD_REQUEST, "machine ID is required");
    }
    if !valid_cursor_token(token) {
        return error(
            StatusCode::BAD_REQUEST,
            "invalid token format: token appears too short",
        );
    }
    if !valid_cursor_machine_id(machine) {
        return error(
            StatusCode::BAD_REQUEST,
            "invalid machine ID format: expected UUID format",
        );
    }
    let dpop_json = match cursor_dpop_jwk_json(request.get("dpopJwk")) {
        Ok(encoded) => encoded,
        Err(message) => return error(StatusCode::BAD_REQUEST, message),
    };
    if !refresh.is_empty() && dpop_json.is_empty() {
        return error(
            StatusCode::BAD_REQUEST,
            "Cursor session refresh needs the DPoP key bound to the refresh token",
        );
    }
    let email = jwt_email(token);
    let name = request
        .get("name")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| cursor_name(&email));
    let (id, data) = cursor_connection_data(token, refresh, machine, &dpop_json, &email);
    save_special(&state, "cursor", &id, &name, &email, &data).await
}

/// Connection id and `data` payload shared by the pasted and auto-imported Cursor logins.
fn cursor_connection_data(
    token: &str,
    refresh: &str,
    machine: &str,
    dpop_json: &str,
    email: &str,
) -> (String, serde_json::Map<String, Value>) {
    let id = format!("cursor-{}", short_hash(token));
    let mut data = serde_json::Map::new();
    data.insert("apiKey".into(), json!(token));
    data.insert("accessToken".into(), json!(token));
    if !email.is_empty() {
        data.insert("email".into(), json!(email));
    }
    if !refresh.is_empty() {
        data.insert("refreshToken".into(), json!(refresh));
    }
    if let Some(expires_at) = jwt_exp(token)
        .and_then(|timestamp| chrono::DateTime::from_timestamp(timestamp, 0))
        .map(|timestamp| timestamp.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
    {
        data.insert("expiresAt".into(), json!(expires_at));
    }
    let mut specific = serde_json::Map::from_iter([
        ("machineId".into(), json!(machine)),
        ("authMethod".into(), json!("imported")),
    ]);
    if !dpop_json.is_empty() {
        specific.insert("dpopJwk".into(), json!(dpop_json));
    }
    // The lane's needs-refresh check reads the refresh token from providerSpecificData too.
    if !refresh.is_empty() {
        specific.insert("refreshToken".into(), json!(refresh));
    }
    data.insert("providerSpecificData".into(), Value::Object(specific));
    (id, data)
}

fn cursor_name(email: &str) -> String {
    if email.is_empty() {
        "Cursor".to_owned()
    } else {
        format!("Cursor ({email})")
    }
}

fn short_hash(value: &str) -> String {
    format!("{:x}", Sha256::digest(value.as_bytes()))[..12].to_owned()
}

/// GET /api/oauth/cursor/auto-import: read the Cursor IDE login from the local `state.vscdb`.
async fn cursor_auto_import(State(state): State<ApiState>) -> Response {
    let login = match tokio::task::spawn_blocking(read_cursor_state_db).await {
        Ok(Ok(login)) => login,
        Ok(Err(message)) => return auto_import_error(&message),
        Err(error) => return auto_import_error(&error.to_string()),
    };
    let CursorLogin {
        mut token,
        machine_id,
        mut refresh,
        dpop_key,
    } = login;
    if cursor_session::is_encrypted_secret(&token) || cursor_session::is_encrypted_secret(&refresh)
    {
        if std::env::consts::OS != "macos" {
            return error(
                StatusCode::BAD_REQUEST,
                "This Cursor login is encrypted at rest. Decrypt it on the Mac that holds the Cursor Safe Storage keychain item.",
            );
        }
        let password = match read_cursor_safe_storage_password().await {
            Ok(password) => password,
            Err(message) => return auto_import_error(&message),
        };
        match cursor_session::decrypt_safe_storage(&token, &password) {
            Ok(plain) => token = plain,
            Err(message) => return auto_import_error(&message),
        }
        if cursor_session::is_encrypted_secret(&refresh) {
            match cursor_session::decrypt_safe_storage(&refresh, &password) {
                Ok(plain) => refresh = plain,
                Err(message) => return auto_import_error(&message),
            }
        }
    }
    let dpop_json = if dpop_key.is_empty() {
        String::new()
    } else {
        match cursor_dpop_jwk_json(Some(&Value::String(dpop_key))) {
            Ok(encoded) => encoded,
            Err(message) => return auto_import_error(message),
        }
    };
    let email = jwt_email(&token);
    let name = cursor_name(&email);
    let (id, data) = cursor_connection_data(&token, &refresh, &machine_id, &dpop_json, &email);
    save_special(&state, "cursor", &id, &name, &email, &data).await
}

fn auto_import_error(message: &str) -> Response {
    error(
        StatusCode::BAD_REQUEST,
        &format!("auto-import failed: {message}"),
    )
}

async fn read_cursor_safe_storage_password() -> Result<String, String> {
    let output = tokio::process::Command::new("security")
        .args([
            "find-generic-password",
            "-s",
            "Cursor Safe Storage",
            "-a",
            "Cursor",
            "-w",
        ])
        .output()
        .await
        .map_err(|error| format!("read the Cursor Safe Storage keychain item: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "read the Cursor Safe Storage keychain item: {}",
            output.status
        ));
    }
    let password = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if password.is_empty() {
        return Err("cursor Safe Storage keychain item is empty".into());
    }
    Ok(password)
}

struct CursorLogin {
    token: String,
    machine_id: String,
    refresh: String,
    dpop_key: String,
}

fn cursor_state_paths() -> Vec<std::path::PathBuf> {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(std::path::PathBuf::from)
        .unwrap_or_default();
    let tail = |base: std::path::PathBuf| {
        ["Cursor", "Cursor - Insiders"]
            .map(|app| base.join(app).join("User/globalStorage/state.vscdb"))
            .to_vec()
    };
    match std::env::consts::OS {
        "macos" => tail(home.join("Library/Application Support")),
        "windows" => tail(
            std::env::var_os("APPDATA")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| home.join("AppData/Roaming")),
        ),
        _ => vec![home.join(".config/Cursor/User/globalStorage/state.vscdb")],
    }
}

fn read_cursor_state_db() -> Result<CursorLogin, String> {
    let mut last = String::new();
    for path in cursor_state_paths() {
        if !path.exists() {
            last = format!("not found: {}", path.display());
            continue;
        }
        match read_cursor_state_file(&path) {
            Ok(login) if !login.token.is_empty() && !login.machine_id.is_empty() => {
                return Ok(login);
            }
            Ok(_) => last = format!("token or machineId missing in {}", path.display()),
            Err(error) => last = error,
        }
    }
    Err(format!(
        "{last} (is Cursor IDE installed and logged in on this host?)"
    ))
}

fn read_cursor_state_file(path: &std::path::Path) -> Result<CursorLogin, String> {
    use rusqlite::{Connection, OpenFlags, types::ValueRef};
    let uri = format!(
        "file:{}?mode=ro&immutable=1",
        path.display()
            .to_string()
            .replace('?', "%3f")
            .replace('#', "%23")
    );
    let connection = Connection::open_with_flags(
        uri,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )
    .map_err(|error| error.to_string())?;
    let get = |key: &str| -> String {
        connection
            .query_row("SELECT value FROM itemTable WHERE key = ?1", [key], |row| {
                Ok(match row.get_ref(0)? {
                    ValueRef::Text(bytes) | ValueRef::Blob(bytes) => {
                        String::from_utf8_lossy(bytes).into_owned()
                    }
                    _ => String::new(),
                })
            })
            .unwrap_or_default()
    };
    let first = |keys: &[&str]| {
        keys.iter()
            .map(|key| get(key))
            .find(|value| !value.is_empty())
    };
    Ok(CursorLogin {
        token: first(&["cursorAuth/accessToken", "cursorAuth/token"]).unwrap_or_default(),
        refresh: get("cursorAuth/refreshToken"),
        dpop_key: get("cursorAuth/dpopKey"),
        machine_id: first(&[
            "storage.serviceMachineId",
            "storage.machineId",
            "telemetry.machineId",
        ])
        .unwrap_or_default(),
    })
}

/// Normalise an imported DPoP key to the JSON string the connection stores. Accepts a JWK object,
/// the `webcrypto-p256` wrapper, or a JSON string of either; empty input yields an empty string.
fn cursor_dpop_jwk_json(raw: Option<&Value>) -> Result<String, &'static str> {
    const INVALID: &str = "cursor DPoP key must be a P-256 private JWK";
    let parsed;
    let object = match raw {
        None | Some(Value::Null) => return Ok(String::new()),
        Some(Value::String(text)) => {
            if text.trim().is_empty() {
                return Ok(String::new());
            }
            parsed = serde_json::from_str::<Value>(text).map_err(|_| INVALID)?;
            parsed.as_object().ok_or(INVALID)?
        }
        Some(value) => value.as_object().ok_or(INVALID)?,
    };
    if !is_dpop_private_jwk(object) && !is_webcrypto_wrapper(object) {
        return Err(INVALID);
    }
    serde_json::to_string(object).map_err(|_| INVALID)
}

fn is_dpop_private_jwk(object: &serde_json::Map<String, Value>) -> bool {
    let text = |key: &str| object.get(key).and_then(Value::as_str).unwrap_or_default();
    text("kty") == "EC"
        && text("crv") == "P-256"
        && !text("x").is_empty()
        && !text("y").is_empty()
        && !text("d").is_empty()
}

fn is_webcrypto_wrapper(object: &serde_json::Map<String, Value>) -> bool {
    if object.get("kind").and_then(Value::as_str) != Some("webcrypto-p256") {
        return false;
    }
    let Some(public) = object.get("publicJwk").and_then(Value::as_object) else {
        return false;
    };
    let mut flattened = public.clone();
    flattened.insert(
        "d".into(),
        object.get("privateKeyD").cloned().unwrap_or(Value::Null),
    );
    is_dpop_private_jwk(&flattened)
}

async fn kimchi_authorize(
    axum::extract::Query(query): axum::extract::Query<std::collections::HashMap<String, String>>,
    headers: axum::http::HeaderMap,
    uri: axum::http::Uri,
) -> Response {
    let state = query
        .get("state")
        .filter(|value| !value.is_empty())
        .cloned()
        .unwrap_or_else(|| Uuid::new_v4().simple().to_string());
    let redirect = super::request_redirect(&query, &headers, &uri);
    let mut url =
        url::Url::parse("https://app.kimchi.dev/cli-auth").expect("constant Kimchi auth URL");
    url.query_pairs_mut()
        .append_pair("callback", &redirect)
        .append_pair("state", &state);
    Json(json!({"url":url.as_str(),"authUrl":url.as_str(),"state":state,"redirectUri":redirect,"flowType":"browser_token","provider":"kimchi"})).into_response()
}

async fn kimchi_exchange(State(state): State<ApiState>, body: axum::body::Bytes) -> Response {
    let request: Value = match serde_json::from_slice(&body) {
        Ok(request) => request,
        Err(_) => return error(StatusCode::BAD_REQUEST, "invalid JSON body"),
    };
    let token = request
        .get("code")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    if token.is_empty() {
        return error(StatusCode::BAD_REQUEST, "missing Kimchi token");
    }
    let validation =
        match state
            .http
            .get("https://api.cast.ai/v1/llm/openai/supported-providers")
            .timeout(std::time::Duration::from_secs(15))
            .header("Accept", "application/json")
            .bearer_auth(token)
            .send()
            .await
        {
            Ok(response) => response,
            Err(error) => return (
                StatusCode::BAD_GATEWAY,
                Json(json!({"error":format!("Kimchi token validation failed: {error} status=0")})),
            )
                .into_response(),
        };
    if validation.status() != StatusCode::OK {
        let status = validation.status();
        return (StatusCode::BAD_GATEWAY, Json(json!({"error":format!("Kimchi token validation failed: <nil> status={}", status.as_u16())}))).into_response();
    }
    drop(validation);
    let user_response = state
        .http
        .get("https://app.kimchi.dev/api/v1/me")
        .timeout(std::time::Duration::from_secs(10))
        .header("Accept", "application/json")
        .bearer_auth(token)
        .send()
        .await;
    let user = match user_response {
        Ok(response) if response.status() == StatusCode::OK => {
            response.json::<Value>().await.unwrap_or(Value::Null)
        }
        _ => Value::Null,
    };
    let user_id = user
        .get("id")
        .map(|value| {
            value
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| value.to_string())
        })
        .unwrap_or_default();
    let username = user
        .get("username")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let email = user
        .get("email")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| {
            if user_id.is_empty() {
                String::new()
            } else {
                format!("kimchi-user-{user_id}")
            }
        });
    let display = user.get("name").and_then(Value::as_str).unwrap_or_default();
    let name = request
        .get("name")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            [
                "Kimchi",
                if !display.is_empty() {
                    display
                } else if !username.is_empty() {
                    username
                } else {
                    &email
                },
            ]
            .into_iter()
            .filter(|value| !value.is_empty())
            .collect::<Vec<_>>()
            .join(" (")
        });
    let id = format!(
        "kimchi-{}",
        &format!("{:x}", Sha256::digest(token.as_bytes()))[..12]
    );
    let data = serde_json::Map::from_iter([
        ("apiKey".into(), json!(token)),
        ("accessToken".into(), json!(token)),
        ("email".into(), json!(email)),
        (
            "providerSpecificData".into(),
            json!({"authMethod":"browser_token","userId":user_id,"username":username}),
        ),
    ]);
    save_special(&state, "kimchi", &id, &name, &email, &data).await
}

async fn gitlab_pat(State(state): State<ApiState>, body: axum::body::Bytes) -> Response {
    let request: Value = match serde_json::from_slice(&body) {
        Ok(request) => request,
        Err(_) => return error(StatusCode::BAD_REQUEST, "invalid JSON body"),
    };
    let token = request
        .get("token")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    if token.is_empty() {
        return error(StatusCode::BAD_REQUEST, "Personal Access Token is required");
    }
    let base = request
        .get("baseUrl")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .trim_end_matches('/');
    let base = if base.is_empty() {
        "https://gitlab.com"
    } else {
        base
    };
    if !valid_gitlab_base_url(base) {
        return error(StatusCode::BAD_REQUEST, "invalid GitLab baseUrl");
    }
    let parsed = url::Url::parse(base).expect("validated GitLab URL");
    let response = match state
        .http
        .get(parsed.join("/api/v4/user").expect("constant GitLab path"))
        .timeout(std::time::Duration::from_secs(15))
        .header("Accept", "application/json")
        .header("Private-Token", token)
        .send()
        .await
    {
        Ok(response) => response,
        Err(error) => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({"error":format!("GitLab request failed: {error}")})),
            )
                .into_response();
        }
    };
    let status = response.status();
    let bytes = response.bytes().await.unwrap_or_default();
    if status != StatusCode::OK {
        return (StatusCode::UNAUTHORIZED, Json(json!({"error":format!("GitLab token verification failed: {}", String::from_utf8_lossy(&bytes).lines().next().unwrap_or_default())}))).into_response();
    }
    let user: Value = match serde_json::from_slice(&bytes) {
        Ok(user) => user,
        Err(_) => return error(StatusCode::BAD_GATEWAY, "invalid GitLab user response"),
    };
    let email = user
        .get("email")
        .or_else(|| user.get("public_email"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let display = user
        .get("name")
        .or_else(|| user.get("username"))
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .unwrap_or(email);
    let name = request
        .get("name")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            if display.is_empty() {
                "GitLab".to_owned()
            } else {
                format!("GitLab ({display})")
            }
        });
    let id = format!(
        "gitlab-{}",
        &format!("{:x}", Sha256::digest(token.as_bytes()))[..12]
    );
    let data = serde_json::Map::from_iter([
        ("apiKey".into(), json!(token)),
        ("accessToken".into(), json!(token)),
        ("email".into(), json!(email)),
        (
            "providerSpecificData".into(),
            json!({"username":user.get("username"),"email":email,"name":user.get("name"),"baseUrl":base,"authKind":"personal_access_token"}),
        ),
    ]);
    save_special(&state, "gitlab", &id, &name, email, &data).await
}

async fn iflow_cookie(State(state): State<ApiState>, body: axum::body::Bytes) -> Response {
    let request: Value = match serde_json::from_slice(&body) {
        Ok(request) => request,
        Err(_) => return error(StatusCode::BAD_REQUEST, "invalid JSON body"),
    };
    let cookie = request
        .get("cookie")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    if !is_iflow_cookie(cookie) {
        return error(StatusCode::BAD_REQUEST, "cookie must contain BXAuth field");
    }
    let cookie = format!("{}{}", cookie, if cookie.ends_with(';') { "" } else { ";" });
    let headers = [
        ("Accept", "application/json, text/plain, */*"),
        ("Accept-Language", "zh-CN,zh;q=0.9,en;q=0.8"),
        (
            "User-Agent",
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/91.0.4472.124 Safari/537.36",
        ),
        ("Connection", "keep-alive"),
    ];
    let get_response = match state
        .http
        .get("https://platform.iflow.cn/api/openapi/apikey")
        .timeout(std::time::Duration::from_secs(15))
        .headers(axum::http::HeaderMap::from_iter(headers.iter().map(
            |(key, value)| {
                (
                    axum::http::HeaderName::from_bytes(key.as_bytes())
                        .expect("constant header name"),
                    axum::http::HeaderValue::from_static(value),
                )
            },
        )))
        .header("Cookie", &cookie)
        .send()
        .await
    {
        Ok(response) => response,
        Err(error) => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({"error":format!("request failed: {error}")})),
            )
                .into_response();
        }
    };
    let status = get_response.status();
    let get_bytes = get_response.bytes().await.unwrap_or_default();
    if status != StatusCode::OK {
        return (StatusCode::BAD_GATEWAY, Json(json!({"error":format!("failed to fetch API key info: {}", String::from_utf8_lossy(&get_bytes).lines().next().unwrap_or_default())}))).into_response();
    }
    let get_result: Value = match serde_json::from_slice(&get_bytes) {
        Ok(result) => result,
        Err(_) => {
            return error(
                StatusCode::BAD_REQUEST,
                "API key fetch failed: invalid JSON",
            );
        }
    };
    if get_result.get("success").and_then(Value::as_bool) != Some(true) {
        return error(
            StatusCode::BAD_REQUEST,
            &format!(
                "API key fetch failed: {}",
                get_result
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
            ),
        );
    }
    let key_name = get_result
        .pointer("/data/name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if key_name.is_empty() {
        return error(StatusCode::BAD_REQUEST, "missing name in API key info");
    }
    let post_response = match state
        .http
        .post("https://platform.iflow.cn/api/openapi/apikey")
        .timeout(std::time::Duration::from_secs(15))
        .headers(axum::http::HeaderMap::from_iter(headers.iter().map(
            |(key, value)| {
                (
                    axum::http::HeaderName::from_bytes(key.as_bytes())
                        .expect("constant header name"),
                    axum::http::HeaderValue::from_static(value),
                )
            },
        )))
        .header("Cookie", &cookie)
        .header("Content-Type", "application/json")
        .header("Origin", "https://platform.iflow.cn")
        .header("Referer", "https://platform.iflow.cn/")
        .json(&json!({"name":key_name}))
        .send()
        .await
    {
        Ok(response) => response,
        Err(error) => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({"error":format!("request failed: {error}")})),
            )
                .into_response();
        }
    };
    let status = post_response.status();
    let post_bytes = post_response.bytes().await.unwrap_or_default();
    if status != StatusCode::OK {
        return (StatusCode::BAD_GATEWAY, Json(json!({"error":format!("failed to refresh API key: {}", String::from_utf8_lossy(&post_bytes).lines().next().unwrap_or_default())}))).into_response();
    }
    let result: Value = match serde_json::from_slice(&post_bytes) {
        Ok(result) => result,
        Err(_) => {
            return error(
                StatusCode::BAD_REQUEST,
                "API key refresh failed: invalid JSON",
            );
        }
    };
    if result.get("success").and_then(Value::as_bool) != Some(true) {
        return error(
            StatusCode::BAD_REQUEST,
            &format!(
                "API key refresh failed: {}",
                result
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
            ),
        );
    }
    let key = result
        .pointer("/data/apiKey")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if key.is_empty() {
        return error(StatusCode::BAD_REQUEST, "missing API key in response");
    }
    let bx_auth = cookie
        .split(';')
        .find(|part| part.trim_start().starts_with("BXAuth="))
        .map(|part| format!("{};", part.trim()));
    let name = match request
        .get("name")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
    {
        Some(name) => name.to_owned(),
        None => result
            .pointer("/data/name")
            .and_then(Value::as_str)
            .unwrap_or(key_name)
            .to_owned(),
    };
    let id = format!(
        "iflow-{}",
        &format!("{:x}", Sha256::digest(key.as_bytes()))[..12]
    );
    let data = serde_json::Map::from_iter([
        ("apiKey".into(), json!(key)),
        ("accessToken".into(), json!(key)),
        (
            "providerSpecificData".into(),
            json!({"cookie":bx_auth,"expireTime":result.pointer("/data/expireTime"),"authMethod":"cookie"}),
        ),
    ]);
    save_special(&state, "iflow", &id, &name, &name, &data).await
}

const MIMO_PLATFORM_URL: &str = "https://platform.xiaomimimo.com";
const MIMO_VERIFIER_PREFIX: &str = "mimo-x25519:";
/// DER prefix of a PKCS#8 `PrivateKeyInfo` wrapping a raw X25519 scalar (RFC 8410).
const X25519_PKCS8_PREFIX: [u8; 16] = [
    0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x6e, 0x04, 0x22, 0x04, 0x20,
];
/// DER prefix of a `SubjectPublicKeyInfo` wrapping a raw X25519 public key.
const X25519_SPKI_PREFIX: [u8; 12] = [
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x6e, 0x03, 0x21, 0x00,
];

/// GET /api/oauth/xiaomi-mimo/authorize: fresh X25519 keypair; the private half rides the verifier.
async fn mimo_authorize(
    axum::extract::Query(query): axum::extract::Query<std::collections::HashMap<String, String>>,
    headers: axum::http::HeaderMap,
    uri: axum::http::Uri,
) -> Response {
    let redirect = super::request_redirect(&query, &headers, &uri);
    let key_name = query
        .get("key_name")
        .filter(|value| !value.is_empty())
        .cloned()
        .unwrap_or_else(mimo_default_key_name);
    let mut scalar = [0u8; 32];
    rand::RngCore::fill_bytes(&mut rand::rng(), &mut scalar);
    let secret = x25519_dalek::StaticSecret::from(scalar);
    let public = x25519_dalek::PublicKey::from(&secret);
    let public_der = [&X25519_SPKI_PREFIX[..], public.as_bytes()].concat();
    let private_der = [&X25519_PKCS8_PREFIX[..], &secret.to_bytes()].concat();
    let verifier = format!(
        "{MIMO_VERIFIER_PREFIX}{}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(private_der)
    );
    let mut url = url::Url::parse(&format!("{MIMO_PLATFORM_URL}/authorize")).expect("constant URL");
    url.query_pairs_mut()
        .append_pair(
            "pk",
            &base64::engine::general_purpose::STANDARD.encode(public_der),
        )
        .append_pair("redirect_uri", &redirect)
        .append_pair("kn", "mimocode")
        .append_pair("key_name", &key_name);
    Json(json!({
        "url": url.as_str(), "authUrl": url.as_str(), "codeVerifier": verifier,
        "redirectUri": redirect, "flowType": "ecdh", "provider": "xiaomi-mimo",
    }))
    .into_response()
}

fn mimo_default_key_name() -> String {
    let host = std::env::var("HOSTNAME")
        .ok()
        .filter(|value| !value.is_empty())
        .or_else(|| std::fs::read_to_string("/etc/hostname").ok())
        .unwrap_or_default();
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        other => other,
    };
    let digest = Sha256::digest(format!("{os}-{}", host.trim()).as_bytes());
    format!("9router-xmd-{}", hex::encode(&digest[..4]))
}

/// POST /api/oauth/xiaomi-mimo/exchange: decrypt the callback blob and store the minted key.
async fn mimo_exchange(State(state): State<ApiState>, body: axum::body::Bytes) -> Response {
    let request: Value =
        serde_json::from_slice(&body[..body.len().min(1 << 20)]).unwrap_or(Value::Null);
    let text = |key: &str| request.get(key).and_then(Value::as_str).unwrap_or_default();
    let payload = match mimo_decrypt_callback(text("codeVerifier"), text("code")) {
        Ok(payload) => payload,
        Err(failure) => return error(StatusCode::BAD_REQUEST, &failure.to_string()),
    };
    if payload.sk.is_empty() {
        return error(StatusCode::BAD_GATEWAY, "missing sk in decrypted payload");
    }
    let name = match text("name") {
        "" if payload.uid.is_empty() => "Xiaomi MiMo".to_owned(),
        "" => format!("Xiaomi MiMo ({})", payload.uid),
        name => name.to_owned(),
    };
    let id = format!("xiaomi-mimo-{}", short_hash(&payload.sk));
    let mut data = serde_json::Map::from_iter([
        ("apiKey".into(), json!(payload.sk)),
        ("accessToken".into(), json!(payload.sk)),
    ]);
    if !payload.uid.is_empty() {
        data.insert("email".into(), json!(payload.uid));
    }
    let mut specific = serde_json::Map::from_iter([
        ("authMethod".into(), json!("ecdh")),
        ("uid".into(), json!(payload.uid)),
    ]);
    if !payload.url.is_empty() {
        specific.insert("url".into(), json!(payload.url));
    }
    data.insert("providerSpecificData".into(), Value::Object(specific));
    save_special(&state, "xiaomi-mimo", &id, &name, &payload.uid, &data).await
}

struct MimoPayload {
    uid: String,
    sk: String,
    url: String,
}

/// A callback decode failure. Decode errors keep their cause, so callers can inspect the type
/// instead of a flattened string.
#[derive(Debug, thiserror::Error)]
enum MimoError {
    #[error("bad verifier: {0}")]
    BadVerifier(#[source] base64::DecodeError),
    #[error("{0}")]
    Invalid(String),
}

impl From<&str> for MimoError {
    fn from(message: &str) -> Self {
        Self::Invalid(message.to_owned())
    }
}

impl From<String> for MimoError {
    fn from(message: String) -> Self {
        Self::Invalid(message)
    }
}

fn mimo_decrypt_callback(verifier: &str, code: &str) -> Result<MimoPayload, MimoError> {
    use aes_gcm::{Aes256Gcm, KeyInit, aead::Aead};
    let encoded = verifier
        .strip_prefix(MIMO_VERIFIER_PREFIX)
        .ok_or("missing key verifier; restart the login flow")?;
    let private_der = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(encoded)
        .map_err(MimoError::BadVerifier)?;
    let scalar: [u8; 32] = private_der
        .strip_prefix(&X25519_PKCS8_PREFIX[..])
        .and_then(|rest| rest.try_into().ok())
        .ok_or("bad private key")?;
    let enc = extract_mimo_u(code);
    if enc.is_empty() {
        return Err("missing u parameter in callback".into());
    }
    let raw = base64::engine::general_purpose::STANDARD
        .decode(&enc)
        .or_else(|_| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(&enc))
        .map_err(|_| "bad payload encoding".to_owned())?;
    if raw.len() < 12 + 32 + 16 + 1 {
        return Err(format!("encrypted payload too short: {} bytes", raw.len()).into());
    }
    let ephemeral: [u8; 32] = raw[12..44].try_into().map_err(|_| "bad ephemeral key")?;
    let secret = x25519_dalek::StaticSecret::from(scalar)
        .diffie_hellman(&x25519_dalek::PublicKey::from(ephemeral));
    if !secret.was_contributory() {
        return Err("ECDH failed: bad ephemeral key".into());
    }
    let key = Sha256::digest(secret.as_bytes());
    let cipher = Aes256Gcm::new_from_slice(&key).map_err(|error| error.to_string())?;
    // Node emits ciphertext || tag, which is what the AES-GCM crate expects.
    let plain = cipher
        .decrypt(aes_gcm::Nonce::from_slice(&raw[..12]), &raw[44..])
        .map_err(|_| "decrypt failed: cipher: message authentication failed".to_owned())?;
    let object: Value =
        serde_json::from_slice(&plain).map_err(|_| "bad payload JSON".to_owned())?;
    let field = |key: &str| {
        object
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    Ok(MimoPayload {
        uid: field("uid"),
        sk: field("sk"),
        url: Some(field("url"))
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "https://api.xiaomimimo.com/v1".to_owned()),
    })
}

/// The `u` blob from a raw value, a JSON object, or a callback URL/query string.
fn extract_mimo_u(code: &str) -> String {
    let text = code.trim();
    if text.is_empty() {
        return String::new();
    }
    if !text.contains(['?', '&', '=', '#', '{']) && !text.contains(' ') {
        return text.to_owned();
    }
    if text.starts_with('{') {
        return serde_json::from_str::<Value>(text)
            .ok()
            .and_then(|object| object.get("u").and_then(Value::as_str).map(str::to_owned))
            .unwrap_or_default();
    }
    let query = text.split_once('?').map_or(text, |(_, rest)| rest);
    let pairs: std::collections::HashMap<_, _> =
        url::form_urlencoded::parse(query.as_bytes()).collect();
    ["u", "access_token", "accessToken", "token"]
        .iter()
        .filter_map(|key| pairs.get(*key))
        .find(|value| !value.trim().is_empty())
        .map(|value| value.trim().to_owned())
        .unwrap_or_default()
}

async fn save_special(
    state: &ApiState,
    provider: &str,
    id: &str,
    name: &str,
    email: &str,
    data: &serde_json::Map<String, Value>,
) -> Response {
    let saved = match state.repo.get_provider_connection_by_id(id) {
        Ok(Some(_)) => serde_json::to_string(data)
            .map_err(|error| error.to_string())
            .and_then(|data| {
                state
                    .repo
                    .replace_provider_connection_payload(id, name, &data)
                    .map_err(|error| error.to_string())
            }),
        Ok(None) => state
            .repo
            .create_provider_connection(id, provider, "oauth", name, None, data)
            .map_err(|error| error.to_string()),
        Err(error) => Err(error.to_string()),
    };
    match saved {
        Ok(()) => Json(json!({"success":true,"status":"authorized","id":id,"connectionId":id,"provider":provider,"name":name,"email":email,"connection":{"id":id,"provider":provider,"email":email}})).into_response(),
        Err(error) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error":format!("failed to save connection: {error}")}))).into_response(),
    }
}

/// First email-shaped identity claim of a JWT (Go `extractEmailFromJWT`).
fn jwt_email(token: &str) -> String {
    let claims = token
        .split('.')
        .nth(1)
        .and_then(|payload| {
            let payload = payload.trim_end_matches('=');
            base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(payload)
                .ok()
        })
        .and_then(|payload| serde_json::from_slice::<Value>(&payload).ok());
    ["email", "unique_name", "preferred_username", "sub"]
        .iter()
        .filter_map(|key| claims.as_ref()?.get(*key)?.as_str())
        .find(|value| value.contains('@'))
        .unwrap_or_default()
        .to_owned()
}

fn is_cursor_encrypted_secret(value: &str) -> bool {
    value.starts_with(CURSOR_ENCRYPTED_PREFIX)
}

fn valid_cursor_machine_id(value: &str) -> bool {
    let normalized = value.to_ascii_lowercase().replace('-', "");
    normalized.len() >= 32
        && normalized
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn valid_cursor_token(value: &str) -> bool {
    value.len() >= 50 && !value.starts_with(CURSOR_ENCRYPTED_PREFIX)
}

fn valid_cursor_refresh(value: &str) -> bool {
    value.is_empty() || value.starts_with("session_rt_")
}

fn valid_gitlab_base_url(value: &str) -> bool {
    url::Url::parse(value)
        .is_ok_and(|url| matches!(url.scheme(), "http" | "https") && url.host_str().is_some())
}

fn is_iflow_cookie(value: &str) -> bool {
    !value.is_empty() && value.contains("BXAuth=")
}

fn jwt_exp(token: &str) -> Option<i64> {
    let payload = token.split('.').nth(1)?;
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload)
        .ok()?;
    let claims = serde_json::from_slice::<Value>(&payload).ok()?;
    claims.get("exp")?.as_i64()
}
fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({"error":message}))).into_response()
}

pub(super) async fn device_start(
    State(state): State<ApiState>,
    Path(provider): Path<String>,
) -> Response {
    match provider.as_str() {
        "nous" => nous_start(&state).await,
        "glm" => glm_start(&state).await,
        _ => error(StatusCode::BAD_REQUEST, "unsupported provider"),
    }
}

pub(super) async fn device_poll(
    State(state): State<ApiState>,
    Path(provider): Path<String>,
    body: axum::body::Bytes,
) -> Response {
    let request: Value = match serde_json::from_slice(&body) {
        Ok(request) => request,
        Err(_) => return error(StatusCode::BAD_REQUEST, "invalid JSON body"),
    };
    match provider.as_str() {
        "nous" => nous_poll(&state, &request).await,
        "glm" => glm_poll(&state, &request).await,
        _ => error(StatusCode::BAD_REQUEST, "unsupported provider"),
    }
}

async fn nous_start(state: &ApiState) -> Response {
    let response = match state
        .http
        .post("https://portal.nousresearch.com/api/oauth/device/code")
        .header("Accept", "application/json")
        .form(&[
            ("client_id", "hermes-cli"),
            ("scope", "inference:invoke inference:mint_agent_key"),
        ])
        .send()
        .await
    {
        Ok(response) => response,
        Err(cause) => {
            return error(
                StatusCode::BAD_GATEWAY,
                &format!("nous device code request failed: {cause}"),
            );
        }
    };
    let status = response.status();
    let data: Value = match response.json().await {
        Ok(data) => data,
        Err(_) => {
            return error(
                StatusCode::BAD_GATEWAY,
                "nous device code response unusable",
            );
        }
    };
    if !status.is_success() {
        return error(StatusCode::BAD_GATEWAY, "nous device code request failed");
    }
    let device_code = data
        .get("device_code")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let user_code = data
        .get("user_code")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let verify = data
        .get("verification_uri")
        .or_else(|| data.get("verification_url"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    if device_code.is_empty() || user_code.is_empty() || verify.is_empty() {
        return error(
            StatusCode::BAD_GATEWAY,
            "nous device code response unusable",
        );
    }
    Json(json!({"device_code":device_code,"user_code":user_code,"verification_uri":verify,"verification_uri_complete":data.get("verification_uri_complete").and_then(Value::as_str).unwrap_or(verify),"expires_in":data.get("expires_in").and_then(Value::as_i64).filter(|value|*value>0).unwrap_or(900),"interval":data.get("interval").and_then(Value::as_i64).filter(|value|*value>0).unwrap_or(5)})).into_response()
}

async fn nous_poll(state: &ApiState, request: &Value) -> Response {
    let code = request
        .get("code")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if code.is_empty() {
        return error(StatusCode::BAD_REQUEST, "authorization_pending");
    }
    let response = match state
        .http
        .post("https://portal.nousresearch.com/api/oauth/token")
        .header("Accept", "application/json")
        .form(&[
            ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
            ("client_id", "hermes-cli"),
            ("device_code", code),
        ])
        .send()
        .await
    {
        Ok(response) => response,
        Err(cause) => return error(StatusCode::BAD_GATEWAY, &format!("poll_failed: {cause}")),
    };
    let status = response.status();
    let tokens: Value = match response.json().await {
        Ok(tokens) => tokens,
        Err(_) => return error(StatusCode::BAD_GATEWAY, "failed to decode token response"),
    };
    let token_error = tokens
        .get("error")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if token_error == "authorization_pending" || token_error == "slow_down" {
        return error(StatusCode::BAD_REQUEST, token_error);
    }
    if !status.is_success() {
        return error(
            StatusCode::BAD_GATEWAY,
            "unexpected HTTP status from Nous token endpoint",
        );
    }
    let access = tokens
        .get("access_token")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if access.is_empty() {
        return error(
            StatusCode::BAD_GATEWAY,
            "no access_token in the Nous token reply",
        );
    }
    let agent = state
        .http
        .post("https://portal.nousresearch.com/api/oauth/agent-key")
        .header("Accept", "application/json")
        .header("Content-Type", "application/json")
        .header("Authorization", format!("Bearer {access}"))
        .json(&json!({"min_ttl_seconds":7200}))
        .send()
        .await
        .ok();
    let agent_data: Option<Value> = match agent {
        Some(response) if response.status().is_success() => response.json::<Value>().await.ok(),
        _ => None,
    };
    let api_key = agent_data
        .as_ref()
        .and_then(|value| value.get("api_key"))
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .unwrap_or(access);
    Json(json!({"access_token":access,"refresh_token":tokens.get("refresh_token"),"expires_in":tokens.get("expires_in").and_then(Value::as_i64).filter(|value|*value>0).unwrap_or(3600),"api_key":api_key,"inferenceBaseUrl":"https://inference-api.nousresearch.com/v1","agentKeyId":agent_data.as_ref().and_then(|value|value.get("key_id")),"agentKeyExpiresAt":agent_data.as_ref().and_then(|value|value.get("expires_at"))})).into_response()
}

async fn glm_start(state: &ApiState) -> Response {
    let mut random = [0u8; 32];
    rand::fill(&mut random);
    let poll_token = random
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let response = match state
        .http
        .post("https://zcode.z.ai/api/v1/oauth/cli/init")
        .header("Authorization", format!("Bearer {poll_token}"))
        .json(&json!({"provider":"zai"}))
        .send()
        .await
    {
        Ok(response) => response,
        Err(cause) => {
            return error(
                StatusCode::BAD_GATEWAY,
                &format!("ZCode OAuth init failed: {cause}"),
            );
        }
    };
    let status = response.status();
    let data: Value = match response.json().await {
        Ok(data) => data,
        Err(_) => {
            return error(
                StatusCode::BAD_GATEWAY,
                "ZCode OAuth init response unusable",
            );
        }
    };
    if !status.is_success() || data.get("code").and_then(Value::as_i64).unwrap_or(0) != 0 {
        return error(StatusCode::BAD_GATEWAY, "ZCode OAuth init failed");
    }
    let inner = data.get("data").unwrap_or(&Value::Null);
    let flow = inner
        .get("flow_id")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let url = inner
        .get("authorize_url")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if flow.is_empty() || url.is_empty() {
        return error(
            StatusCode::BAD_GATEWAY,
            "ZCode OAuth init response missing flow_id/authorize_url",
        );
    }
    let expiry = inner
        .get("expires_at")
        .and_then(Value::as_f64)
        .unwrap_or_default();
    let expires = if expiry > 1e12 {
        ((expiry as i64 - chrono::Utc::now().timestamp_millis()) / 1000).max(0)
    } else if expiry > 0.0 {
        (expiry as i64 - chrono::Utc::now().timestamp()).max(0)
    } else {
        300
    };
    Json(json!({"device_code":flow,"user_code":"","verification_uri":url,"verification_uri_complete":url,"expires_in":expires,"interval":inner.get("poll_interval_sec").and_then(Value::as_i64).filter(|value|*value>0).unwrap_or(3),"session":{"zcodePollToken":poll_token,"expiresIn":inner.get("expires_in")}})).into_response()
}

async fn glm_poll(state: &ApiState, request: &Value) -> Response {
    let code = request
        .get("code")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let session = request.get("session").unwrap_or(&Value::Null);
    let token = session
        .get("zcodePollToken")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if token.is_empty() {
        return error(
            StatusCode::BAD_REQUEST,
            "access_denied: missing ZCode poll token — restart the login flow",
        );
    };
    if code.is_empty() {
        return error(StatusCode::BAD_REQUEST, "authorization_pending");
    };
    let escaped = url::form_urlencoded::byte_serialize(code.as_bytes()).collect::<String>();
    let response = match state
        .http
        .get(format!(
            "https://zcode.z.ai/api/v1/oauth/cli/poll/{escaped}"
        ))
        .header("Authorization", format!("Bearer {token}"))
        .send()
        .await
    {
        Ok(response) => response,
        Err(cause) => return error(StatusCode::BAD_GATEWAY, &format!("poll_failed: {cause}")),
    };
    if response.status() == StatusCode::NOT_FOUND {
        return error(StatusCode::BAD_REQUEST, "authorization_pending");
    };
    if !response.status().is_success() {
        return error(StatusCode::BAD_GATEWAY, "poll_failed");
    };
    let data: Value = match response.json().await {
        Ok(data) => data,
        Err(_) => {
            return error(
                StatusCode::BAD_GATEWAY,
                "failed to decode ZCode poll response",
            );
        }
    };
    if data.get("code").and_then(Value::as_i64).unwrap_or(0) != 0 {
        return error(
            StatusCode::BAD_GATEWAY,
            "access_denied: ZCode authorization failed",
        );
    };
    let inner = data.get("data").unwrap_or(&Value::Null);
    match inner
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_default()
    {
        "pending" => return error(StatusCode::BAD_REQUEST, "authorization_pending"),
        "failed" => {
            return error(
                StatusCode::BAD_REQUEST,
                "access_denied: ZCode authorization failed or was cancelled",
            );
        }
        "ready" => {}
        _ => return error(StatusCode::BAD_REQUEST, "authorization_pending"),
    };
    let zai = inner.get("zai").unwrap_or(&Value::Null);
    let access = zai
        .get("access_token")
        .or_else(|| inner.get("accessToken"))
        .or_else(|| inner.get("access_token"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    if access.is_empty() {
        return error(
            StatusCode::BAD_GATEWAY,
            "access_denied: ZCode poll response missing access token",
        );
    };
    Json(json!({"access_token":access,"refresh_token":zai.get("refresh_token"),"expires_in":3600,"authMethod":"cli_poll","zcodeJwtToken":inner.get("token"),"user":inner.get("user")})).into_response()
}

#[cfg(test)]
#[path = "p1_special_tests.rs"]
mod p1_special_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_machine_ids_require_compact_uuid_and_tokens_require_length() {
        let machine = "12345678-1234-1234-1234-123456789012";
        assert!(valid_cursor_machine_id(machine));
        assert!(!valid_cursor_machine_id("nope"));
        assert!(!valid_cursor_machine_id("1234567812341234123412345678901z"));
        assert!(valid_cursor_token(&"x".repeat(50)));
        assert!(!valid_cursor_token("short"));
        assert!(valid_cursor_refresh("session_rt_x"));
        assert!(!valid_cursor_refresh("not-a-session-rt"));
    }

    #[test]
    fn gitlab_base_url_requires_http_origin() {
        assert!(valid_gitlab_base_url("https://gitlab.example.com"));
        assert!(!valid_gitlab_base_url("file:///etc/passwd"));
        assert!(!valid_gitlab_base_url("ftp://gitlab.example.com"));
        assert!(!valid_gitlab_base_url("https://"));
    }

    #[test]
    fn iflow_cookie_requires_bxauth_cookie() {
        assert!(is_iflow_cookie("BXAuth=secret"));
        assert!(!is_iflow_cookie("nope"));
        assert!(!is_iflow_cookie(""));
    }
}
