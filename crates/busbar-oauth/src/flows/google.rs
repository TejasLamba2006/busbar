//! Google sign-in for Antigravity and agy-acp (Go `handlers/oauth/antigravity.go`, `agy_acp.go`).
//! Antigravity adds PKCE and stores nothing before Google confirmed the account.

use super::{
    google_eligibility::{self, Account},
    pkce_core::{
        clean_auth_code, connection_display_name, encode_query, extract_email_from_jwt,
        pkce_verifier, random_string, sha256_base64, short_hash,
    },
    redirect::valid_redirect_uri,
};
use axum::{
    Json,
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use busbar_api::ApiState;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    sync::{LazyLock, Mutex, PoisonError},
    time::{Duration, Instant},
};

const DEFAULT_PROJECT_ID: &str = "aicode-consumers";
const ANTIGRAVITY_CLIENT_ID: &str =
    "1071006060591-tmhssin2h21lcre235vtolojh4g403ep.apps.googleusercontent.com";
const ANTIGRAVITY_CLIENT_SECRET: &str = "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";
const DEFAULT_SCOPES: [&str; 5] = [
    "https://www.googleapis.com/auth/cloud-platform",
    "https://www.googleapis.com/auth/userinfo.email",
    "https://www.googleapis.com/auth/userinfo.profile",
    "https://www.googleapis.com/auth/cclog",
    "https://www.googleapis.com/auth/experimentsandconfigs",
];

const AICODE_SCOPE: &str = "https://www.googleapis.com/auth/aicode";
const MAX_TOKEN_LIFETIME_S: i64 = 24 * 60 * 60;

const LOGIN_TTL: Duration = Duration::from_secs(5 * 60);
const MAX_PENDING_LOGINS: usize = 256;

/// The PKCE verifier of an Antigravity sign-in and the callback it was made for. The verifier
/// stays here, so only the answer to a sign-in this server started can be exchanged.
struct PendingLogin {
    verifier: String,
    redirect_uri: String,
    started: Instant,
}

static PENDING_LOGINS: LazyLock<Mutex<HashMap<String, PendingLogin>>> = LazyLock::new(Mutex::default);

/// Remembers a sign-in and returns its code challenge; `None` when too many are waiting.
fn start_login(state: &str, redirect_uri: &str) -> Option<String> {
    let mut logins = PENDING_LOGINS.lock().unwrap_or_else(PoisonError::into_inner);
    logins.retain(|_, login| login.started.elapsed() < LOGIN_TTL);
    if logins.len() >= MAX_PENDING_LOGINS {
        return None;
    }
    let verifier = pkce_verifier();
    let challenge = sha256_base64(&verifier);
    let login = PendingLogin { verifier, redirect_uri: redirect_uri.to_owned(), started: Instant::now() };
    logins.insert(state.to_owned(), login);
    Some(challenge)
}

/// The verifier of a sign-in that is still waiting for this callback. It works once.
fn finish_login(state: &str, redirect_uri: &str) -> Option<String> {
    let mut logins = PENDING_LOGINS.lock().unwrap_or_else(PoisonError::into_inner);
    let login = logins.get(state)?;
    if login.started.elapsed() >= LOGIN_TTL || login.redirect_uri != redirect_uri {
        return None;
    }
    logins.remove(state).map(|login| login.verifier)
}

/// Google's endpoints; replaceable so the flow can be pointed at a test issuer.
#[derive(Clone)]
pub(crate) struct GoogleEndpoints {
    pub auth_url: String,
    pub token_url: String,
    pub user_info_url: String,
    pub load_url: String,
    pub onboard_url: String,
    /// Pause between two looks at a project that is being set up.
    pub poll_every: Duration,
}

impl Default for GoogleEndpoints {
    fn default() -> Self {
        Self {
            auth_url: "https://accounts.google.com/o/oauth2/v2/auth".into(),
            token_url: "https://oauth2.googleapis.com/token".into(),
            user_info_url: "https://www.googleapis.com/oauth2/v2/userinfo".into(),
            load_url: "https://cloudcode-pa.googleapis.com/v1internal:loadCodeAssist".into(),
            onboard_url: "https://cloudcode-pa.googleapis.com/v1internal:onboardUser".into(),
            poll_every: Duration::from_secs(2),
        }
    }
}

