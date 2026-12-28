//! Plain authorization-code logins for Gemini CLI and iFlow, including reconnecting an existing
//! connection in place (Go `handlers/oauth/authcode.go`).

use super::{
    pkce_core::{
        connection_display_name, encode_query, fetch_oauth_user_info, random_string, short_hash,
    },
    redirect::{callback_redirect_uri, exchange_redirect_uri},
};
use crate::callback;
use axum::{
    Json,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use busbar_api::ApiState;
use busbar_db::repo::ProviderConnection;
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    time::Duration,
};

#[derive(Clone, Default)]
pub(crate) struct AuthcodeConfig {
    pub client_id: String,
    pub client_env: &'static str,
    pub secret: String,
    pub secret_env: &'static str,
    pub authorize_url: String,
    pub token_url: String,
    pub scopes: Vec<&'static str>,
    pub extra_auth: Vec<(&'static str, &'static str)>,
    /// iFlow: HTTP Basic (client id, secret) on the token call.
    pub use_basic: bool,
    /// iFlow: the API key lives in the profile, not the token response.
    pub user_info_url: String,
    pub conn_prefix: &'static str,
    pub display: &'static str,
}

impl AuthcodeConfig {
    /// Client credentials, each overridable from the environment.
    fn creds(&self) -> (String, String) {
        let from_env = |name: &str, fallback: &str| {
            if name.is_empty() {
                return fallback.to_owned();
            }
            std::env::var(name)
                .ok()
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| fallback.to_owned())
        };
        (
            from_env(self.client_env, &self.client_id),
            from_env(self.secret_env, &self.secret),
        )
    }
}

pub(crate) fn authcode_lookup(provider: &str) -> Option<AuthcodeConfig> {
    Some(match provider {
        "gemini-cli" => AuthcodeConfig {
            client_id: "681255809395-oo8ft2oprdrnp9e3aqf6av3hmdib135j.apps.googleusercontent.com"
                .into(),
            client_env: "GEMINI_CLI_OAUTH_CLIENT_ID",
            secret: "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".into(),
            secret_env: "GEMINI_CLI_OAUTH_CLIENT_SECRET",
            authorize_url: "https://accounts.google.com/o/oauth2/v2/auth".into(),
            token_url: "https://oauth2.googleapis.com/token".into(),
            scopes: vec![
                "https://www.googleapis.com/auth/cloud-platform",
                "https://www.googleapis.com/auth/userinfo.email",
                "https://www.googleapis.com/auth/userinfo.profile",
            ],
            user_info_url: "https://www.googleapis.com/oauth2/v1/userinfo".into(),
            conn_prefix: "gc-",
            display: "Gemini CLI",
            ..AuthcodeConfig::default()
        },
        "iflow" => AuthcodeConfig {
            client_id: "10009311001".into(),
            client_env: "IFLOW_OAUTH_CLIENT_ID",
            secret: "4Z3YjXycVsQvyGF1etiNlIBB4RsqSDtW".into(),
            secret_env: "IFLOW_OAUTH_CLIENT_SECRET",
            authorize_url: "https://iflow.cn/oauth".into(),
            token_url: "https://iflow.cn/oauth/token".into(),
            extra_auth: vec![("loginMethod", "phone"), ("type", "phone")],
            use_basic: true,
            user_info_url: "https://iflow.cn/api/oauth/getUserInfo".into(),
            conn_prefix: "if-",
            display: "iFlow",
            ..AuthcodeConfig::default()
        },
        _ => return None,
    })
}

pub(crate) type Lookup<'a> = &'a (dyn Fn(&str) -> Option<AuthcodeConfig> + Sync);

fn error(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({"error": message.into()}))).into_response()
}

const UNSUPPORTED: &str = "unsupported provider (want gemini-cli|iflow)";
const NOT_OAUTH_FOR_PROVIDER: &str =
    "the selected connection is not an OAuth connection for this provider";

