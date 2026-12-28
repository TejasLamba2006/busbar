//! Google AI Ultra plan sign-in: authorization code + PKCE with a DPoP-bound refresh token
//! (Go `handlers/oauth/google_ai_plan.go`). Every check runs before the connection row is
//! written, so a failed sign-in leaves nothing half-written.

use super::pkce_core::{
    clean_auth_code, connection_display_name, json_error_response as error, pkce_verifier,
    random_string, sha256_base64, short_hash, upsert_connection,
};
use super::redirect::valid_redirect_uri;
use crate::{
    dpop::{DpopKey, PSD_FIELD},
    google_ai_plan::{client, refresh_grant, token_endpoint},
};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{Query, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use busbar_api::ApiState;
use serde_json::{Map, Value, json};
use std::{collections::HashMap, time::Duration};

#[cfg(test)]
#[path = "oauth_ports_google_ai_plan_tests.rs"]
mod oauth_ports_tests;

const AUTHORIZE_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const ID_TOKEN_SKEW_S: i64 = 60;
const QUOTA_SCOPE: &str = "https://www.googleapis.com/auth/generative-language.peruserquota";
const EXCHANGE_TIMEOUT: Duration = Duration::from_secs(30);
const TOKEN_ERROR_BODY_CAP: usize = 8 << 10;
const SCOPES: [&str; 4] = ["openid", "email", "profile", QUOTA_SCOPE];

pub(super) fn routes(state: ApiState) -> Router {
    Router::new()
        .route("/api/oauth/google-ai-plan/authorize", get(authorize))
        .route("/api/oauth/google-ai-plan/exchange", post(exchange))
        .with_state(state)
}

/// Refuses a sign-in whose public client is not configured: an empty client_id would make Google
/// answer `invalid_client`, which reads as a broken sign-in instead of a missing setting.
fn require_client() -> Result<(String, String), Response> {
    let (id, secret) = client();
    if id.is_empty() {
        tracing::warn!("google-ai-plan sign-in without a configured client id");
        return Err(error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "google-ai-plan has no OAuth client configured: set GOOGLE_AI_PLAN_OAUTH_CLIENT_ID (and GOOGLE_AI_PLAN_OAUTH_CLIENT_SECRET) from the upstream provider registry",
        ));
    }
    Ok((id, secret))
}

/// The OIDC nonce derives from the PKCE challenge, so it is recomputable at exchange time.
fn nonce_for(code_challenge: &str) -> String {
    sha256_base64(&format!("nonce:{code_challenge}"))
}

async fn authorize(Query(query): Query<HashMap<String, String>>) -> Response {
    let (client_id, _) = match require_client() {
        Ok(client) => client,
        Err(response) => return response,
    };
    let redirect_uri = query.get("redirect_uri").map_or("", |value| value.trim());
    if !valid_redirect_uri(redirect_uri) {
        return error(StatusCode::BAD_REQUEST, "missing or invalid redirectUri");
    }
    let state = match query.get("state").map_or("", String::as_str) {
        "" => random_string(32),
        value => value.to_owned(),
    };
    let verifier = pkce_verifier();
    let challenge = sha256_base64(&verifier);
    let nonce = nonce_for(&challenge);
    let mut params = url::form_urlencoded::Serializer::new(String::new());
    // Sorted like Go's url.Values.Encode.
    for (key, value) in [
        ("access_type", "offline"),
        ("client_id", client_id.as_str()),
        ("code_challenge", challenge.as_str()),
        ("code_challenge_method", "S256"),
        ("nonce", nonce.as_str()),
        ("prompt", "consent"),
        ("redirect_uri", redirect_uri),
        ("response_type", "code"),
        ("scope", &SCOPES.join(" ")),
        ("state", state.as_str()),
    ] {
        params.append_pair(key, value);
    }
    let auth_url = format!("{AUTHORIZE_URL}?{}", params.finish());
    if query.get("redirect").is_some_and(|value| value == "true") {
        return (StatusCode::FOUND, [(header::LOCATION, auth_url)]).into_response();
    }
    Json(json!({
        "url": auth_url, "authUrl": auth_url, "redirectUrl": auth_url,
        "state": state, "codeVerifier": verifier, "codeChallenge": challenge,
        "nonce": nonce, "redirectUri": redirect_uri,
        "flowType": "authorization_code_pkce", "provider": "google-ai-plan",
    }))
    .into_response()
}

struct Tokens {
    refresh_token: String,
    expires_in: i64,
    scope: String,
    id_token: String,
}

