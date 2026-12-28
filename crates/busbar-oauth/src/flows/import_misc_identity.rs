use axum::{
    Json, Router,
    body::Bytes,
    extract::{Query, State},
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post},
};
use busbar_api::ApiState;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use url::Url;
use uuid::Uuid;

use super::{connection_id, error, save};
use crate::flows::pkce_core::{connection_display_name, upsert_exchange_connection};

#[cfg(test)]
#[path = "oauth_ports_ide_tests.rs"]
mod oauth_ports_tests;

const TRAE_GUIDANCE: [&str; 3] = [
    "https://api.marscode.com/cloudide/api/v3/trae/GetLoginGuidance",
    "https://api.trae.ai/cloudide/api/v3/trae/GetLoginGuidance",
    "https://www.trae.ai/cloudide/api/v3/trae/GetLoginGuidance",
];
const TRAE_ORIGINS: [&str; 4] = [
    "https://api.marscode.com",
    "https://api.trae.ai",
    "https://www.trae.ai",
    "https://www.marscode.com",
];

pub(super) fn routes(state: ApiState) -> Router {
    Router::new()
        .route("/api/oauth/trae/authorize", get(trae_authorize))
        .route("/api/oauth/trae/exchange", post(trae_exchange))
        .route("/api/oauth/windsurf/authorize", get(windsurf_authorize))
        .route("/api/oauth/windsurf/exchange", post(windsurf_exchange))
        .route("/api/oauth/workbuddy/authorize", get(workbuddy_authorize))
        .route("/api/oauth/workbuddy/poll", post(workbuddy_poll))
        .with_state(state)
}

async fn trae_authorize(
    State(state): State<ApiState>,
    Query(query): Query<HashMap<String, String>>,
) -> axum::response::Response {
    let trace = query
        .get("state")
        .filter(|v| !v.is_empty())
        .cloned()
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    let mut login_host = String::new();
    let mut last_error = String::new();
    for endpoint in TRAE_GUIDANCE {
        let result = state
            .http
            .post(endpoint)
            .header("User-Agent", "Trae/1.0.0 antigravity-cockpit-tools")
            .json(&json!({"loginTraceID":trace,"login_trace_id":trace}))
            .send()
            .await;
        let Ok(response) = result else {
            last_error = format!("{endpoint} request failed");
            continue;
        };
        if response.status() != StatusCode::OK {
            last_error = format!("{endpoint} status {}", response.status().as_u16());
            continue;
        }
        let Ok(data) = response.json::<Value>().await else {
            last_error = format!("{endpoint} invalid JSON");
            continue;
        };
        for path in [
            &["Result", "LoginHost"][..],
            &["Result", "loginHost"][..],
            &["Result", "LoginURL"][..],
            &["result", "loginHost"][..],
            &["data", "Result", "LoginHost"][..],
            &["data", "loginHost"][..],
            &["LoginHost"][..],
            &["loginHost"][..],
        ] {
            let value = path.iter().try_fold(&data, |value, key| value.get(*key));
            if let Some(value) = value.and_then(Value::as_str).filter(|s| !s.is_empty()) {
                login_host = value.to_owned();
                break;
            }
        }
        if !login_host.is_empty() {
            break;
        }
        last_error = format!("{endpoint} missing LoginHost");
    }
    if login_host.is_empty() {
        return error(
            StatusCode::BAD_GATEWAY,
            format!("Trae GetLoginGuidance failed: {last_error}"),
        );
    }
    let machine = Uuid::new_v4().to_string();
    let host = if login_host.starts_with("http") {
        login_host.clone()
    } else {
        format!("https://{}", login_host.trim_start_matches('/'))
    };
    let Ok(mut auth) = Url::parse(&format!(
        "{}{}",
        host.trim_end_matches('/'),
        "/authorization"
    )) else {
        return error(
            StatusCode::BAD_GATEWAY,
            "Trae GetLoginGuidance returned invalid LoginHost",
        );
    };
    auth.query_pairs_mut().extend_pairs([
        ("login_version", "1"),
        ("auth_from", "trae"),
        ("login_channel", "native_ide"),
        ("plugin_version", "local"),
        ("auth_type", "local"),
        ("client_id", "ono9krqynydwx5"),
        ("redirect", "0"),
        ("login_trace_id", &trace),
        ("auth_callback_url", "http://localhost:8080/callback"),
        ("machine_id", &machine),
        ("device_id", "0"),
        ("x_device_id", "0"),
        ("x_machine_id", &machine),
        ("x_device_brand", "unknown"),
        ("x_device_type", "unknown"),
        ("x_os_version", "unknown"),
        ("x_env", ""),
        ("x_app_version", "3.5.54"),
        ("x_app_type", "stable"),
    ]);
    Json(json!({"url":auth.as_str(),"authUrl":auth.as_str(),"state":trace,"loginTraceId":trace,"loginHost":login_host,"redirectUri":"http://localhost:8080/callback","flowType":"authorization_code","provider":"trae"})).into_response()
}