/// The row a reconnect must update, or the response that refuses it.
fn reconnect_target(
    state: &ApiState,
    id: &str,
    provider: &str,
) -> Result<ProviderConnection, Response> {
    let row = state
        .repo
        .get_provider_connection_by_id(id)
        .map_err(|reason| {
            error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("failed to read connection {id}: {reason}"),
            )
        })?;
    match row {
        None => Err(error(
            StatusCode::BAD_REQUEST,
            "the selected connection no longer exists",
        )),
        Some(row) if row.provider != provider || row.auth_type != "oauth" => {
            Err(error(StatusCode::BAD_REQUEST, NOT_OAUTH_FOR_PROVIDER))
        }
        Some(row) => Ok(row),
    }
}

/// GET /api/oauth/authcode/authorize
pub(crate) fn authorize(
    state: &ApiState,
    lookup: Lookup<'_>,
    query: &HashMap<String, String>,
    headers: &HeaderMap,
) -> Response {
    let get = |key: &str| query.get(key).map_or("", String::as_str);
    let provider = get("provider");
    let Some(cfg) = lookup(provider) else {
        return error(StatusCode::BAD_REQUEST, UNSUPPORTED);
    };
    let (client_id, _) = cfg.creds();
    let redirect_uri = callback_redirect_uri(Some(get("redirect_uri")), headers);
    let reconnect_id = get("reconnectConnectionId").trim();
    let flow_state = if reconnect_id.is_empty() {
        match get("state") {
            "" => random_string(32),
            given => given.to_owned(),
        }
    } else {
        // A reconnect never trusts a client-chosen state: the server issues it and binds it.
        match state.repo.get_provider_connection_by_id(reconnect_id) {
            Err(reason) => {
                return error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("failed to read connection {reconnect_id}: {reason}"),
                );
            }
            Ok(Some(row)) if row.provider == provider && row.auth_type == "oauth" => {}
            Ok(_) => return error(StatusCode::BAD_REQUEST, NOT_OAUTH_FOR_PROVIDER),
        }
        let issued = random_string(32);
        callback::relay().bind_reconnect(&issued, reconnect_id);
        issued
    };
    let mut params = BTreeMap::from([
        ("client_id", client_id),
        ("redirect_uri", redirect_uri.clone()),
        ("response_type", "code".to_owned()),
        ("state", flow_state.clone()),
    ]);
    if !cfg.scopes.is_empty() {
        params.insert("scope", cfg.scopes.join(" "));
        if provider == "gemini-cli" {
            params.insert("access_type", "offline".into());
            params.insert("prompt", "consent".into());
        }
    }
    for (key, value) in &cfg.extra_auth {
        params.insert(key, (*value).to_owned());
    }
    if provider == "iflow" {
        params.insert("redirect", redirect_uri.clone());
    }
    let auth_url = format!("{}?{}", cfg.authorize_url, encode_query(&params));
    Json(json!({
        "url": auth_url,
        "authUrl": auth_url,
        "state": flow_state,
        "redirectUri": redirect_uri,
        "flowType": "authorization_code",
        "provider": provider,
    }))
    .into_response()
}

fn text<'a>(body: &'a Value, key: &str) -> &'a str {
    body.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn nested_text<'a>(value: &'a Value, path: &str) -> &'a str {
    value
        .pointer(path)
        .and_then(Value::as_str)
        .unwrap_or_default()
}

