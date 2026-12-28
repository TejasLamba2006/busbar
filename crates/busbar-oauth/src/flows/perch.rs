//! Perch sign-in (Busbar `src/lib/oauth/providers/perch.js`): Supabase PKCE through Perch's own
//! GoTrue proxy. The app publishes the Supabase project and its publishable key; the code goes
//! back to Perch's `/data-edge` proxy, because the project itself answers 401 "Unregistered API key".

use super::pkce_core::{
    connection_display_name, pkce_verifier, random_string, sha256_base64, short_hash,
    upsert_exchange_connection,
};
use crate::endpoint::endpoint;
use axum::{
    Json, Router,
    body::Bytes,
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use busbar_api::ApiState;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::{collections::HashMap, time::Duration};

const APP_URL: &str = "https://app.perchai.app";
const CONFIG_URL: &str = "https://app.perchai.app/api/perch-terminal/cli-auth/config";
/// The only redirect kind Perch's Supabase allows: nothing listens here, so the user pastes the
/// failed page's URL (it carries `?code=`) into the dashboard.
const REDIRECT_URI: &str = "http://127.0.0.1:53123/callback";

pub(super) fn routes(state: ApiState) -> Router {
    Router::new()
        .route("/api/oauth/perch/authorize", axum::routing::get(authorize))
        .route("/api/oauth/perch/exchange", axum::routing::post(exchange))
        .with_state(state)
}

struct AuthConfig {
    /// Token and refresh calls go through `{app}/data-edge`.
    supabase_url: String,
    anon_key: String,
    auth_url: String,
    provider: &'static str,
}

fn error(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({"error": message.into()}))).into_response()
}

async fn load_config(http: &reqwest::Client) -> Result<AuthConfig, String> {
    let response = http
        .get(endpoint(CONFIG_URL).as_ref())
        .header("Accept", "application/json")
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .map_err(|reason| format!("Perch auth config unavailable ({reason})"))?;
    let status = response.status();
    let config: Value = if status.is_success() {
        response.json().await.unwrap_or(Value::Null)
    } else {
        Value::Null
    };
    let text = |key: &str| config.get(key).and_then(Value::as_str).map(|value| value.trim().trim_end_matches('/').to_owned()).unwrap_or_default();
    let (supabase_url, anon_key) = (text("supabaseUrl"), text("supabaseAnonKey"));
    if supabase_url.is_empty() || anon_key.is_empty() {
        return Err(format!("Perch auth config unavailable (HTTP {})", status.as_u16()));
    }
    let providers: Vec<&str> = config.get("providers").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).collect();
    let app_url = Some(text("appUrl")).filter(|url| !url.is_empty()).unwrap_or_else(|| APP_URL.to_owned());
    Ok(AuthConfig {
        supabase_url: format!("{app_url}/data-edge"),
        anon_key,
        auth_url: Some(text("authUrl")).filter(|url| !url.is_empty()).unwrap_or(supabase_url),
        provider: if providers.contains(&"google") || !providers.contains(&"github") { "google" } else { "github" },
    })
}

async fn authorize(State(state): State<ApiState>, Query(query): Query<HashMap<String, String>>) -> Response {
    let config = match load_config(&state.http).await {
        Ok(config) => config,
        Err(message) => return error(StatusCode::BAD_GATEWAY, message),
    };
    let redirect_uri = query.get("redirect_uri").map(String::as_str).filter(|uri| !uri.is_empty()).unwrap_or(REDIRECT_URI);
    let verifier = pkce_verifier();
    let challenge = sha256_base64(&verifier);
    let mut params = url::form_urlencoded::Serializer::new(String::new());
    params
        .append_pair("provider", config.provider)
        .append_pair("redirect_to", redirect_uri)
        .append_pair("code_challenge", &challenge)
        .append_pair("code_challenge_method", "s256");
    if config.provider == "google" {
        params.append_pair("prompt", "select_account");
    }
    let url = format!("{}/auth/v1/authorize?{}", config.auth_url, params.finish());
    Json(json!({
        "url": url,
        "authUrl": url,
        "state": random_string(32),
        "codeVerifier": verifier,
        "codeChallenge": challenge,
        "redirectUri": redirect_uri,
        "flowType": "authorization_code_pkce",
        "provider": "perch",
    }))
    .into_response()
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Exchange {
    code: String,
    code_verifier: String,
    name: String,
}

/// A pasted value may be the raw code or the whole callback URL.
fn extract_code(input: &str) -> Result<String, String> {
    let input = input.trim();
    if input.len() >= 20 && input.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-') {
        return Ok(input.to_owned());
    }
    let Ok(url) = url::Url::parse(&if input.contains("://") { input.to_owned() } else { format!("http://{input}") }) else {
        return Ok(input.to_owned());
    };
    let param = |key: &str| url.query_pairs().find(|(name, _)| name == key).map(|(_, value)| value.into_owned()).filter(|value| !value.is_empty());
    if let Some(reason) = param("error_description").or_else(|| param("error")) {
        return Err(format!("Perch sign-in failed: {reason}"));
    }
    Ok(param("code").unwrap_or_else(|| input.to_owned()))
}