/// Go `traeStr`: the trimmed string at a key path, or empty.
fn trae_str(data: &Value, path: &[&str]) -> String {
    path.iter()
        .try_fold(data, |value, key| value.get(*key))
        .and_then(Value::as_str)
        .map(|text| text.trim().to_owned())
        .unwrap_or_default()
}

/// Go `firstNonEmpty` over several key paths.
fn trae_first(data: &Value, paths: &[&[&str]]) -> String {
    paths
        .iter()
        .map(|path| trae_str(data, path))
        .find(|text| !text.is_empty())
        .unwrap_or_default()
}

/// Go `trimTokenPrefix`: strips a leading "Cloud-IDE-JWT " or "Bearer " (case-insensitive).
fn trim_token_prefix(text: &str) -> &str {
    for prefix in ["cloud-ide-jwt ", "bearer "] {
        if text.len() >= prefix.len()
            && text.is_char_boundary(prefix.len())
            && text[..prefix.len()].eq_ignore_ascii_case(prefix)
        {
            return text[prefix.len()..].trim();
        }
    }
    text
}

/// The first non-blank value of `keys` in a callback's query (or fragment) string.
fn callback_values(raw: &str) -> impl Fn(&[&str]) -> String {
    let text = raw.trim();
    let query = match text.split_once('?') {
        Some((_, query)) => query,
        None => text.strip_prefix('#').unwrap_or(text),
    };
    let values = url::form_urlencoded::parse(query.as_bytes())
        .into_owned()
        .collect::<Vec<_>>();
    move |keys| {
        keys.iter()
            .find_map(|key| {
                values
                    .iter()
                    .find(|(name, _)| name == key)
                    .map(|(_, value)| value.trim().to_owned())
                    .filter(|value| !value.is_empty())
            })
            .unwrap_or_default()
    }
}

/// Go `parseTraeCallback`: `(refreshToken, cloud-ide token)` from a pasted callback.
fn parse_trae_callback(raw: &str) -> Result<(String, String), String> {
    let pick = callback_values(raw);
    let failure = pick(&["error", "error_code", "errorCode"]);
    if !failure.is_empty() {
        let detail = pick(&["error_description", "error_desc", "message"]);
        return Err(if detail.is_empty() {
            format!("Trae auth failed: {failure}")
        } else {
            format!("Trae auth failed: {failure} ({detail})")
        });
    }
    let refresh = pick(&["refreshToken", "refresh_token", "RefreshToken"]);
    if refresh.is_empty() {
        return Err("Trae callback missing refreshToken".into());
    }
    if pick(&["loginHost", "login_host", "LoginHost", "host", "consoleHost"]).is_empty() {
        return Err("Trae callback missing loginHost".into());
    }
    let cloud = pick(&[
        "x-cloudide-token",
        "xCloudideToken",
        "accessToken",
        "access_token",
        "token",
    ]);
    Ok((refresh, cloud))
}

