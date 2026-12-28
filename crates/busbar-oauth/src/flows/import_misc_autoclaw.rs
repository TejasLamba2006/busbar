use axum::{
    Json, Router,
    body::Bytes,
    extract::{Query, State},
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post},
};
use md5::Digest;
use busbar_api::ApiState;
use serde_json::{Map, Value, json};
use std::{collections::HashMap, sync::Arc};
use uuid::Uuid;

use super::{connection_id, error, save};

const ORIGIN: &str = "https://autoglm-api.autoglm.ai";
const APP_KEY: &str = "38d2391985e2369a5fb8227d8e6cd5e5";
const CAPTCHA_CONFIG: &str = "/userapi/overseasv1/oauth-captcha-config";

pub(super) fn routes(state: ApiState) -> Router {
    Router::new()
        .route("/api/oauth/autoclaw/captcha-config", get(captcha_config))
        .route("/api/oauth/autoclaw/authorize", get(authorize))
        .route("/api/oauth/autoclaw/exchange", post(exchange))
        .with_state(state)
}

async fn captcha_config(State(state): State<ApiState>) -> axum::response::Response {
    captcha_config_at(&state, ORIGIN).await
}

async fn captcha_config_at(state: &ApiState, origin: &str) -> axum::response::Response {
    match upstream_at(state, origin, CAPTCHA_CONFIG, &json!({}), "en").await {
        Ok(data) => {
            let payload = data.get("data").unwrap_or(&Value::Null);
            Json(json!({"enabled":payload.get("enabled").and_then(Value::as_bool).unwrap_or(false),"region":payload.get("region"),"prefix":payload.get("prefix"),"sceneId":payload.get("scene_id")})).into_response()
        }
        Err(message) => error(StatusCode::BAD_GATEWAY, message),
    }
}

async fn authorize(
    State(state): State<ApiState>,
    Query(query): Query<HashMap<String, String>>,
) -> axum::response::Response {
    authorize_with(
        &state,
        &query,
        crate::flows::autoclaw_loopback::shared(),
        ORIGIN,
    )
    .await
}

async fn authorize_with(
    state: &ApiState,
    query: &HashMap<String, String>,
    loopback: Arc<crate::flows::autoclaw_loopback::AutoClawLoopback>,
    origin: &str,
) -> axum::response::Response {
    if let Err(failure) = loopback.start().await {
        return error(
            StatusCode::CONFLICT,
            format!("autoclaw oauth: local callback listener: {failure}"),
        );
    }
    let device_id = Uuid::new_v4().to_string();
    let mut body = json!({"navigate_uri":"http://localhost:18432/auth/callback-zai","source_id":"autoclaw","device_id":device_id});
    if let Some(proof) = query
        .get("captcha_proof")
        .map(|proof| proof.trim())
        .filter(|proof| !proof.is_empty())
    {
        body["ali_captcha_verify_param"] = json!(proof);
    }
    match upstream_at(
        state,
        origin,
        "/userapi/overseasv1/zai-oauth-url",
        &body,
        "zh-CN",
    )
    .await
    {
        Ok(data) => {
            let payload = data.get("data").unwrap_or(&Value::Null);
            let Some(url) = payload
                .get("oauth_url")
                .and_then(Value::as_str)
                .filter(|url| !url.is_empty())
            else {
                loopback.release();
                return error(StatusCode::BAD_GATEWAY, "autoclaw oauth: missing oauth_url");
            };
            let returned = payload
                .get("state")
                .and_then(Value::as_str)
                .filter(|state| !state.is_empty())
                .or_else(|| query.get("state").map(String::as_str))
                .unwrap_or_default();
            Json(json!({"url":url,"authUrl":url,"state":returned,"redirectUri":"http://localhost:18432/auth/callback-zai","flowType":"authorization_code","provider":"autoclaw","deviceId":device_id})).into_response()
        }
        Err(message) => {
            loopback.release();
            error(StatusCode::BAD_GATEWAY, message)
        }
    }
}

async fn exchange(State(state): State<ApiState>, body: Bytes) -> axum::response::Response {
    exchange_with(&state, &body, ORIGIN).await
}

