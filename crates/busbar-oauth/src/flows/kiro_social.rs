//! Kiro social login (Google/GitHub via the desktop auth service) and headless API-key import
//! (Go `oauth.go` HandleOAuthKiroSocial*, `kiro_import.go` HandleKiroAPIKey).

use super::pkce_core::{
    extract_email_from_jwt, json_error_response as error, random_string, sha256_base64, short_hash,
    upsert_connection,
};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use busbar_api::ApiState;
use serde_json::{Map, Value, json};
use std::{collections::HashMap, time::Duration};

const SOCIAL_REDIRECT: &str = "kiro://kiro.kiroAgent/authenticate-success";
const SOCIAL_TIMEOUT: Duration = Duration::from_secs(15);
const SOCIAL_TOKEN_URL: &str = "https://prod.us-east-1.auth.desktop.kiro.dev/oauth/token";
const API_KEY_VALIDATE_URL: &str = "https://codewhisperer.us-east-1.amazonaws.com/";

pub(super) fn routes(state: ApiState) -> Router {
    Router::new()
        .route("/api/oauth/kiro/social-authorize", get(social_authorize))
        .route("/api/oauth/kiro/social-exchange", post(social_exchange))
        .route("/api/oauth/kiro/api-key", post(api_key))
        .with_state(state)
}

pub(super) fn title_provider(provider: &str) -> String {
    match provider {
        "google" => "Google".to_owned(),
        "github" => "GitHub".to_owned(),
        other => other.to_owned(),
    }
}

#[cfg(test)]
#[path = "kiro_social_tests.rs"]
mod tests;

pub(super) async fn social_authorize(Query(query): Query<HashMap<String, String>>) -> Response {
    let provider = query.get("provider").map_or("", String::as_str);
    if provider != "google" && provider != "github" {
        return error(
            StatusCode::BAD_REQUEST,
            "invalid provider, use 'google' or 'github'",
        );
    }
    let verifier = random_string(64);
    let challenge = sha256_base64(&verifier);
    let state = random_string(32);
    let idp = if provider == "github" {
        "Github"
    } else {
        "Google"
    };
    let auth_url = format!(
        "https://prod.us-east-1.auth.desktop.kiro.dev/login?idp={idp}&redirect_uri={}&code_challenge={challenge}&code_challenge_method=S256&state={state}&prompt=select_account",
        urlencoding::encode(SOCIAL_REDIRECT)
    );
    Json(json!({
        "authUrl": auth_url, "state": state, "codeVerifier": verifier,
        "codeChallenge": challenge, "provider": provider,
    }))
    .into_response()
}

async fn social_exchange(State(state): State<ApiState>, body: Bytes) -> Response {
    social_exchange_at(&state, &body, SOCIAL_TOKEN_URL, SOCIAL_TIMEOUT).await
}

/// The exchange against `token_url`, which a test points at its own issuer.
pub(super) async fn social_exchange_at(
    state: &ApiState,
    body: &[u8],
    token_url: &str,
    timeout: Duration,
) -> Response {
    let Ok(request) = serde_json::from_slice::<Value>(&body[..body.len().min(1 << 20)]) else {
        return error(StatusCode::BAD_REQUEST, "invalid JSON body");
    };
    let text = |key: &str| request.get(key).and_then(Value::as_str).unwrap_or_default();
    let (code, verifier, provider) = (text("code"), text("codeVerifier"), text("provider"));
    if code.is_empty() || verifier.is_empty() {
        return error(StatusCode::BAD_REQUEST, "missing code or codeVerifier");
    }
    if !provider.is_empty() && provider != "google" && provider != "github" {
        return error(
            StatusCode::BAD_REQUEST,
            "invalid provider, use 'google' or 'github'",
        );
    }
    let response = match state
        .http
        .post(token_url)
        .timeout(timeout)
        .json(&json!({"code": code, "code_verifier": verifier, "redirect_uri": SOCIAL_REDIRECT}))
        .send()
        .await
    {
        Ok(response) => response,
        Err(failure) => {
            return error(
                StatusCode::BAD_GATEWAY,
                &format!("token exchange failed: {failure}"),
            );
        }
    };
    let status = response.status();
    let Ok(raw) = response.bytes().await else {
        return error(StatusCode::BAD_GATEWAY, "failed to read token response");
    };
    let raw = &raw[..raw.len().min(1 << 20)];
    if status != StatusCode::OK {
        let shown = String::from_utf8_lossy(&raw[..raw.len().min(200)]);
        return error(
            StatusCode::BAD_GATEWAY,
            &format!("token exchange returned {}: {shown}", status.as_u16()),
        );
    }
    let token: Value = serde_json::from_slice(raw).unwrap_or(Value::Null);
    let field = |key: &str| token.get(key).and_then(Value::as_str).unwrap_or_default();
    if field("accessToken").is_empty() {
        tracing::error!("decode kiro social token response failed");
        return error(StatusCode::BAD_GATEWAY, "failed to decode token response");
    }
    let conn_id = format!("kiro-oauth-{}", random_string(12));
    let expires_in = token
        .get("expiresIn")
        .and_then(Value::as_i64)
        .filter(|seconds| *seconds > 0)
        .unwrap_or(3600);
    let mut data = Map::from_iter([
        ("accessToken".to_owned(), json!(field("accessToken"))),
        ("refreshToken".to_owned(), json!(field("refreshToken"))),
        (
            "expiresAt".to_owned(),
            json!(
                (chrono::Utc::now() + chrono::Duration::seconds(expires_in))
                    .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
            ),
        ),
        (
            "providerSpecificData".to_owned(),
            json!({
                "profileArn": field("profileArn"),
                "authMethod": provider,
                "provider": title_provider(provider),
            }),
        ),
    ]);
    // Go logs a failed save but still answers success.
    let _lock = busbar_chat::service::lock_oauth_connection(&conn_id).await;
    if let Ok(Some(existing)) = state.repo.get_provider_connection_by_id(&conn_id)
        && let Ok(old) = serde_json::from_str::<Map<String, Value>>(&existing.data)
        && field("refreshToken").is_empty()
        && old.get("testStatus").and_then(Value::as_str) != Some("reauth_required")
        && let Some(refresh) = old.get("refreshToken").filter(|value| value.as_str().is_some_and(|token| !token.is_empty()))
    {
        data.insert("refreshToken".into(), refresh.clone());
    }
    busbar_chat::service::clear_oauth_park(&mut data);
    if let Err(failure) = upsert_connection(state, &conn_id, "kiro", "oauth", "Kiro Social", &data)
    {
        tracing::error!(error = %failure, "save Kiro social connection failed");
    }
    Json(json!({"success": true, "connection": {"id": conn_id, "provider": "kiro"}}))
        .into_response()
}