const TRAE_USER_AGENT: &str = "Trae/1.0.0 antigravity-cockpit-tools";
const TRAE_EXCHANGE_PATH: &str = "/cloudide/api/v3/trae/oauth/ExchangeToken";
const TRAE_USER_INFO_PATH: &str = "/cloudide/api/v3/trae/GetUserInfo";

/// Go `traePostJSON`: the body is only read when the status is 200.
async fn trae_post(
    state: &ApiState,
    url: &str,
    body: &Value,
    cloud_token: &str,
) -> Result<Value, String> {
    let mut request = state
        .http
        .post(crate::endpoint::endpoint(url).as_ref())
        .timeout(std::time::Duration::from_secs(15))
        .header("Accept", "application/json")
        .header("User-Agent", TRAE_USER_AGENT)
        .json(body);
    if !cloud_token.is_empty() {
        request = request.header("x-cloudide-token", cloud_token);
    }
    let response = request.send().await.map_err(|error| error.to_string())?;
    let status = response.status().as_u16();
    if status != 200 {
        return Err(format!("status={status}"));
    }
    let bytes = response.bytes().await.map_err(|error| error.to_string())?;
    serde_json::from_slice(&bytes[..bytes.len().min(1 << 20)]).map_err(|_| "invalid JSON".into())
}