async fn exchange(State(state): State<ApiState>, body: Bytes) -> Response {
    let request: Exchange = serde_json::from_slice(&body[..body.len().min(1 << 20)]).unwrap_or_default();
    let code = match extract_code(&request.code) {
        Ok(code) if !code.is_empty() => code,
        Ok(_) => return error(StatusCode::BAD_REQUEST, "missing Perch authorization code"),
        Err(message) => return error(StatusCode::BAD_REQUEST, message),
    };
    let config = match load_config(&state.http).await {
        Ok(config) => config,
        Err(message) => return error(StatusCode::BAD_GATEWAY, message),
    };
    let response = state
        .http
        .post(format!("{}/auth/v1/token?grant_type=pkce", config.supabase_url))
        .header("Accept", "application/json")
        .header("apikey", &config.anon_key)
        .timeout(Duration::from_secs(30))
        .json(&json!({"auth_code": code, "code_verifier": request.code_verifier}))
        .send()
        .await;
    let (status, tokens) = match response {
        Ok(response) => (response.status(), response.json::<Value>().await.unwrap_or(Value::Null)),
        Err(reason) => return error(StatusCode::BAD_GATEWAY, format!("Perch token exchange failed: {reason}")),
    };
    let text = |value: &Value, key: &str| value.get(key).and_then(Value::as_str).unwrap_or_default().to_owned();
    let access = text(&tokens, "access_token");
    if !status.is_success() || access.is_empty() {
        let reason = ["error_description", "msg", "error"].iter().map(|key| text(&tokens, key)).find(|value| !value.is_empty()).unwrap_or_else(|| format!("HTTP {}", status.as_u16()));
        return error(StatusCode::BAD_REQUEST, format!("Perch token exchange failed: {reason}"));
    }
    // Perch's server lets an account use hosted models only when `signup_source` is "cli"; the
    // real CLI sets it right after the exchange. A failure here does not block the sign-in.
    let signup = tokens.pointer("/user/user_metadata/signup_source").and_then(Value::as_str).unwrap_or_default();
    if signup.is_empty() || signup == "unknown" {
        let _ = state
            .http
            .put(format!("{}/auth/v1/user", config.supabase_url))
            .bearer_auth(&access)
            .header("apikey", &config.anon_key)
            .timeout(Duration::from_secs(10))
            .json(&json!({"data": {"signup_source": "cli"}}))
            .send()
            .await;
    }
    let user = tokens.get("user").cloned().unwrap_or(Value::Null);
    let (email, user_id) = (text(&user, "email"), text(&user, "id"));
    let full_name = user.pointer("/user_metadata/full_name").and_then(Value::as_str).unwrap_or_default();
    let name = connection_display_name("perch", &request.name, &email, full_name);
    let id = format!("perch-{}", short_hash(if user_id.is_empty() { &access } else { &user_id }));
    let mut data = Map::from_iter([
        ("apiKey".into(), json!(access)),
        ("accessToken".into(), json!(access)),
        ("providerSpecificData".into(), json!({"userId": user_id, "supabaseUrl": config.supabase_url, "anonKey": config.anon_key})),
    ]);
    if let Some(refresh) = tokens.get("refresh_token").and_then(Value::as_str).filter(|token| !token.is_empty()) {
        data.insert("refreshToken".into(), json!(refresh));
    }
    if let Some(seconds) = tokens.get("expires_in").and_then(Value::as_i64).filter(|seconds| *seconds > 0) {
        data.insert("expiresAt".into(), json!((chrono::Utc::now() + chrono::Duration::seconds(seconds)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true)));
    }
    if !email.is_empty() {
        data.insert("email".into(), json!(email));
    }
    if let Err(message) = upsert_exchange_connection(&state, &id, "perch", &name, &mut data, true) {
        return error(StatusCode::INTERNAL_SERVER_ERROR, format!("failed to save connection: {message}"));
    }
    Json(json!({"status": "authorized", "id": id, "connectionId": id, "provider": "perch", "name": name, "email": email})).into_response()
}