/// Which provider a Google login is stored as.
#[derive(Clone, Copy)]
pub(crate) struct GoogleTarget {
    pub provider: &'static str,
    pub id_prefix: &'static str,
    pub name_prefix: &'static str,
    /// Sign in with PKCE and check with Google that the account may use the provider.
    pub verified: bool,
}

pub(crate) const ANTIGRAVITY: GoogleTarget = GoogleTarget {
    provider: "antigravity",
    id_prefix: "ag-",
    name_prefix: "Antigravity",
    verified: true,
};
pub(crate) const AGY_ACP: GoogleTarget = GoogleTarget {
    provider: "agy-acp",
    id_prefix: "agcpy-",
    name_prefix: "Antigravity CLI",
    verified: false,
};

fn env_or(name: &str, fallback: &str) -> String {
    std::env::var(name)
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| fallback.to_owned())
}

fn client_credentials() -> (String, String) {
    (
        env_or("ANTIGRAVITY_OAUTH_CLIENT_ID", ANTIGRAVITY_CLIENT_ID),
        env_or("ANTIGRAVITY_OAUTH_CLIENT_SECRET", ANTIGRAVITY_CLIENT_SECRET),
    )
}

fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({"error": message}))).into_response()
}

/// Callback for the Google login: a reverse-proxied dashboard is pinned to the gateway's own
/// listener, a valid explicit `redirect_uri` wins, and anything else is the upstream default.
pub(crate) fn antigravity_redirect_uri(query: &HashMap<String, String>, port: u16) -> String {
    if query.get("proxy").is_some_and(|value| value == "1") {
        return format!("http://localhost:{port}/callback");
    }
    let redirect = query.get("redirect_uri").map_or("", |value| value.trim());
    if valid_redirect_uri(redirect) {
        redirect.to_owned()
    } else {
        "http://localhost:8080/callback".to_owned()
    }
}