/// Probes the Amazon Q model catalog with the key.
async fn validate_api_key(http: &reqwest::Client, api_key: &str) -> bool {
    http.post(API_KEY_VALIDATE_URL)
        .timeout(Duration::from_secs(15))
        .header("Content-Type", "application/x-amz-json-1.0")
        .header(
            "x-amz-target",
            "AmazonCodeWhispererService.ListAvailableModels",
        )
        .header("Authorization", format!("Bearer {api_key}"))
        .header("Accept", "application/json")
        .body(r#"{"origin":"AI_EDITOR"}"#)
        .send()
        .await
        .is_ok_and(|response| response.status().is_success())
}

async fn api_key(State(state): State<ApiState>, body: Bytes) -> Response {
    let Ok(request) = serde_json::from_slice::<Value>(&body[..body.len().min(1 << 20)]) else {
        return error(StatusCode::BAD_REQUEST, "invalid JSON body");
    };
    let text = |key: &str| {
        request
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
    };
    let api_key = text("apiKey");
    if api_key.is_empty() {
        return error(StatusCode::BAD_REQUEST, "API key is required");
    }
    let region = match text("region") {
        "" => "us-east-1",
        region => region,
    };
    if !validate_api_key(&state.http, api_key).await {
        return error(StatusCode::BAD_GATEWAY, "API key validation failed");
    }
    let email = extract_email_from_jwt(api_key);
    let name = if email.is_empty() {
        "Kiro".to_owned()
    } else {
        format!("Kiro ({email})")
    };
    let conn_id = format!("kiro-{}", short_hash(api_key));
    let mut data = Map::from_iter([
        ("apiKey".to_owned(), json!(api_key)),
        ("accessToken".to_owned(), json!(api_key)),
        (
            "expiresAt".to_owned(),
            json!(
                (chrono::Utc::now() + chrono::Duration::days(365))
                    .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
            ),
        ),
        (
            "providerSpecificData".to_owned(),
            json!({"region": region, "authMethod": "api_key", "provider": "API Key"}),
        ),
    ]);
    if !email.is_empty() {
        data.insert("email".into(), json!(email));
    }
    // api_key connections ride authType api_key (the overview grid counts both for kiro).
    save_api_key_connection(&state, &conn_id, &name, &email, data).await
}

/// Go `saveKiroAPIKeyConnection`: stores an api_key connection (authType differs from the oauth
/// default) through the vault-aware repo API and writes the standard response.
async fn save_api_key_connection(
    state: &ApiState,
    conn_id: &str,
    name: &str,
    email: &str,
    mut data: Map<String, Value>,
) -> Response {
    let _lock = busbar_chat::service::lock_oauth_connection(conn_id).await;
    if let Ok(Some(existing)) = state.repo.get_provider_connection_by_id(conn_id)
        && let Ok(old) = serde_json::from_str::<Map<String, Value>>(&existing.data)
        && let Some(refresh) = old.get("refreshToken").filter(|_| old.get("testStatus").and_then(Value::as_str) != Some("reauth_required"))
    {
        data.insert("refreshToken".into(), refresh.clone());
    }
    busbar_chat::service::clear_oauth_park(&mut data);
    if let Err(failure) = upsert_connection(state, conn_id, "kiro", "api_key", name, &data) {
        return error(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("failed to save connection: {failure}"),
        );
    }
    Json(json!({
        "success": true, "status": "authorized", "id": conn_id, "connectionId": conn_id,
        "provider": "kiro", "name": name, "email": email,
        "connection": {"id": conn_id, "provider": "kiro", "email": email},
    }))
    .into_response()
}