async fn trae_exchange(State(state): State<ApiState>, body: Bytes) -> axum::response::Response {
    let request: Value =
        serde_json::from_slice(&body[..body.len().min(1 << 20)]).unwrap_or(Value::Null);
    let text = |key: &str| request.get(key).and_then(Value::as_str).unwrap_or_default();
    let trimmed = text("code").trim();
    if trimmed.is_empty() {
        return error(StatusCode::BAD_REQUEST, "missing code parameter");
    }
    let (mut access, mut refresh) = (String::new(), String::new());
    let is_callback = trimmed.contains('?')
        || trimmed.contains('&')
        || (trimmed.contains('=')
            && (trimmed.contains("refreshToken") || trimmed.contains("refresh_token")));
    if is_callback {
        let (callback_refresh, cloud_token) = match parse_trae_callback(trimmed) {
            Ok(parsed) => parsed,
            Err(message) => return error(StatusCode::BAD_REQUEST, message),
        };
        refresh = callback_refresh;
        let exchange = json!({
            "ClientID": "ono9krqynydwx5", "RefreshToken": refresh,
            "ClientSecret": "-", "UserID": "",
        });
        let mut last = String::new();
        for origin in TRAE_ORIGINS {
            let url = format!("{}{TRAE_EXCHANGE_PATH}", origin.trim_end_matches('/'));
            let data = match trae_post(&state, &url, &exchange, &cloud_token).await {
                Ok(data) => data,
                Err(failure) => {
                    last = format!("{origin} err={failure}");
                    continue;
                }
            };
            access = trae_first(
                &data,
                &[
                    &["Result", "AccessToken"],
                    &["Result", "accessToken"],
                    &["result", "access_token"],
                    &["accessToken"],
                ],
            );
            if access.is_empty() {
                let reason = trae_first(
                    &data,
                    &[
                        &["message"],
                        &["msg"],
                        &["error"],
                        &["Result", "Message"],
                    ],
                );
                last = format!(
                    "{origin} {}",
                    if reason.is_empty() { "missing AccessToken" } else { &reason }
                );
                continue;
            }
            let rotated = trae_first(
                &data,
                &[
                    &["Result", "RefreshToken"],
                    &["result", "refresh_token"],
                    &["refreshToken"],
                ],
            );
            if !rotated.is_empty() {
                refresh = rotated;
            }
            break;
        }
        if access.is_empty() {
            return error(
                StatusCode::BAD_GATEWAY,
                format!("Trae ExchangeToken failed: {last}"),
            );
        }
    } else {
        // Paste-token mode: a raw Cloud-IDE-JWT, with any Bearer-style prefix stripped.
        access = trim_token_prefix(trimmed).to_owned();
        if access.is_empty() {
            return error(StatusCode::BAD_REQUEST, "missing code parameter");
        }
    }

    // Best-effort userinfo for email and region.
    let (mut email, mut name, mut ai_region) = (String::new(), String::new(), "US-East".to_owned());
    let (mut region, mut tenant, mut user_id) = (String::new(), "marscode".to_owned(), String::new());
    for origin in TRAE_ORIGINS {
        let url = format!("{}{TRAE_USER_INFO_PATH}", origin.trim_end_matches('/'));
        let Ok(data) = trae_post(&state, &url, &json!({}), &access).await else {
            continue;
        };
        email = trae_first(
            &data,
            &[
                &["Result", "NonPlainTextEmail"],
                &["Result", "Email"],
                &["Result", "email"],
                &["email"],
                &["data", "email"],
            ],
        );
        name = trae_first(
            &data,
            &[
                &["Result", "ScreenName"],
                &["Result", "Nickname"],
                &["Result", "Name"],
                &["result", "nickname"],
                &["nickname"],
                &["name"],
            ],
        );
        let found = trae_first(
            &data,
            &[&["Result", "AIRegion"], &["Result", "aiRegion"], &["aiRegion"]],
        );
        if !found.is_empty() {
            ai_region = found;
        }
        region = trae_first(
            &data,
            &[&["Result", "Region"], &["Result", "region"], &["region"]],
        );
        let found = trae_first(
            &data,
            &[&["Result", "TenantID"], &["Result", "tenantId"], &["tenantId"]],
        );
        if !found.is_empty() {
            tenant = found;
        }
        user_id = trae_first(
            &data,
            &[&["Result", "UserID"], &["Result", "userId"], &["userId"]],
        );
        break;
    }
    let lowered = ai_region.to_lowercase();
    let scope = if lowered == "sg" || lowered.contains("singapore") {
        "marscode-sg"
    } else if lowered == "cn" || lowered.contains("china") {
        "marscode-cn"
    } else {
        "marscode-us"
    };

    let conn_name = connection_display_name("trae", text("name"), &email, &name);
    let id = connection_id("trae", &access);
    let mut data = Map::from_iter([
        ("apiKey".into(), json!(access)),
        ("accessToken".into(), json!(access)),
    ]);
    if !refresh.is_empty() {
        data.insert("refreshToken".into(), json!(refresh));
    }
    if !email.is_empty() {
        data.insert("email".into(), json!(email));
    }
    data.insert(
        "providerSpecificData".into(),
        json!({
            "authMethod": "oauth", "aiRegion": ai_region,
            "region": if region.is_empty() { ai_region.clone() } else { region },
            "tenant": tenant, "userId": user_id, "scope": scope, "webId": "", "bizUserId": "",
            "userUniqueId": "", "appLanguage": "en", "appVersion": "3.5.54",
            "userRegion": if scope == "marscode-sg" { "SG" } else { "US" },
            "userIdentity": "Free",
        }),
    );
    if let Err(message) = upsert_exchange_connection(&state, &id, "trae", &conn_name, &mut data, true) {
        return error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed to save connection: {message}"),
        );
    }
    Json(json!({"status":"authorized","id":id,"connectionId":id,"provider":"trae","name":conn_name,"email":email})).into_response()
}

