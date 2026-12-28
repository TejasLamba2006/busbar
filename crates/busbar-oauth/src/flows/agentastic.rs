//! Agentastic sign-in (Busbar `src/lib/oauth/providers/agentastic.js`): PKCE S256 over a 64-byte
//! verifier against `agentastic.com/signup`, exchanged at `/v1/auth/provider/exchange`.

use super::pkce_core::{
    ExchangeError, PkceExchange, PkceExchangeResult, connection_display_name, exchange_fail,
    extract_email_from_jwt, persist_connection, random_b64, random_string, sha256_base64,
    short_hash,
};
use axum::{
    Json,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use busbar_api::ApiState;
use serde_json::{Map, Value, json};
use std::{collections::HashMap, time::Duration};

pub(crate) const PROVIDER: &str = "agentastic";

/// The callback must be `http://127.0.0.1:<port>/callback`: the signup page rejects `localhost`.
fn callback_url(redirect: Option<&str>, headers: &HeaderMap, own_port: u16) -> String {
    let requested = super::redirect::callback_redirect_uri(redirect, headers);
    let port = url::Url::parse(&requested)
        .ok()
        .filter(|url| matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")))
        .and_then(|url| url.port())
        .unwrap_or(own_port);
    format!("http://127.0.0.1:{port}/callback")
}

/// GET /api/oauth/pkce/authorize?provider=agentastic
pub(crate) fn authorize(
    state: &ApiState,
    authorize_url: &str,
    query: &HashMap<String, String>,
    headers: &HeaderMap,
) -> Response {
    let request_state = match query.get("state") {
        Some(value) if !value.is_empty() => value.clone(),
        _ => random_string(32),
    };
    let verifier = random_b64(64);
    let challenge = sha256_base64(&verifier);
    let redirect_uri = callback_url(
        query.get("redirect_uri").map(String::as_str),
        headers,
        state.config.port,
    );
    let callback = format!(
        "{redirect_uri}?{}",
        url::form_urlencoded::Serializer::new(String::new())
            .append_pair("state", &request_state)
            .finish()
    );
    let auth_url = format!(
        "{authorize_url}?{}",
        url::form_urlencoded::Serializer::new(String::new())
            .append_pair("agent_callback", &callback)
            .append_pair("agent_challenge", &challenge)
            .append_pair("agent_flow", "3")
            .finish()
    );
    Json(json!({
        "url": auth_url,
        "authUrl": auth_url,
        "state": request_state,
        "codeVerifier": verifier,
        "codeChallenge": challenge,
        "redirectUri": redirect_uri,
    }))
    .into_response()
}

/// Swaps the authorization code for tokens and stores the connection. The CLI's no-browser code
/// `agentastic:<state>:<auth_code>` is accepted as well as a bare auth code.
pub(crate) async fn complete(
    state: &ApiState,
    exchange: &PkceExchange,
) -> Result<PkceExchangeResult, ExchangeError> {
    let code = exchange.code.trim();
    let code = code
        .strip_prefix("agentastic:")
        .and_then(|rest| rest.split_once(':'))
        .map_or(code, |(_, code)| code);
    if code.is_empty() {
        return Err(exchange_fail(
            StatusCode::BAD_REQUEST,
            "Missing Agentastic authorization code",
        ));
    }
    let response = state
        .http
        .post(&exchange.token_url)
        .header("Accept", "application/json")
        .timeout(Duration::from_secs(15))
        .json(&json!({"auth_code": code, "code_verifier": exchange.code_verifier}))
        .send()
        .await
        .map_err(|error| {
            exchange_fail(
                StatusCode::BAD_GATEWAY,
                format!("token exchange to {} failed: {error}", exchange.token_url),
            )
        })?;
    let status = response.status();
    let body = response
        .bytes()
        .await
        .map_err(|_| exchange_fail(StatusCode::BAD_GATEWAY, "failed to read token response"))?;
    if !status.is_success() {
        return Err(exchange_fail(
            StatusCode::BAD_GATEWAY,
            format!(
                "token exchange returned status {}: {}",
                status.as_u16(),
                super::pkce_core::pkce_token_error_message(&exchange.token_url, &body)
            ),
        ));
    }
    let wire: Value = serde_json::from_slice(&body)
        .map_err(|_| exchange_fail(StatusCode::BAD_GATEWAY, "failed to decode token response"))?;
    let text = |pointer: &str| {
        wire.pointer(pointer)
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
    };
    let Some(access) = text("/access_token") else {
        return Err(exchange_fail(
            StatusCode::BAD_GATEWAY,
            "missing access_token in token response",
        ));
    };
    let email = text("/user/email")
        .or_else(|| text("/profile/email"))
        .map_or_else(|| extract_email_from_jwt(access), str::to_owned);
    let now = chrono::Utc::now();
    let stamp = |at: chrono::DateTime<chrono::Utc>| at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let tier = text("/profile/tier");
    let mut specific = json!({"authMethod": "oauth", "tier": tier, "plan": tier});
    if let Some(user) = text("/user/id") {
        specific["userId"] = json!(user);
    }
    let mut data = Map::from_iter([
        ("apiKey".to_owned(), json!(access)),
        ("accessToken".to_owned(), json!(access)),
        ("lastRefreshAt".to_owned(), json!(stamp(now))),
        ("providerSpecificData".to_owned(), specific),
    ]);
    let refresh = text("/refresh_token").unwrap_or_default();
    if !refresh.is_empty() {
        data.insert("refreshToken".into(), json!(refresh));
    }
    if !email.is_empty() {
        data.insert("email".into(), json!(email));
    }
    if let Some(seconds) = wire.get("expires_in").and_then(Value::as_i64).filter(|s| *s > 0) {
        data.insert("expiresAt".into(), json!(stamp(now + chrono::Duration::seconds(seconds))));
    }
    let name = connection_display_name(PROVIDER, &exchange.name, &email, exchange.cfg.display);
    let connection_id = format!("{}{}", exchange.cfg.conn_prefix, short_hash(access));
    persist_connection(state, &connection_id, PROVIDER, &name, &mut data, refresh)
        .await
        .map_err(|error| {
            exchange_fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("failed to save connection: {error}"),
            )
        })?;
    Ok(PkceExchangeResult {
        connection_id,
        name,
        email,
    })
}