/// POST /api/oauth/authcode/exchange
pub(crate) async fn exchange(
    state: &ApiState,
    lookup: Lookup<'_>,
    body: &[u8],
    headers: &HeaderMap,
) -> Response {
    let request: Value =
        serde_json::from_slice(&body[..body.len().min(1 << 20)]).unwrap_or(Value::Null);
    let provider = text(&request, "provider");
    let Some(cfg) = lookup(provider) else {
        return error(StatusCode::BAD_REQUEST, UNSUPPORTED);
    };
    let code = text(&request, "code");
    if code.is_empty() {
        return error(StatusCode::BAD_REQUEST, "missing code parameter");
    }

    // A reconnect is validated, and its state consumed, before the issuer is contacted.
    let mut target: Option<(ProviderConnection, Value)> = None;
    let reconnect_id = text(&request, "reconnectConnectionId");
    if !reconnect_id.is_empty() {
        let row = match reconnect_target(state, reconnect_id, provider) {
            Ok(row) => row,
            Err(response) => return response,
        };
        let stored = match serde_json::from_str::<Value>(&row.data) {
            Ok(stored) if stored.is_object() => stored,
            _ => {
                return error(
                    StatusCode::BAD_REQUEST,
                    "the selected connection has no stored account to verify against",
                );
            }
        };
        let bound = callback::relay().take_reconnect(text(&request, "state").trim());
        if bound.as_deref() != Some(row.id.as_str()) {
            return error(
                StatusCode::BAD_REQUEST,
                "reconnect session is not valid; start again from the connection row",
            );
        }
        target = Some((row, stored));
    }

    let redirect_uri = exchange_redirect_uri(
        headers,
        text(&request, "redirectUri"),
        text(&request, "redirect_uri"),
    );
    let (client_id, client_secret) = cfg.creds();
    let mut form = vec![
        ("grant_type", "authorization_code"),
        ("code", code),
        ("client_id", client_id.as_str()),
        ("redirect_uri", redirect_uri.as_str()),
    ];
    if !client_secret.is_empty() && !cfg.use_basic {
        form.push(("client_secret", client_secret.as_str()));
    }
    let mut token_request = state
        .http
        .post(&cfg.token_url)
        .header("Accept", "application/json")
        .form(&form)
        .timeout(Duration::from_secs(15));
    if cfg.use_basic {
        token_request = token_request.basic_auth(&client_id, Some(&client_secret));
    }
    let response = match token_request.send().await {
        Ok(response) => response,
        Err(reason) => {
            return error(
                StatusCode::BAD_GATEWAY,
                format!("token exchange failed: {reason}"),
            );
        }
    };
    let status = response.status();
    let Ok(bytes) = response.bytes().await else {
        return error(StatusCode::BAD_GATEWAY, "failed to read token response");
    };
    if status != StatusCode::OK {
        tracing::warn!(
            provider,
            status = status.as_u16(),
            bytes = bytes.len(),
            "authcode exchange non-200"
        );
        return error(
            StatusCode::BAD_GATEWAY,
            format!(
                "token exchange returned status {}: {}",
                status.as_u16(),
                String::from_utf8_lossy(&bytes)
            ),
        );
    }
    let Ok(tokens) = serde_json::from_slice::<Value>(&bytes) else {
        return error(StatusCode::BAD_GATEWAY, "failed to decode token response");
    };
    let access_token = text(&tokens, "access_token");
    if access_token.is_empty() {
        return error(
            StatusCode::BAD_GATEWAY,
            "missing access_token in token response",
        );
    }
    let refresh_token = text(&tokens, "refresh_token");
    let id_token = text(&tokens, "id_token");
    let expires_in = tokens
        .get("expires_in")
        .and_then(Value::as_i64)
        .unwrap_or(0);

    let (mut credential, mut email, mut display_name) =
        (access_token.to_owned(), String::new(), String::new());
    if !cfg.user_info_url.is_empty() {
        let key = if provider == "iflow" {
            "accessToken"
        } else {
            "access_token"
        };
        let info_url = format!(
            "{}?{key}={}",
            cfg.user_info_url,
            urlencoding::encode(access_token)
        );
        match fetch_oauth_user_info(&state.http, &info_url, access_token).await {
            Ok(info) if provider == "iflow" => {
                let api_key = nested_text(&info, "/data/apiKey");
                if api_key.is_empty() {
                    return error(StatusCode::BAD_GATEWAY, "empty API key returned from iFlow");
                }
                credential = api_key.to_owned();
                email = match nested_text(&info, "/data/email") {
                    "" => nested_text(&info, "/data/phone").to_owned(),
                    email => email.to_owned(),
                };
                if email.is_empty() {
                    return error(
                        StatusCode::BAD_GATEWAY,
                        "missing account email/phone in user info",
                    );
                }
                display_name = match nested_text(&info, "/data/nickname") {
                    "" => nested_text(&info, "/data/name").to_owned(),
                    nickname => nickname.to_owned(),
                };
            }
            Ok(info) => email = text(&info, "email").to_owned(),
            Err(reason) if provider == "iflow" => {
                return error(
                    StatusCode::BAD_GATEWAY,
                    format!("failed to fetch user info: {reason}"),
                );
            }
            Err(_) => {}
        }
    }
    if let Some((_, stored)) = &target {
        let stored_email = text(stored, "email");
        if email.is_empty() || email.trim().to_lowercase() != stored_email.trim().to_lowercase() {
            return error(
                StatusCode::BAD_REQUEST,
                "the signed-in account does not match the selected connection",
            );
        }
    }

    let mut connection_name =
        connection_display_name(provider, text(&request, "name"), &email, &display_name);
    if connection_name == display_name && display_name.is_empty() {
        connection_name = cfg.display.to_owned();
    }
    let mut connection_id = format!("{}{}", cfg.conn_prefix, short_hash(&credential));
    let mut data = Map::new();
    data.insert("apiKey".into(), json!(credential));
    data.insert("accessToken".into(), json!(access_token));
    if !refresh_token.is_empty() {
        data.insert("refreshToken".into(), json!(refresh_token));
    }
    if !email.is_empty() {
        data.insert("email".into(), json!(email));
    }
    if !id_token.is_empty() {
        data.insert("idToken".into(), json!(id_token));
    }
    if expires_in > 0 {
        data.insert(
            "expiresAt".into(),
            json!(
                (chrono::Utc::now() + chrono::Duration::seconds(expires_in))
                    .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
            ),
        );
    }
    if let Some((row, _)) = &target {
        connection_id.clone_from(&row.id);
        if let Some(name) = &row.name {
            connection_name.clone_from(name);
        }
    }

    let saved = if target.is_some() {
        let _lock = busbar_chat::service::lock_oauth_connection(&connection_id).await;
        // One guarded write: it only lands when the row is still the one the flow started from.
        if state
            .repo
            .merge_reconnect_oauth_data(&connection_id, provider, "oauth", &email, &data)
            .is_err()
        {
            return error(
                StatusCode::CONFLICT,
                "the connection changed while you were signing in; nothing was written — sign in again",
            );
        }
        if let Err(reason) = state.repo.clear_connection_oauth_lock(&connection_id) {
            tracing::warn!(connection = %connection_id, %reason, "clear OAuth re-login park failed");
        }
        Ok(())
    } else {
        save_new_or_existing(
            state,
            &connection_id,
            provider,
            &connection_name,
            &mut data,
            refresh_token,
        ).await
    };
    if let Err(reason) = saved {
        return error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed to save connection: {reason}"),
        );
    }
    Json(json!({
        "status": "authorized",
        "id": connection_id,
        "connectionId": connection_id,
        "provider": provider,
        "name": connection_name,
        "email": email,
    }))
    .into_response()
}