async fn windsurf_authorize(
    Query(query): Query<HashMap<String, String>>,
) -> axum::response::Response {
    let redirect = query
        .get("redirect_uri")
        .cloned()
        .unwrap_or_else(|| "http://localhost:8080/callback".into());
    let state = query
        .get("state")
        .filter(|s| !s.is_empty())
        .cloned()
        .unwrap_or_else(|| Uuid::new_v4().simple().to_string());
    let Ok(mut url) = Url::parse("https://www.windsurf.com/windsurf/signin") else {
        return error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "invalid authorization URL",
        );
    };
    url.query_pairs_mut().extend_pairs([
        ("response_type", "token"),
        ("client_id", "3GUryQ7ldAeKEuD2obYnppsnmj58eP5u"),
        ("redirect_uri", &redirect),
        ("state", &state),
        ("prompt", "login"),
        ("redirect_parameters_type", "query"),
        ("workflow", "onboarding"),
    ]);
    Json(json!({"url":url.as_str(),"authUrl":url.as_str(),"state":state,"redirectUri":redirect,"flowType":"authorization_code","provider":"windsurf"})).into_response()
}

const WINDSURF_REGISTER_BASE: &str = "https://register.windsurf.com";
const WINDSURF_SEAT_PREFIX: &str = "/exa.seat_management_pb.SeatManagementService";
const WINDSURF_DEFAULT_API_SERVER: &str = "https://server.codeium.com";

/// Go `windsurfSeatPost`: one JSON call to the seat-management service.
async fn windsurf_seat_post(
    state: &ApiState,
    base: &str,
    method: &str,
    body: &Value,
) -> Result<Map<String, Value>, String> {
    let url = format!("{}{WINDSURF_SEAT_PREFIX}/{method}", base.trim_end_matches('/'));
    let response = state
        .http
        .post(crate::endpoint::endpoint(&url).as_ref())
        .timeout(std::time::Duration::from_secs(15))
        .header("Accept", "application/json")
        .header("User-Agent", "antigravity-cockpit-tools")
        .json(body)
        .send()
        .await
        .map_err(|error| error.to_string())?;
    let status = response.status().as_u16();
    let bytes = response.bytes().await.map_err(|error| error.to_string())?;
    let bytes = &bytes[..bytes.len().min(1 << 20)];
    if status != 200 {
        return Err(format!(
            "HTTP {status}: {}",
            String::from_utf8_lossy(&bytes[..bytes.len().min(200)])
        ));
    }
    serde_json::from_slice(bytes).map_err(|_| "invalid JSON".to_owned())
}

fn windsurf_str(map: &Map<String, Value>, keys: &[&str]) -> String {
    keys.iter()
        .find_map(|key| {
            map.get(*key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty())
        })
        .unwrap_or_default()
        .to_owned()
}

/// Go `parseWindsurfCallback`: the Firebase token from a pasted callback URL or fragment.
fn parse_windsurf_callback(raw: &str, expected_state: &str) -> Result<String, String> {
    let pick = callback_values(raw);
    let failure = pick(&["error"]);
    if !failure.is_empty() {
        let detail = pick(&["error_description"]);
        return Err(if detail.is_empty() {
            format!("Windsurf auth failed: {failure}")
        } else {
            format!("Windsurf auth failed: {failure} ({detail})")
        });
    }
    let token = pick(&["access_token", "token"]);
    if token.is_empty() {
        return Err("Windsurf callback missing access_token".into());
    }
    if !expected_state.is_empty() {
        let state = pick(&["state"]);
        if !state.is_empty() && state != expected_state {
            return Err("Windsurf callback state mismatch".into());
        }
    }
    Ok(token)
}