/// Spends the authorization code. The proof's `jti` is the code's SHA-256: a random jti burns the
/// single-use code.
async fn request_tokens(
    state: &ApiState,
    code: &str,
    verifier: &str,
    redirect_uri: &str,
    key: &DpopKey,
) -> Result<Tokens, Response> {
    let token_url = token_endpoint();
    let proof = key.proof(
        &token_url,
        &sha256_base64(code),
        chrono::Utc::now().timestamp(),
        "",
    );
    let (client_id, client_secret) = client();
    let mut form = vec![
        ("grant_type", "authorization_code".to_owned()),
        ("code", code.to_owned()),
        ("code_verifier", verifier.to_owned()),
        ("redirect_uri", redirect_uri.to_owned()),
        ("client_id", client_id),
    ];
    if !client_secret.is_empty() {
        form.push(("client_secret", client_secret));
    }
    let response = state
        .http
        .post(&token_url)
        .timeout(EXCHANGE_TIMEOUT)
        .header("Accept", "application/json")
        .header("DPoP", proof)
        .form(&form)
        .send()
        .await
        .map_err(|error_value| {
            tracing::error!(error = %error_value, "google-ai-plan token exchange failed");
            error(
                StatusCode::BAD_GATEWAY,
                "google-ai-plan token exchange failed",
            )
        })?;
    let status = response.status();
    let mut body = response
        .bytes()
        .await
        .map_err(|_| error(StatusCode::BAD_GATEWAY, "failed to read token response"))?
        .to_vec();
    body.truncate(TOKEN_ERROR_BODY_CAP);
    if status != StatusCode::OK {
        tracing::warn!(
            status = status.as_u16(),
            bytes = body.len(),
            "google-ai-plan token exchange non-200"
        );
        return Err(error(
            StatusCode::BAD_GATEWAY,
            &format!(
                "token exchange returned status {}: {}",
                status.as_u16(),
                super::pkce_core::pkce_token_error_message(&token_url, &body)
            ),
        ));
    }
    let wire: Value = serde_json::from_slice(&body)
        .map_err(|_| error(StatusCode::BAD_GATEWAY, "failed to decode token response"))?;
    let text = |key: &str| {
        wire.get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    if text("access_token").is_empty() || text("refresh_token").is_empty() {
        // Google issues a refresh token only with fresh consent; without one the sign-in
        // cannot be renewed, so it is not a connection.
        return Err(error(
            StatusCode::BAD_GATEWAY,
            "Google didn't return a refresh token. Sign in again and approve access.",
        ));
    }
    if !text("scope").contains(QUOTA_SCOPE) {
        return Err(error(
            StatusCode::BAD_GATEWAY,
            "Google didn't grant access to your Google AI plan. Sign in again and approve access.",
        ));
    }
    Ok(Tokens {
        refresh_token: text("refresh_token"),
        expires_in: wire.get("expires_in").and_then(Value::as_i64).unwrap_or(0),
        scope: text("scope"),
        id_token: text("id_token"),
    })
}

/// Verifies the ID token claims (OIDC Core 3.1.3.7): issuer, audience, expiry with skew, nonce
/// and subject. Returns `(sub, email)`.
fn verify_identity(
    id_token: &str,
    client_id: &str,
    nonce: &str,
    code_verifier: &str,
) -> Result<(String, String), Response> {
    let unexpected = || {
        error(
            StatusCode::BAD_GATEWAY,
            "Google returned an unexpected identity. Sign in again.",
        )
    };
    if id_token.is_empty() {
        return Err(error(
            StatusCode::BAD_GATEWAY,
            "Google didn't return the expected tokens. Sign in again.",
        ));
    }
    let nonce = match nonce.trim() {
        "" => nonce_for(&sha256_base64(code_verifier)),
        value => value.to_owned(),
    };
    let parts: Vec<&str> = id_token.split('.').collect();
    let claims = (parts.len() == 3)
        .then(|| URL_SAFE_NO_PAD.decode(parts[1].trim_end_matches('=')).ok())
        .flatten()
        .and_then(|raw| serde_json::from_slice::<Map<String, Value>>(&raw).ok())
        .ok_or_else(unexpected)?;
    let text = |key: &str| claims.get(key).and_then(Value::as_str).unwrap_or_default();
    let expiry = claims.get("exp").and_then(Value::as_f64).unwrap_or(0.0);
    let valid_issuer = matches!(
        text("iss"),
        "https://accounts.google.com" | "accounts.google.com"
    );
    if !valid_issuer
        || text("aud") != client_id
        || text("nonce") != nonce
        || text("sub").is_empty()
        || expiry == 0.0
        || (expiry as i64) + ID_TOKEN_SKEW_S < chrono::Utc::now().timestamp()
    {
        return Err(unexpected());
    }
    Ok((text("sub").to_owned(), text("email").to_owned()))
}

async fn exchange(State(state): State<ApiState>, body: Bytes) -> Response {
    let body = &body[..body.len().min(1 << 20)];
    let Ok(request) = serde_json::from_slice::<Value>(body) else {
        return error(StatusCode::BAD_REQUEST, "invalid JSON body");
    };
    let text = |key: &str| request.get(key).and_then(Value::as_str).unwrap_or_default();
    let code = clean_auth_code(text("code"));
    let redirect_uri = match text("redirectUri").trim() {
        "" => text("redirect_uri").trim(),
        value => value,
    };
    if code.is_empty() {
        return error(StatusCode::BAD_REQUEST, "missing code parameter");
    }
    if text("codeVerifier").is_empty() {
        return error(StatusCode::BAD_REQUEST, "missing codeVerifier parameter");
    }
    if !valid_redirect_uri(redirect_uri) {
        return error(StatusCode::BAD_REQUEST, "missing or invalid redirectUri");
    }
    let (client_id, _) = match require_client() {
        Ok(client) => client,
        Err(response) => return response,
    };
    // One device key per sign-in: Google binds the refresh token to it.
    let key = DpopKey::generate();
    let tokens = match request_tokens(&state, &code, text("codeVerifier"), redirect_uri, &key).await
    {
        Ok(tokens) => tokens,
        Err(response) => return response,
    };
    let (sub, email) = match verify_identity(
        &tokens.id_token,
        &client_id,
        text("nonce"),
        text("codeVerifier"),
    ) {
        Ok(identity) => identity,
        Err(response) => return response,
    };
    // Refresh once right away so a bad key or a refused proof fails now, not an hour in.
    let mut psd = Map::new();
    psd.insert(PSD_FIELD.into(), json!(key.psd_json()));
    let verified = match refresh_grant(&state.http, &token_endpoint(), &tokens.refresh_token, &psd)
        .await
    {
        Ok(verified) => verified,
        Err(error_value) => {
            tracing::warn!(error = %error_value, "google-ai-plan sign-in verification refresh failed");
            return error(
                StatusCode::BAD_GATEWAY,
                "Google sign-in check failed (token refresh). Sign in again.",
            );
        }
    };
    let conn_id = if sub.is_empty() {
        format!("gaip-{}", short_hash(&tokens.refresh_token))
    } else {
        format!("gaip-{}", short_hash(&sub))
    };
    let name = connection_display_name("google-ai-plan", text("name"), &email, "Google AI Ultra");
    let mut specific = Map::from_iter([
        ("sub".to_owned(), json!(sub)),
        (PSD_FIELD.to_owned(), json!(key.psd_json())),
    ]);
    if let Some(nonce) = verified
        .provider_specific_data
        .get("dpopNonce")
        .and_then(Value::as_str)
        .filter(|nonce| !nonce.is_empty())
    {
        specific.insert("dpopNonce".into(), json!(nonce));
    }
    let mut data = Map::from_iter([
        ("apiKey".to_owned(), json!(verified.access_token)),
        ("accessToken".to_owned(), json!(verified.access_token)),
        ("tokenType".to_owned(), json!("Bearer")),
        ("scope".to_owned(), json!(tokens.scope)),
        // The grant Google may rotate on the verification refresh is the one stored.
        ("refreshToken".to_owned(), json!(verified.refresh_token)),
        ("providerSpecificData".to_owned(), Value::Object(specific)),
    ]);
    if !email.is_empty() {
        data.insert("email".into(), json!(email));
    }
    if tokens.expires_in > 0 {
        data.insert(
            "expiresAt".into(),
            json!(
                (chrono::Utc::now() + chrono::Duration::seconds(tokens.expires_in))
                    .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
            ),
        );
    }
    // Waits out a refresh in flight, so its result cannot overwrite this login.
    let _lock = busbar_chat::service::lock_oauth_connection(&conn_id).await;
    if let Err(error_value) =
        upsert_connection(&state, &conn_id, "google-ai-plan", "oauth", &name, &data)
    {
        tracing::error!(error = %error_value, "google-ai-plan save connection failed");
        return error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "failed to save connection",
        );
    }
    Json(json!({
        "success": true,
        "connection": {"id": conn_id, "provider": "google-ai-plan"},
        "email": email,
    }))
    .into_response()
}