async fn exchange_with(state: &ApiState, body: &[u8], origin: &str) -> axum::response::Response {
    let Ok(request) = serde_json::from_slice::<Value>(body) else {
        return error(StatusCode::BAD_REQUEST, "invalid JSON body");
    };
    let code = request
        .get("code")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if code.is_empty() {
        return error(StatusCode::BAD_REQUEST, "missing code parameter");
    }
    let device = request
        .get("deviceId")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let payload = json!({"code":code,"state":request.get("state").and_then(Value::as_str).unwrap_or_default(),"navigate_uri":request.get("redirectUri").and_then(Value::as_str).filter(|v|!v.is_empty()).unwrap_or("http://localhost:18432/auth/callback-zai"),"source_id":"autoclaw","device_id":device});
    let data = match upstream_at(
        state,
        origin,
        "/userapi/overseasv1/zai-oauth-login",
        &payload,
        "zh-CN",
    )
    .await
    {
        Ok(data) => data,
        Err(message) => return error(StatusCode::BAD_GATEWAY, message),
    };
    let tokens = data.get("data").unwrap_or(&Value::Null);
    let access = tokens
        .get("access_token")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let refresh = tokens
        .get("refresh_token")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if access.is_empty() || refresh.is_empty() {
        return error(StatusCode::BAD_GATEWAY, "autoclaw oauth: missing tokens");
    }
    let id = connection_id("autoclaw", access);
    let api_key = format!("{refresh}|{device}|{APP_KEY}");
    let mut connection = Map::from_iter([
        ("apiKey".into(), json!(api_key)),
        ("accessToken".into(), json!(access)),
        ("refreshToken".into(), json!(refresh)),
        (
            "providerSpecificData".into(),
            json!({"authMethod":"oauth","deviceId":device,"userId":tokens.get("user_id")}),
        ),
        (
            "expiresAt".into(),
            json!((chrono::Utc::now() + chrono::Duration::hours(20)).to_rfc3339()),
        ),
    ]);
    let email = profile_email_at(state, origin, device, access).await;
    if !email.is_empty() {
        connection.insert("email".into(), json!(email));
    }
    let requested = request
        .get("name")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
        .unwrap_or("autoclaw");
    let name = if email.is_empty() {
        tokens
            .get("user_id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .unwrap_or(requested)
    } else {
        &email
    };
    if let Err(message) = save(state, &id, "autoclaw", name, &connection) {
        return error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("save connection: {message}"),
        );
    }
    Json(json!({"status":"ok","connectionId":id,"provider":"autoclaw"})).into_response()
}

async fn profile_email_at(state: &ApiState, origin: &str, device: &str, access: &str) -> String {
    let Ok(response) = state
        .http
        .post(format!("{origin}/userapi/v1/user-profile"))
        .header("User-Agent", "node")
        .header("Authorization", access)
        .json(&json!({"source_id":"autoclaw","device_id":device}))
        .send()
        .await
    else {
        return String::new();
    };
    let Ok(data) = response.json::<Value>().await else {
        return String::new();
    };
    if data.get("code").and_then(Value::as_i64) != Some(0) {
        return String::new();
    }
    data.pointer("/data/email")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_owned()
}

async fn upstream_at(
    state: &ApiState,
    origin: &str,
    path: &str,
    body: &Value,
    language: &str,
) -> Result<Value, String> {
    let timestamp = chrono::Utc::now().timestamp().to_string();
    let signature = format!(
        "{:x}",
        md5::Md5::digest(format!("100003&{timestamp}&{APP_KEY}").as_bytes())
    );
    let response=state.http.post(format!("{origin}{path}")).header("User-Agent","Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0 Safari/537.36").header("X-Auth-Appid","100003").header("X-Auth-TimeStamp",&timestamp).header("X-Auth-Sign",signature).header("X-Product","autoclaw").header("X-Version","2.6.1").header("X-Tm","win").header("X-Lang",language).json(body).send().await.map_err(|error|format!("autoclaw oauth: request: {error}"))?;
    let status = response.status();
    let bytes = response
        .bytes()
        .await
        .map_err(|error| format!("autoclaw oauth: read: {error}"))?;
    let data:Value=serde_json::from_slice(&bytes).map_err(|_|format!("autoclaw oauth: non-JSON response (HTTP {}, {}); the gateway WAF may be blocking the request",status.as_u16(),String::from_utf8_lossy(&bytes[..bytes.len().min(60)])))?;
    if status != StatusCode::OK {
        return Err(format!(
            "autoclaw oauth: HTTP {}: {}",
            status.as_u16(),
            String::from_utf8_lossy(&bytes[..bytes.len().min(200)])
        ));
    }
    if data
        .get("code")
        .and_then(Value::as_i64)
        .is_some_and(|code| code != 0)
    {
        let code = data["code"].as_i64().unwrap_or_default();
        return Err(match code {631002=>"autoclaw oauth: upstream requires an Aliyun captcha proof (code 631002 is a decoy 'version unsupported' message); complete the verification in the browser".into(),630014=>"autoclaw oauth: captcha challenge required — complete the verification in the browser".into(),_=>format!("autoclaw oauth: business code {code}")});
    }
    Ok(data)
}

#[cfg(test)]
#[path = "oauth1_autoclaw.rs"]
mod tests;