async fn windsurf_exchange(State(state): State<ApiState>, body: Bytes) -> axum::response::Response {
    let request: Value =
        serde_json::from_slice(&body[..body.len().min(1 << 20)]).unwrap_or(Value::Null);
    let text = |key: &str| request.get(key).and_then(Value::as_str).unwrap_or_default();
    let trimmed = text("code").trim();
    if trimmed.is_empty() {
        return error(StatusCode::BAD_REQUEST, "missing code parameter");
    }

    let (mut firebase, mut api_key, mut api_server, auth_method) = (
        String::new(),
        String::new(),
        String::new(),
        if trimmed.contains('?') || trimmed.contains("access_token=") {
            "oauth"
        } else {
            "imported"
        },
    );
    if auth_method == "oauth" {
        match parse_windsurf_callback(trimmed, text("state")) {
            Ok(token) => firebase = token,
            Err(message) => return error(StatusCode::BAD_REQUEST, message),
        }
    } else {
        let clean = trim_token_prefix(trimmed);
        if clean.starts_with("sk-ws-") {
            api_key = clean.to_owned();
            api_server = WINDSURF_DEFAULT_API_SERVER.to_owned();
        } else {
            firebase = clean.to_owned();
        }
    }
    if api_key.is_empty() {
        if firebase.is_empty() {
            return error(StatusCode::BAD_REQUEST, "missing access_token");
        }
        let registered = match windsurf_seat_post(
            &state,
            WINDSURF_REGISTER_BASE,
            "RegisterUser",
            &json!({"firebase_id_token": firebase}),
        )
        .await
        {
            Ok(registered) => registered,
            Err(message) => {
                return error(
                    StatusCode::BAD_GATEWAY,
                    format!("Windsurf RegisterUser failed: {message}"),
                );
            }
        };
        api_key = windsurf_str(&registered, &["apiKey", "api_key"]);
        if api_key.is_empty() {
            return error(
                StatusCode::BAD_GATEWAY,
                "Windsurf RegisterUser missing apiKey",
            );
        }
        api_server = windsurf_str(&registered, &["apiServerUrl", "api_server_url"]);
        if api_server.is_empty() {
            api_server = WINDSURF_DEFAULT_API_SERVER.to_owned();
        }
    }

    // Best-effort identity from the Firebase token; an API-key import has none to ask with.
    let (mut email, mut name) = (String::new(), String::new());
    if !firebase.is_empty()
        && let Ok(auth) = windsurf_seat_post(
            &state,
            &api_server,
            "GetOneTimeAuthToken",
            &json!({"firebaseIdToken": firebase}),
        )
        .await
    {
        let one_time = windsurf_str(&auth, &["authToken", "auth_token"]);
        if !one_time.is_empty()
            && let Ok(user) = windsurf_seat_post(
                &state,
                &api_server,
                "GetCurrentUser",
                &json!({"authToken": one_time, "includeSubscription": true}),
            )
            .await
        {
            let user = user
                .get("user")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or(user);
            email = windsurf_str(&user, &["email"]);
            name = windsurf_str(&user, &["name"]);
        }
    }

    let conn_name = connection_display_name("windsurf", text("name"), &email, &name);
    let id = connection_id("windsurf", &api_key);
    let mut specific = Map::from_iter([
        ("authMethod".into(), json!(auth_method)),
        ("apiServerUrl".into(), json!(api_server)),
    ]);
    if !firebase.is_empty() {
        specific.insert("firebaseIdToken".into(), json!(firebase));
    }
    let mut data = Map::from_iter([
        ("apiKey".into(), json!(api_key)),
        ("accessToken".into(), json!(api_key)),
    ]);
    if !email.is_empty() {
        data.insert("email".into(), json!(email));
    }
    data.insert("providerSpecificData".into(), Value::Object(specific));
    if let Err(message) =
        upsert_exchange_connection(&state, &id, "windsurf", &conn_name, &mut data, false)
    {
        return error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed to save connection: {message}"),
        );
    }
    Json(json!({"status":"authorized","id":id,"connectionId":id,"provider":"windsurf","name":conn_name,"email":email})).into_response()
}