/// An ordinary login: update the row it maps to (keeping a stored refresh token the response
/// omitted) or create a new one at the next priority.
async fn save_new_or_existing(
    state: &ApiState,
    connection_id: &str,
    provider: &str,
    name: &str,
    data: &mut Map<String, Value>,
    refresh_token: &str,
) -> Result<(), String> {
    let _lock = busbar_chat::service::lock_oauth_connection(connection_id).await;
    match state.repo.get_provider_connection_by_id(connection_id) {
        Ok(Some(existing)) => {
            let old: Value = serde_json::from_str(&existing.data).unwrap_or(Value::Null);
            let parked = old.get("testStatus").and_then(Value::as_str) == Some("reauth_required");
            if refresh_token.is_empty() && !parked
                && let Some(old) = serde_json::from_str::<Value>(&existing.data)
                    .ok()
                    .and_then(|old| old.get("refreshToken")?.as_str().map(str::to_owned))
                    .filter(|old| !old.is_empty())
            {
                data.insert("refreshToken".into(), json!(old));
            }
            busbar_chat::service::clear_oauth_park(data);
            let encoded = serde_json::to_string(data).map_err(|reason| reason.to_string())?;
            state
                .repo
                .replace_provider_connection_payload(connection_id, name, &encoded)
                .map_err(|reason| reason.to_string())
        }
        _ => state
            .repo
            .create_provider_connection(connection_id, provider, "oauth", name, None, data)
            .map_err(|reason| reason.to_string()),
    }
}