/// GET /api/oauth/{antigravity,agy-acp}/authorize
pub(crate) fn authorize(
    query: &HashMap<String, String>,
    port: u16,
    target: GoogleTarget,
    endpoints: &GoogleEndpoints,
) -> Response {
    let (client_id, _) = client_credentials();
    let redirect_uri = antigravity_redirect_uri(query, port);
    let scope = match query.get("scope").map_or("", String::as_str) {
        "" if target.verified => format!("{} {AICODE_SCOPE}", DEFAULT_SCOPES.join(" ")),
        "" => DEFAULT_SCOPES.join(" "),
        custom => custom.to_owned(),
    };
    let state = match query.get("state").map_or("", String::as_str) {
        "" => random_string(32),
        given => given.to_owned(),
    };
    let mut params = BTreeMap::from([
        ("client_id", client_id),
        ("redirect_uri", redirect_uri.clone()),
        ("response_type", "code".to_owned()),
        ("scope", scope),
        ("access_type", "offline".to_owned()),
        ("prompt", "consent".to_owned()),
        ("state", state.clone()),
    ]);
    if target.verified {
        let Some(challenge) = start_login(&state, &redirect_uri) else {
            return error(
                StatusCode::TOO_MANY_REQUESTS,
                "Too many pending Antigravity sign-ins. Try again later.",
            );
        };
        params.insert("code_challenge", challenge);
        params.insert("code_challenge_method", "S256".to_owned());
    }
    let auth_url = format!("{}?{}", endpoints.auth_url, encode_query(&params));
    if query.get("redirect").is_some_and(|value| value == "true") {
        let mut response = StatusCode::FOUND.into_response();
        if let Ok(location) = HeaderValue::from_str(&auth_url) {
            response.headers_mut().insert(header::LOCATION, location);
        }
        return response;
    }
    Json(json!({
        "url": auth_url,
        "redirectUrl": auth_url,
        "authUrl": auth_url,
        "state": state,
        "redirectUri": redirect_uri,
    }))
    .into_response()
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct ExchangeBody {
    code: Option<String>,
    redirect_uri: Option<String>,
    state: Option<String>,
}

struct GoogleTokens {
    access_token: String,
    refresh_token: String,
    expires_in: i64,
    token_type: String,
    scope: String,
    id_token: String,
}

/// POST /api/oauth/{antigravity,agy-acp}/exchange
pub(crate) async fn exchange(
    state: &ApiState,
    target: GoogleTarget,
    body: &[u8],
    endpoints: &GoogleEndpoints,
) -> Response {
    let Ok(request) = serde_json::from_slice::<ExchangeBody>(&body[..body.len().min(1 << 20)])
    else {
        return error(StatusCode::BAD_REQUEST, "invalid JSON body");
    };
    let code = clean_auth_code(request.code.as_deref().unwrap_or_default());
    let redirect_uri = request
        .redirect_uri
        .as_deref()
        .unwrap_or_default()
        .trim()
        .to_owned();
    if code.is_empty() {
        return error(StatusCode::BAD_REQUEST, "missing code parameter");
    }
    if !valid_redirect_uri(&redirect_uri) {
        return error(StatusCode::BAD_REQUEST, "missing or invalid redirectUri");
    }
    let mut verifier = None;
    if target.verified {
        verifier = finish_login(request.state.as_deref().unwrap_or_default(), &redirect_uri);
        if verifier.is_none() {
            return error(
                StatusCode::BAD_REQUEST,
                "Invalid or expired Antigravity sign-in session. Start sign-in again.",
            );
        }
    }
    let exchanged =
        request_tokens(state, target, &code, &redirect_uri, verifier.as_deref(), endpoints).await;
    let tokens = match exchanged {
        Ok(tokens) => tokens,
        Err(response) => return response,
    };
    if !target.verified {
        return store_connection(state, target, &tokens, None).await;
    }
    if tokens.refresh_token.trim().is_empty() || !(1..=MAX_TOKEN_LIFETIME_S).contains(&tokens.expires_in) {
        return error(
            StatusCode::BAD_GATEWAY,
            "Google did not return valid offline access. Sign in again and approve access.",
        );
    }
    match google_eligibility::verify(&state.http, endpoints, &tokens.access_token).await {
        Ok(account) => store_connection(state, target, &tokens, Some(&account)).await,
        Err(message) => {
            tracing::warn!(%message, "{} account not accepted", target.provider);
            error(StatusCode::FORBIDDEN, &message)
        }
    }
}

async fn request_tokens(
    state: &ApiState,
    target: GoogleTarget,
    code: &str,
    redirect_uri: &str,
    verifier: Option<&str>,
    endpoints: &GoogleEndpoints,
) -> Result<GoogleTokens, Response> {
    let (client_id, client_secret) = client_credentials();
    let provider = target.provider;
    let mut form = vec![
        ("code", code),
        ("client_id", client_id.as_str()),
        ("client_secret", client_secret.as_str()),
        ("redirect_uri", redirect_uri),
        ("grant_type", "authorization_code"),
    ];
    form.extend(verifier.map(|verifier| ("code_verifier", verifier)));
    let response = state
        .http
        .post(&endpoints.token_url)
        .form(&form)
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(|reason| {
            tracing::error!(%reason, "{provider} token exchange failed");
            error(
                StatusCode::BAD_GATEWAY,
                &format!("{provider} token exchange failed"),
            )
        })?;
    let status = response.status();
    let bytes = response
        .bytes()
        .await
        .map_err(|_| error(StatusCode::BAD_GATEWAY, "failed to read token response"))?;
    if status != StatusCode::OK {
        tracing::warn!(
            status = status.as_u16(),
            bytes = bytes.len(),
            "{provider} token exchange non-200"
        );
        return Err(error(
            StatusCode::BAD_GATEWAY,
            &format!("token exchange returned status {}", status.as_u16()),
        ));
    }
    let wire: Value = serde_json::from_slice(&bytes)
        .map_err(|_| error(StatusCode::BAD_GATEWAY, "failed to decode token response"))?;
    let text = |key: &str| {
        wire.get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    let access_token = text("access_token");
    if access_token.is_empty() {
        return Err(error(
            StatusCode::BAD_GATEWAY,
            "missing access_token in token response",
        ));
    }
    Ok(GoogleTokens {
        access_token,
        refresh_token: text("refresh_token"),
        expires_in: wire.get("expires_in").and_then(Value::as_i64).unwrap_or(0),
        token_type: text("token_type"),
        scope: text("scope"),
        id_token: text("id_token"),
    })
}

async fn store_connection(
    state: &ApiState,
    target: GoogleTarget,
    tokens: &GoogleTokens,
    account: Option<&Account>,
) -> Response {
    let email = if let Some(account) = account {
        account.email.clone()
    } else if tokens.id_token.is_empty() {
        String::new()
    } else {
        extract_email_from_jwt(&tokens.id_token)
    };
    // One row per Google account; without an email the refresh token (then luck) identifies it.
    let connection_id = if !email.is_empty() {
        format!("{}{}", target.id_prefix, short_hash(&email))
    } else if !tokens.refresh_token.is_empty() {
        format!("{}{}", target.id_prefix, short_hash(&tokens.refresh_token))
    } else {
        format!("{}{}", target.id_prefix, random_string(12))
    };
    let name = connection_display_name(target.provider, "", &email, target.name_prefix);
    let mut data = Map::new();
    data.insert("apiKey".into(), json!(tokens.access_token));
    data.insert("accessToken".into(), json!(tokens.access_token));
    data.insert("tokenType".into(), json!(tokens.token_type));
    let project_id = account.map_or(DEFAULT_PROJECT_ID, |account| &account.project_id);
    data.insert("projectId".into(), json!(project_id));
    if let Some(account) = account {
        let aicode = tokens.scope.split_whitespace().any(|scope| scope == AICODE_SCOPE);
        data.insert(
            "providerSpecificData".into(),
            json!({"antigravityAccountBinding": account.binding, "aicodeScopeGranted": aicode}),
        );
    }
    if !tokens.refresh_token.is_empty() {
        data.insert("refreshToken".into(), json!(tokens.refresh_token));
    }
    if !email.is_empty() {
        data.insert("email".into(), json!(email));
    }
    if !tokens.id_token.is_empty() {
        data.insert("idToken".into(), json!(tokens.id_token));
    }
    if !tokens.scope.is_empty() {
        data.insert("scope".into(), json!(tokens.scope));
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
    let _lock = busbar_chat::service::lock_oauth_connection(&connection_id).await;
    let existing = state
        .repo
        .get_provider_connection_by_id(&connection_id)
        .ok()
        .flatten();
    let saved = match existing {
        Some(existing) => {
            // A re-login keeps the refresh token Google omitted and any project the operator set.
            if let Ok(old) = serde_json::from_str::<Value>(&existing.data) {
                let parked = old.get("testStatus").and_then(Value::as_str) == Some("reauth_required");
                if parked && tokens.refresh_token.is_empty() {
                    data.remove("refreshToken");
                }
                if !parked && tokens.refresh_token.is_empty()
                    && let Some(refresh) = old
                        .get("refreshToken")
                        .and_then(Value::as_str)
                        .filter(|value| !value.is_empty())
                {
                    data.insert("refreshToken".into(), json!(refresh));
                }
                let project = |value: Option<&Value>| {
                    value
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|id| !id.is_empty())
                        .map(str::to_owned)
                };
                if let Some(id) = project(old.get("projectId"))
                    .or_else(|| project(old.pointer("/providerSpecificData/projectId")))
                    .filter(|id| id != DEFAULT_PROJECT_ID)
                {
                    data.insert("projectId".into(), json!(id));
                }
                if let Some(account) = account {
                    let bound = old
                        .pointer("/providerSpecificData/antigravityAccountBinding")
                        .and_then(Value::as_str);
                    if bound.is_some_and(|bound| bound != account.binding) {
                        return error(
                            StatusCode::CONFLICT,
                            "Sign in with the original Google account or add a separate Antigravity connection.",
                        );
                    }
                    let mut settings =
                        old.get("providerSpecificData").and_then(Value::as_object).cloned().unwrap_or_default();
                    if let Some(Value::Object(fresh)) = data.remove("providerSpecificData") {
                        settings.extend(fresh);
                    }
                    data.insert("providerSpecificData".into(), Value::Object(settings));
                }
            }
            serde_json::to_string(&data)
                .map_err(|reason| reason.to_string())
                .and_then(|encoded| {
                    state
                        .repo
                        .replace_provider_connection_payload(&connection_id, &name, &encoded)
                        .map_err(|reason| reason.to_string())
                })
        }
        None => state
            .repo
            .create_provider_connection(
                &connection_id,
                target.provider,
                "oauth",
                &name,
                None,
                &data,
            )
            .map_err(|reason| reason.to_string()),
    };
    if let Err(reason) = saved {
        tracing::error!(conn = %connection_id, %reason, "save {} connection failed", target.provider);
        return error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "failed to save connection",
        );
    }
    Json(json!({
        "success": true,
        "connection": {
            "id": connection_id,
            "provider": target.provider,
            "email": email,
            "displayName": name,
        },
    }))
    .into_response()
}