async fn workbuddy_authorize(State(state): State<ApiState>) -> axum::response::Response {
    const STATE_URL: &str = "https://www.workbuddy.ai/v2/plugin/auth/state";
    let result = match state
        .http
        .post(STATE_URL)
        .query(&[("platform", "CLI")])
        .header("X-IDE-Type", "WorkBuddy")
        .header("X-IDE-Name", "WorkBuddy")
        .json(&json!({"platform":"CLI"}))
        .send()
        .await
    {
        Ok(response) => response,
        Err(err) => {
            return error(
                StatusCode::BAD_GATEWAY,
                format!("WorkBuddy state request failed: {err}"),
            );
        }
    };
    if result.status() != StatusCode::OK {
        return error(
            StatusCode::BAD_GATEWAY,
            format!(
                "WorkBuddy state request failed: status {}",
                result.status().as_u16()
            ),
        );
    }
    let data: Value = match result.json().await {
        Ok(value) => value,
        Err(_) => {
            return error(
                StatusCode::BAD_GATEWAY,
                "WorkBuddy state response invalid JSON",
            );
        }
    };
    let payload = data.get("data").unwrap_or(&Value::Null);
    let state = payload
        .get("state")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let url = payload
        .get("authUrl")
        .or_else(|| payload.get("url"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    if data.get("code").and_then(Value::as_i64).unwrap_or_default() != 0
        || state.is_empty()
        || url.is_empty()
    {
        return error(
            StatusCode::BAD_GATEWAY,
            format!(
                "WorkBuddy state error: {}",
                data.get("msg").unwrap_or(&Value::Null)
            ),
        );
    }
    Json(json!({"device_code":state,"user_code":"","verification_uri":url,"verification_uri_complete":url,"interval":5,"session":{}})).into_response()
}

async fn workbuddy_poll(State(state): State<ApiState>, body: Bytes) -> axum::response::Response {
    let request: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let code = request
        .get("deviceCode")
        .or_else(|| request.get("code"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    if code.is_empty() {
        return error(StatusCode::BAD_REQUEST, "device code is required");
    }
    let response = match state
        .http
        .get("https://www.workbuddy.ai/v2/plugin/auth/token")
        .query(&[("state", code)])
        .header("X-IDE-Type", "WorkBuddy")
        .header("X-IDE-Name", "WorkBuddy")
        .send()
        .await
    {
        Ok(response) => response,
        Err(err) => return error(StatusCode::BAD_GATEWAY, format!("poll_failed: {err}")),
    };
    if response.status() != StatusCode::OK {
        return error(StatusCode::BAD_GATEWAY, "request_failed");
    }
    let data: Value = match response.json().await {
        Ok(value) => value,
        Err(_) => return error(StatusCode::BAD_GATEWAY, "request_failed"),
    };
    let result = data.get("data").unwrap_or(&Value::Null);
    let code = data.get("code").and_then(Value::as_i64).unwrap_or_default();
    if code == 11217 {
        return Json(json!({"error":"authorization_pending"})).into_response();
    }
    let access = result
        .get("accessToken")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if code != 0 || access.is_empty() {
        return error(
            StatusCode::BAD_GATEWAY,
            data.get("msg")
                .or_else(|| data.get("error"))
                .and_then(Value::as_str)
                .unwrap_or_default(),
        );
    }
    let refresh = result
        .get("refreshToken")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let id = connection_id("workbuddy", access);
    let expires = result
        .get("expiresIn")
        .and_then(Value::as_i64)
        .unwrap_or(31_104_000);
    let mut data = Map::from_iter([
        ("apiKey".into(), json!(access)),
        ("accessToken".into(), json!(access)),
        ("expiresIn".into(), json!(expires)),
    ]);
    if !refresh.is_empty() {
        data.insert("refreshToken".into(), json!(refresh));
    }
    if let Err(message) = save(&state, &id, "workbuddy", "WorkBuddy", &data) {
        return error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("save connection: {message}"),
        );
    }
    Json(json!({"status":"authorized","id":id,"connectionId":id,"provider":"workbuddy"}))
        .into_response()
}

#[cfg(test)]
#[path = "oauth1_custom.rs"]
mod oauth1_custom_tests;
