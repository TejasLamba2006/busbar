use axum::{
    Json,
    body::Body,
    extract::State,
    http::{HeaderMap, Method, Request, StatusCode, Version, header, uri::Authority},
    middleware::Next,
    response::{IntoResponse, Response},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac};
use busbar_db::repo::{ApiKey, Repo, api_key_lookup_hash, verify_api_key};
use rand::TryRngCore;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha1::Sha1;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    path::Path,
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::task;
pub mod client_routes;
pub mod clientip;
pub mod errors;
pub mod key_routes;
pub mod keycache;
pub mod middleware;
pub mod sso;
#[cfg(test)]
mod test_env;
pub mod token;
pub mod token_refresh;
pub mod vault;
pub mod webhook;

type HmacSha256 = Hmac<Sha256>;
pub const COOKIE_NAME: &str = "auth_token";
pub const CLI_TOKEN_HEADER: &str = "x-9r-cli-token";
pub const TOKEN_TTL: Duration = Duration::from_secs(24 * 60 * 60);
pub const NEVER_SESSION_MAX_AGE: Duration = Duration::from_secs(400 * 24 * 60 * 60);
const CLI_SALT: &str = "9r-cli-auth";

pub fn session_ttl_value(value: &str) -> Option<Duration> {
    match value {
        "15m" => Some(Duration::from_secs(15 * 60)),
        "1h" => Some(Duration::from_secs(60 * 60)),
        "24h" => Some(TOKEN_TTL),
        "7d" => Some(Duration::from_secs(7 * 24 * 60 * 60)),
        "never" => Some(Duration::ZERO),
        _ => None,
    }
}

pub fn session_ttl_from_settings(settings: &serde_json::Map<String, Value>) -> Duration {
    settings
        .get("sessionTimeout")
        .and_then(Value::as_str)
        .and_then(session_ttl_value)
        .unwrap_or(TOKEN_TTL)
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginLockout {
    pub ip: String,
    pub fails: u8,
    pub lock_level: usize,
    pub lock_until: u64,
    pub last_fail_at: u64,
}

struct LoginAttempt {
    failures: u8,
    lock_until: SystemTime,
    lock_level: usize,
    last_fail: SystemTime,
    /// Attempts being verified right now; they count against the five until they end.
    pending: u8,
}
static LOGIN_ATTEMPTS: LazyLock<Mutex<HashMap<String, LoginAttempt>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
const LOGIN_LOCK_STEPS: [Duration; 4] = [
    Duration::from_secs(30),
    Duration::from_secs(120),
    Duration::from_secs(600),
    Duration::from_secs(1800),
];
const MAX_LOGIN_BUCKETS: usize = 5000;

#[derive(Clone)]
pub struct AuthState {
    pub repo: Arc<Repo>,
    pub jwt_secret: Arc<str>,
    pub cli_token: Arc<str>,
    pub initial_password: Option<Arc<str>>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SessionClaims {
    pub authenticated: bool,
    /// Set by Busbar only, which signs with the same secret: `master` or `client`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub role: String,
    /// The API key row a client session logs in with.
    #[serde(default, rename = "apiKeyId", skip_serializing_if = "String::is_empty")]
    pub api_key_id: String,
    #[serde(default, rename = "clientEmail", skip_serializing_if = "Option::is_none")]
    pub client_email: Option<String>,
    #[serde(default)]
    pub iat: u64,
    #[serde(default)]
    pub exp: u64,
    #[serde(default, rename = "tv")]
    pub token_version: i64,
    #[serde(default, rename = "ph")]
    pub password_fingerprint: String,
    #[serde(
        default,
        rename = "oidc",
        alias = "oidcLogin",
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub oidc_login: bool,
    #[serde(
        default,
        rename = "saml",
        alias = "samlLogin",
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub saml_login: bool,
    #[serde(default, rename = "oidcName", skip_serializing_if = "Option::is_none")]
    pub oidc_name: Option<String>,
    #[serde(default, rename = "oidcEmail", skip_serializing_if = "Option::is_none")]
    pub oidc_email: Option<String>,
    #[serde(default, rename = "samlName", skip_serializing_if = "Option::is_none")]
    pub saml_name: Option<String>,
    #[serde(default, rename = "samlEmail", skip_serializing_if = "Option::is_none")]
    pub saml_email: Option<String>,
    #[serde(default, rename = "email", skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(
        default,
        rename = "displayName",
        skip_serializing_if = "Option::is_none"
    )]
    pub display_name: Option<String>,
}

pub fn sign_session(
    secret: &str,
    now: SystemTime,
    ttl: Duration,
    token_version: i64,
    password: &str,
) -> Result<String, String> {
    sign_claims(
        secret,
        now,
        ttl,
        SessionClaims {
            token_version,
            password_fingerprint: hex::encode(Sha256::digest(password.as_bytes())),
            ..SessionClaims::default()
        },
    )
}

/// A session for the owner of one API key. The token never carries the key itself; `ph` holds
/// a fingerprint of the key's secret instead of the master password's.
pub fn sign_client_session(
    secret: &str,
    now: SystemTime,
    ttl: Duration,
    token_version: i64,
    key: &ApiKey,
) -> Result<String, String> {
    sign_claims(
        secret,
        now,
        ttl,
        SessionClaims {
            role: "client".into(),
            api_key_id: key.id.clone(),
            client_email: Some(client_routes::client_email(key)),
            token_version,
            password_fingerprint: client_routes::key_fingerprint(key),
            ..SessionClaims::default()
        },
    )
}

// Keep SSO identity fields explicit at this boundary; callers supply verified claims.
#[allow(clippy::too_many_arguments)]
pub fn sign_sso_session(
    secret: &str,
    now: SystemTime,
    ttl: Duration,
    token_version: i64,
    password: &str,
    oidc_login: bool,
    email: String,
    display_name: String,
) -> Result<String, String> {
    sign_claims(
        secret,
        now,
        ttl,
        SessionClaims {
            token_version,
            password_fingerprint: hex::encode(Sha256::digest(password.as_bytes())),
            oidc_login,
            saml_login: !oidc_login,
            oidc_email: oidc_login.then(|| email.clone()),
            oidc_name: oidc_login.then(|| display_name.clone()),
            saml_email: (!oidc_login).then(|| email.clone()),
            saml_name: (!oidc_login).then(|| display_name.clone()),
            email: Some(email),
            display_name: Some(display_name),
            ..SessionClaims::default()
        },
    )
}

fn sign_claims(
    secret: &str,
    now: SystemTime,
    ttl: Duration,
    mut claims: SessionClaims,
) -> Result<String, String> {
    if secret.is_empty() {
        return Err("no jwt secret available".into());
    }
    claims.authenticated = true;
    claims.iat = now
        .duration_since(UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_secs();
    claims.exp = if ttl.is_zero() {
        0
    } else {
        claims.iat.saturating_add(ttl.as_secs())
    };
    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"HS256","typ":"JWT"}"#);
    let payload = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims).map_err(|e| e.to_string())?);
    let input = format!("{header}.{payload}");
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).map_err(|e| e.to_string())?;
    mac.update(input.as_bytes());
    Ok(format!(
        "{input}.{}",
        URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
    ))
}

/// The claims of an owner session. A client's token is not one.
pub fn verify_session(token: &str, secret: &str, now: SystemTime) -> Option<SessionClaims> {
    decode_session(token, secret, now).filter(|claims| matches!(claims.role.as_str(), "" | "master"))
}

/// Signature and expiry only; the caller decides what the role may do.
fn decode_session(token: &str, secret: &str, now: SystemTime) -> Option<SessionClaims> {
    if token.is_empty() || secret.is_empty() {
        return None;
    }
    let mut parts = token.split('.');
    let (header, payload, signature) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() {
        return None;
    }
    let header_json: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(header).ok()?).ok()?;
    if header_json.get("alg")?.as_str()? != "HS256" {
        return None;
    }
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).ok()?;
    mac.update(format!("{header}.{payload}").as_bytes());
    mac.verify_slice(&URL_SAFE_NO_PAD.decode(signature).ok()?)
        .ok()?;
    let mut claims: SessionClaims =
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload).ok()?).ok()?;
    // Tokens minted by the Go server carry the per-flow identity keys only.
    if claims.email.is_none() {
        claims.email = claims
            .oidc_email
            .clone()
            .or_else(|| claims.saml_email.clone());
    }
    if claims.display_name.is_none() {
        claims.display_name = claims
            .oidc_name
            .clone()
            .or_else(|| claims.saml_name.clone());
    }
    let now = now.duration_since(UNIX_EPOCH).ok()?.as_secs();
    (claims.authenticated && (claims.exp == 0 || now <= claims.exp)).then_some(claims)
}

pub fn session_cookie(token: &str, ttl: Duration, secure: bool) -> String {
    let max_age = if ttl.is_zero() {
        NEVER_SESSION_MAX_AGE.as_secs()
    } else {
        ttl.as_secs()
    };
    format!(
        "{COOKIE_NAME}={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age={max_age}{}",
        if secure { "; Secure" } else { "" }
    )
}

pub fn derive_cli_token(machine_id: &str, cli_secret: &str) -> String {
    let digest = Sha256::digest(format!("{machine_id}{CLI_SALT}{cli_secret}").as_bytes());
    hex::encode(digest)[..16].to_owned()
}

/// Loads a hex secret file, generating and persisting `bytes` random bytes (mode 0600) on first
/// use. The write goes through a hidden temp file that never survives: a half-written
/// machine-id or cli-secret would make every later CLI token derive from different bytes.
pub fn load_or_create_secret(path: &Path, bytes: usize) -> std::io::Result<String> {
    if let Ok(value) = std::fs::read_to_string(path) {
        let value = value.trim();
        if !value.is_empty() {
            return Ok(value.to_owned());
        }
    }
    let mut random = vec![0; bytes];
    rand::rngs::OsRng
        .try_fill_bytes(&mut random)
        .map_err(std::io::Error::other)?;
    let value = hex::encode(random);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let temp = path.with_file_name(format!(".tmp-{name}-{}", std::process::id()));
    let written =
        write_private_file(&temp, value.as_bytes()).and_then(|()| std::fs::rename(&temp, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    written?;
    Ok(value)
}

fn write_private_file(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(contents)?;
    file.sync_all()
}

/// The local CLI token for a data directory, creating `machine-id` and `auth/cli-secret` on first
/// use exactly like upstream's `loadRawMachineId` / `loadCliSecret`.
pub fn cli_token_for_data_dir(data_dir: &Path) -> std::io::Result<String> {
    let machine_id = load_or_create_secret(&data_dir.join("machine-id"), 16)?;
    let secret = load_or_create_secret(&data_dir.join("auth").join("cli-secret"), 32)?;
    Ok(derive_cli_token(&machine_id, &secret))
}

pub fn valid_cli_token(provided: &str, expected: &str) -> bool {
    if provided.len() != expected.len() || expected.is_empty() {
        return false;
    }
    use subtle::ConstantTimeEq;
    provided.as_bytes().ct_eq(expected.as_bytes()).into()
}

/// The owner's session claims of a request.
pub fn session_claims(headers: &HeaderMap, state: &AuthState) -> Option<SessionClaims> {
    cookie_claims(headers, state).filter(|claims| matches!(claims.role.as_str(), "" | "master"))
}

fn cookie_claims(headers: &HeaderMap, state: &AuthState) -> Option<SessionClaims> {
    let cookie = headers.get(header::COOKIE)?.to_str().ok()?;
    let value = cookie
        .split(';')
        .filter_map(|part| part.trim().split_once('='))
        .find_map(|(name, value)| (name == COOKIE_NAME).then_some(value))?;
    decode_session(value, &state.jwt_secret, SystemTime::now())
}

/// The session claims of a request, only while the token is inside the current revocation epoch
/// (settings `tokenVersion` plus a fingerprint of the stored password hash): any password change
/// revokes every older token. Unlike [`session_claims`] this reads the settings row.
pub async fn current_session_claims(
    headers: &HeaderMap,
    state: &AuthState,
) -> Option<SessionClaims> {
    let claims = session_claims(headers, state)?;
    let repo = state.repo.clone();
    task::spawn_blocking(move || {
        let settings = repo.get_settings_raw().ok()?;
        let version = settings
            .get("tokenVersion")
            .and_then(Value::as_i64)
            .filter(|value| *value >= 0)
            .unwrap_or(0);
        let fingerprint = hex::encode(Sha256::digest(
            settings
                .get("password")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .as_bytes(),
        ));
        // Go claimsCurrent: tokens minted before the fingerprint existed (Node/Busbar) carry no `ph`
        // and are judged by their epoch alone.
        (claims.token_version == version
            && (claims.password_fingerprint.is_empty()
                || claims.password_fingerprint == fingerprint))
            .then_some(claims)
    })
    .await
    .ok()
    .flatten()
}

pub async fn current_session(headers: HeaderMap, state: &AuthState) -> bool {
    current_session_claims(&headers, state).await.is_some()
}

/// Busbar's log pages under `/api/usage/`.
fn is_log_path(path: &str) -> bool {
    let Some(page) = path.strip_prefix("/api/usage/") else {
        return false;
    };
    matches!(
        page,
        "activity" | "errors" | "history" | "logs" | "request-logs" | "request-log" | "request-timeline" | "proxy-logs"
    ) || page.starts_with("request-log/")
}

/// Public browser-flow and bootstrap routes that sit behind the dashboard gate in this router but
/// authenticate themselves (Go registers them on a router with no gate).
fn is_public_path(path: &str) -> bool {
    matches!(
        path,
        "/api/setup"
            | "/api/auth/reset-password"
            | "/api/auth/oidc/start"
            | "/api/auth/oidc/callback"
            | "/api/auth/saml/start"
            | "/api/auth/saml/acs"
            | "/api/auth/saml/metadata"
            | "/api/version/status"
            | "/api/version/check"
    )
}

/// Routes that need a full admin session or the CLI token (client API keys and
/// `requireLogin=false` are not enough), mirroring upstream `ALWAYS_PROTECTED`.
pub fn is_always_protected_path(path: &str) -> bool {
    matches!(
        path,
        "/api/shutdown"
            | "/api/settings/database"
            | "/api/settings/database/prune"
            | "/api/settings/database/prune-usage"
            | "/api/settings/database/vacuum"
            | "/api/version/shutdown"
            | "/api/version/update"
            | "/api/version/auto-update"
            | "/api/system/restart"
            | "/admin/health/reset"
            | "/api/oauth/commandcode/auto-import"
            | "/api/oauth/cursor/auto-import"
            | "/api/oauth/kiro/auto-import"
            | "/api/blocked-ips"
            | "/api/security/lockouts"
            | "/api/auth/totp"
    )
}

fn api_key_from_request(request: &Request<Body>) -> Option<String> {
    let auth = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if let Some((scheme, key)) = auth.split_once(' ')
        && scheme.eq_ignore_ascii_case("bearer")
        && !key.trim().is_empty()
    {
        return Some(key.trim().to_owned());
    }
    // The second is what Google's SDK and Gemini CLI send.
    for name in ["x-api-key", "x-goog-api-key"] {
        if let Some(key) = request.headers().get(name).and_then(|v| v.to_str().ok()).filter(|v| !v.is_empty()) {
            return Some(key.to_owned());
        }
    }
    if request.uri().path().ends_with("/stream") {
        for (name, value) in request
            .uri()
            .query()
            .unwrap_or_default()
            .split('&')
            .filter_map(|part| part.split_once('='))
        {
            if matches!(name, "key" | "apiKey") && !value.is_empty() {
                return Some(value.to_owned());
            }
        }
    }
    None
}

#[derive(Clone, Debug)]
pub struct AuthenticatedApiKey(pub ApiKey);

/// How long a verified key is remembered, so the argon2 cost is paid once per window. A revoked
/// or deleted key cannot outlive it.
static API_KEY_CACHE: LazyLock<keycache::Cache<ApiKey>> =
    LazyLock::new(|| keycache::Cache::new(keycache::CACHE_TTL, keycache::CACHE_CAPACITY));

/// A key that passed verification within the cache TTL, by lookup hash.
pub fn cached_api_key(lookup_hash: &str) -> Option<ApiKey> {
    API_KEY_CACHE.get(lookup_hash)
}

fn cache_api_key(lookup_hash: &str, row: &ApiKey) {
    API_KEY_CACHE.set(lookup_hash, row.clone());
}

/// Drops every cached row of one API key, so a delete, deactivation, rotation or policy write
/// takes effect now instead of after the cache TTL.
pub fn invalidate_api_key(api_key_id: &str) {
    if !api_key_id.is_empty() {
        API_KEY_CACHE.invalidate_where(|row| row.id == api_key_id);
    }
}

/// Drops every cached key, for a restore that replaced the whole key table.
pub fn invalidate_all_api_keys() {
    API_KEY_CACHE.invalidate_where(|_| true);
}

/// A row that carries an argon2id verifier must match it; plaintext rows were matched on the
/// plaintext column itself, so there is nothing left to check.
fn verify_row(plaintext: &str, row: &ApiKey) -> bool {
    row.key_hash
        .as_deref()
        .filter(|encoded| !encoded.is_empty())
        .is_none_or(|encoded| verify_api_key(plaintext, encoded))
}

/// Finds the row for an incoming key: the plaintext column first (matching upstream), then the
/// lookup hash for rows created under F-6. Rows are never rewritten.
async fn resolve_api_key(repo: Arc<Repo>, key: String) -> Result<Option<ApiKey>, String> {
    task::spawn_blocking(move || {
        let row = match repo.get_api_key_by_key(&key).map_err(|e| e.to_string())? {
            Some(row) => Some(row),
            None => repo
                .find_api_key_by_lookup(&api_key_lookup_hash(&key))
                .map_err(|e| e.to_string())?,
        };
        Ok(row.filter(|row| verify_row(&key, row)))
    })
    .await
    .map_err(|e| e.to_string())?
}

async fn find_api_key(repo: Arc<Repo>, key: String) -> Result<Option<ApiKey>, String> {
    resolve_api_key(repo, key).await
}

/// Busbar `authenticateClientKey`: the row behind the key a client signs in with. An email, when
/// given, must name the key.
pub async fn authenticate_client_key(state: &AuthState, email: &str, key: &str) -> Option<ApiKey> {
    let key = key.trim();
    if key.is_empty() {
        return None;
    }
    let row = find_api_key(state.repo.clone(), key.to_owned()).await.ok().flatten()?;
    let email = email.trim();
    (client_routes::may_log_in(&row)
        && (email.is_empty()
            || client_routes::client_email(&row).to_lowercase() == email.to_lowercase()))
    .then_some(row)
}

/// Absent, null or empty means no expiry. Expiry grants access, so a value that cannot be
/// read denies it.
fn api_key_expired(row: &ApiKey) -> bool {
    match row.extra.get("expiresAt") {
        None | Some(Value::Null) => false,
        Some(Value::String(v)) if v.is_empty() => false,
        Some(v) => v
            .as_str()
            .and_then(|v| chrono::DateTime::parse_from_rfc3339(v).ok())
            .is_none_or(|expiry| chrono::Utc::now() > expiry),
    }
}

fn json_error(status: StatusCode, message: &str) -> Response {
    errors::json_error(status, message)
}

pub async fn require_api_key(
    State(state): State<AuthState>,
    mut request: Request<Body>,
    next: Next,
) -> Response {
    let Some(key) = api_key_from_request(&request) else {
        if serves_without_key(&state, &request).await {
            return next.run(request).await;
        }
        return json_error(
            StatusCode::UNAUTHORIZED,
            "Authentication required. Provide an API key via Authorization: Bearer <key> header or ?key=<key> query parameter.",
        );
    };
    let lookup = api_key_lookup_hash(&key);
    let row = match cached_api_key(&lookup) {
        Some(row) => row,
        None => match find_api_key(state.repo.clone(), key).await {
            Ok(Some(row)) => {
                // Only a verified key enters the cache.
                cache_api_key(&lookup, &row);
                row
            }
            // Many clients cannot leave the key out, so 1.x takes a key that is no good for none.
            Ok(None) if serves_without_key(&state, &request).await => return next.run(request).await,
            Ok(None) => return json_error(StatusCode::UNAUTHORIZED, "Invalid API key."),
            Err(error) => {
                tracing::error!(%error, "API key lookup failed");
                return json_error(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error");
            }
        },
    };
    let expired = api_key_expired(&row);
    if (row.is_active != 1 || expired) && serves_without_key(&state, &request).await {
        return next.run(request).await;
    }
    if row.is_active != 1 {
        return json_error(StatusCode::UNAUTHORIZED, "Invalid or inactive API key.");
    }
    if expired {
        return json_error(StatusCode::UNAUTHORIZED, "API key expired.");
    }
    if let Some(rule) = row.refused_rule() {
        tracing::warn!(key_id = %row.id, rule, "refused an API key for its Busbar access rule");
        return errors::json_error_type(
            StatusCode::FORBIDDEN,
            "permission_error",
            "key_rule_refused",
            &format!("This API key is refused. It has {rule}."),
        );
    }
    let path = request.uri().path();
    // A key with a model list or client account may call only the routes that apply both.
    let refused = row.refused_endpoint(path).or_else(|| {
        ((row.has_model_rule() && !key_routes::enforces_key_rules(path))
            || key_routes::is_operator_route(path))
        .then(|| path.to_owned())
    });
    if let Some(endpoint) = refused {
        tracing::warn!(key_id = %row.id, endpoint, "refused an API key on an endpoint it may not call");
        return errors::json_error_type(
            StatusCode::FORBIDDEN,
            "permission_error",
            "endpoint_not_allowed",
            &format!("API key is not authorized for endpoint {endpoint}"),
        );
    }
    // Usage accounting runs after every check that can reject, so a refused request is never
    // counted. Best effort: bookkeeping must not fail a served request.
    if let Ok(Some(uses)) = state.repo.count_api_key_use(&row.id) {
        let repo = state.repo.clone();
        let id = row.id.clone();
        task::spawn_blocking(move || {
            let _ = repo.store_api_key_uses(&id, uses);
        });
    }
    request.extensions_mut().insert(AuthenticatedApiKey(row));
    next.run(request).await
}

/// Whether the owner turned the API key rule off. Only a stored `false` does: a new install has no
/// such setting and asks for a key.
pub fn api_key_optional(settings: &serde_json::Map<String, Value>) -> bool {
    settings.get("requireApiKey") == Some(&Value::Bool(false))
}

/// With the rule off, programs on this machine are served without a key, as in Busbar 1.x; a
/// request through a proxy or a tunnel still needs a valid one. Only the routes a client uses
/// open up, so a route added later stays closed. Local clients speak HTTP/1.1 or later, and an
/// nginx that passes on neither the client's address nor its host name asks in HTTP/1.0.
fn serves_without_key(state: &AuthState, request: &Request<Body>) -> impl Future<Output = bool> + use<> {
    let path = request.uri().path();
    let client_on_this_machine = key_routes::enforces_key_rules(path)
        && !key_routes::is_operator_route(path)
        && is_local_request(request)
        && request.version() >= Version::HTTP_11;
    let repo = state.repo.clone();
    async move {
        client_on_this_machine
            && task::spawn_blocking(move || repo.get_settings_raw().is_ok_and(|settings| api_key_optional(&settings)))
                .await
                .unwrap_or(false)
    }
}

async fn require_login(state: &AuthState) -> bool {
    let repo = state.repo.clone();
    task::spawn_blocking(move || {
        repo.get_settings_raw()
            .map(|s| {
                s.get("requireLogin")
                    .and_then(Value::as_bool)
                    .unwrap_or(true)
            })
            .unwrap_or(true)
    })
    .await
    .unwrap_or(true)
}

fn cli_authorized(headers: &HeaderMap, state: &AuthState) -> bool {
    headers
        .get(CLI_TOKEN_HEADER)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| valid_cli_token(v, &state.cli_token))
}

pub async fn require_dashboard_auth(
    State(state): State<AuthState>,
    mut request: Request<Body>,
    next: Next,
) -> Response {
    // An OAuth popup can return on 127.0.0.1, where the localhost dashboard cookie is not sent, so
    // this machine's own relay write is open; reading the entry back still needs dashboard auth.
    let local_relay = request.method() == Method::POST
        && request.uri().path() == "/api/oauth/relay"
        && is_local_request(&request);
    if !local_relay && let Some(refusal) = cross_site_write(&state, &request) {
        return refusal;
    }
    match client_routes::admit_client(&state, &mut request).await {
        Ok(true) => return next.run(request).await,
        Ok(false) => {}
        Err(refusal) => return refusal,
    }
    let path = request.uri().path().to_owned();
    if is_public_path(&path) {
        return next.run(request).await;
    }
    if local_relay {
        return next.run(request).await;
    }
    let headers = request.headers().clone();
    let session = current_session(headers.clone(), &state).await;
    // Operational logs: a client API key never reads them.
    if is_log_path(&path)
        || matches!(
            path.as_str(),
            "/api/translator/console-logs"
                | "/api/translator/console-logs/stream"
                | "/api/translator/console-logs/level"
                | "/api/translator/console-logs/export"
                | "/api/translator/console-logs/tail"
        )
    {
        if !require_login(&state).await || session || cli_authorized(&headers, &state) {
            return next.run(request).await;
        }
        return json_error(
            StatusCode::UNAUTHORIZED,
            "Unauthorized: dashboard session required",
        );
    }
    if is_always_protected_path(&path) {
        if session
            || cli_authorized(&headers, &state)
            || (path == "/api/settings/database" && request.headers().contains_key("x-9r-password"))
            || (matches!(
                path.as_str(),
                "/api/settings/database/prune"
                    | "/api/settings/database/prune-usage"
                    | "/api/settings/database/vacuum"
            ) && !require_login(&state).await)
        {
            return next.run(request).await;
        }
        return json_error(
            StatusCode::UNAUTHORIZED,
            "Unauthorized: admin session or CLI token required",
        );
    }
    // Keys are given to other people: one never acts as the owner, it opens the engine only.
    if !require_login(&state).await || session || cli_authorized(&headers, &state) {
        return next.run(request).await;
    }
    json_error(
        StatusCode::UNAUTHORIZED,
        "Unauthorized: dashboard session required",
    )
}

#[cfg(test)]
mod parity_tests {
    use super::*;

    // go: internal/middleware/dashboard_auth_test.go::TestStorageMaintenanceAdmittedWhenLoginDisabled
    #[tokio::test]
    async fn storage_maintenance_paths_stay_always_protected() {
        for path in [
            "/api/settings/database/prune",
            "/api/settings/database/prune-usage",
            "/api/settings/database/vacuum",
        ] {
            assert!(is_always_protected_path(path), "{path}");
        }
    }

    // go: internal/middleware/dashboard_auth_test.go::TestPasswordHeaderScopeKeepsOtherCredentialsWorking
    #[test]
    fn password_header_is_scoped_to_database_export() {
        assert!(is_always_protected_path("/api/settings/database"));
        assert!(!is_always_protected_path("/api/translator/console-logs"));
        assert!(!is_always_protected_path(
            "/api/translator/console-logs/stream"
        ));
    }
}

pub async fn require_admin_auth(
    State(state): State<AuthState>,
    mut request: Request<Body>,
    next: Next,
) -> Response {
    if let Some(refusal) = cross_site_write(&state, &request) {
        return refusal;
    }
    match client_routes::admit_client(&state, &mut request).await {
        Ok(true) => return next.run(request).await,
        Ok(false) => {}
        Err(refusal) => return refusal,
    }
    let headers = request.headers().clone();
    if current_session(headers.clone(), &state).await
        || cli_authorized(&headers, &state)
        || (request.uri().path() == "/api/settings/database"
            && request.headers().contains_key("x-9r-password"))
    {
        next.run(request).await
    } else {
        json_error(
            StatusCode::UNAUTHORIZED,
            "Unauthorized: admin session or CLI token required",
        )
    }
}

/// Gates console-log APIs to dashboard sessions or the local CLI token. Engine client keys never
/// grant access to operational logs, and `requireLogin=false` still allows an unauthenticated
/// local dashboard.
pub async fn require_console_log_auth(
    State(state): State<AuthState>,
    request: Request<Body>,
    next: Next,
) -> Response {
    let headers = request.headers().clone();
    if !require_login(&state).await
        || current_session(headers.clone(), &state).await
        || cli_authorized(&headers, &state)
    {
        return next.run(request).await;
    }
    json_error(
        StatusCode::UNAUTHORIZED,
        "Unauthorized: dashboard session required",
    )
}

/// Whether a navigation arrives via the tunnel/tailscale hostname while dashboard access over it
/// is not explicitly enabled (Go `TunnelLoginBlocked`).
pub fn tunnel_login_blocked(host: &str, settings: &serde_json::Map<String, Value>) -> bool {
    if settings
        .get("tunnelDashboardAccess")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return false;
    }
    let host = host.to_ascii_lowercase();
    let host = match host.strip_prefix('[') {
        Some(rest) => rest.split_once(']').map_or(rest, |(inner, _)| inner),
        None => match host.rsplit_once(':') {
            Some((name, port))
                if !name.contains(':') && port.bytes().all(|b| b.is_ascii_digit()) =>
            {
                name
            }
            _ => host.as_str(),
        },
    }
    .to_owned();
    ["tunnelUrl", "tailscaleUrl"].iter().any(|key| {
        settings
            .get(*key)
            .and_then(Value::as_str)
            .filter(|raw| !raw.is_empty())
            .and_then(|raw| url::Url::parse(raw).ok())
            .and_then(|url| {
                url.host_str()
                    .map(|name| name.trim_matches(['[', ']']).to_ascii_lowercase())
            })
            .is_some_and(|tunnel_host| !tunnel_host.is_empty() && tunnel_host == host)
    })
}

/// Redirects a client session to its own pages, browser navigations to `/login` when login is
/// required and the session is missing,
/// and when the page is reached through a tunnel host with dashboard access disabled.
pub async fn require_dashboard_page(
    State(state): State<AuthState>,
    request: Request<Body>,
    next: Next,
) -> Response {
    let headers = request.headers().clone();
    let login_required = require_login(&state).await;
    if login_required {
        let host = headers
            .get(header::HOST)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        let repo = state.repo.clone();
        let blocked = task::spawn_blocking(move || {
            repo.get_settings_raw()
                .is_ok_and(|settings| tunnel_login_blocked(&host, &settings))
        })
        .await
        .unwrap_or(false);
        if blocked {
            return (StatusCode::FOUND, [(header::LOCATION, "/login")]).into_response();
        }
    }
    if client_routes::client_session(&headers, &state).await.is_some() {
        return if client_routes::client_page(request.uri().path()) {
            next.run(request).await
        } else {
            (StatusCode::FOUND, [(header::LOCATION, "/dashboard/providers")]).into_response()
        };
    }
    if !login_required || current_session(headers, &state).await {
        next.run(request).await
    } else {
        (StatusCode::FOUND, [(header::LOCATION, "/login")]).into_response()
    }
}

/// Whether a request was made on this machine by its own user. A loopback peer alone proves
/// nothing: the built-in tunnel and any reverse proxy on this host dial from loopback too. So no
/// forwarding header may be present, and `Host` and `Origin` (when sent) must name this machine.
/// A proxy that rewrites `Host` to a loopback name and adds no header looks the same as a local
/// caller; only a secret (CLI token, password, session) tells them apart.
pub fn is_local_request(request: &Request<Body>) -> bool {
    let peer = request
        .extensions()
        .get::<axum::extract::ConnectInfo<SocketAddr>>()
        .map(|connect| connect.0);
    is_local_caller(peer, request.headers())
}

/// [`is_local_request`] for a handler that holds the peer and headers apart.
pub fn is_local_caller(peer: Option<SocketAddr>, headers: &HeaderMap) -> bool {
    peer.is_some_and(|peer| peer.ip().to_canonical().is_loopback())
        && !headers.keys().any(|name| {
            let name = name.as_str();
            name.starts_with("x-forwarded-")
                || matches!(
                    name,
                    "forwarded" | "x-real-ip" | "cf-connecting-ip" | "cf-ray" | "true-client-ip" | "via" | "x-9r-via-proxy"
                )
        })
        // Absent only from a hand-written client, which could as well send `localhost`.
        && headers.get(header::HOST).is_none_or(|host| {
            host.to_str()
                .ok()
                .and_then(|host| host.parse::<Authority>().ok())
                .is_some_and(|authority| is_loopback_name(authority.host()))
        })
        && headers.get(header::ORIGIN).is_none_or(|origin| {
            origin
                .to_str()
                .ok()
                .and_then(|origin| url::Url::parse(origin).ok())
                .is_some_and(|url| url.host_str().is_some_and(is_loopback_name))
        })
}

fn is_loopback_name(host: &str) -> bool {
    let host = host.trim_start_matches('[').trim_end_matches(']');
    host.eq_ignore_ascii_case("localhost")
        || host.parse::<IpAddr>().is_ok_and(|ip| ip.to_canonical().is_loopback())
}

/// Busbar `sameOrigin`: a browser always names its origin on a write; a caller without one is not
/// riding a browser's cookie.
pub fn same_origin(headers: &HeaderMap) -> bool {
    let text = |name: &str| headers.get(name).and_then(|value| value.to_str().ok());
    // The browser's own verdict, which a proxy that rewrites `host` (the dev server) cannot blur
    // and a page cannot forge.
    if let Some(site) = text("sec-fetch-site") {
        return matches!(site, "same-origin" | "none");
    }
    let Some(origin) = text("origin") else {
        return true;
    };
    let Some(host) = text("x-forwarded-host").or_else(|| text("host")) else {
        return false;
    };
    let Some((scheme, authority)) = origin.split_once("://") else {
        return false;
    };
    // Behind a TLS proxy that sends no `x-forwarded-proto` the scheme is unknown here.
    authority.eq_ignore_ascii_case(host)
        && text("x-forwarded-proto").is_none_or(|proto| proto.eq_ignore_ascii_case(scheme))
}

/// The refusal for a write a foreign website made the user's browser send: with login off, or with
/// any credential the browser adds by itself, it would otherwise change state.
fn cross_site_write(state: &AuthState, request: &Request<Body>) -> Option<Response> {
    let safe = matches!(*request.method(), Method::GET | Method::HEAD | Method::OPTIONS);
    // The IdP's browser posts the SAML assertion from its own site; the signature is its proof.
    (!safe
        && request.uri().path() != "/api/auth/saml/acs"
        && !same_origin(request.headers())
        && !cli_authorized(request.headers(), state))
    .then(|| json_error(StatusCode::FORBIDDEN, "Origin not allowed"))
}

/// [`cross_site_write`] for the routes no auth gate covers (login, setup, password reset).
pub async fn refuse_cross_site(
    State(state): State<AuthState>,
    request: Request<Body>,
    next: Next,
) -> Response {
    match cross_site_write(&state, &request) {
        Some(refusal) => refusal,
        None => next.run(request).await,
    }
}

/// One of the five tries of a login bucket, held while a credential is verified. Taking it is
/// atomic, so parallel requests cannot all pass the lock check before any failure is counted.
pub struct LoginSlot(String);

impl Drop for LoginSlot {
    fn drop(&mut self) {
        let mut attempts = LOGIN_ATTEMPTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = attempts.get_mut(&self.0) {
            entry.pending = entry.pending.saturating_sub(1);
            if entry.pending == 0 && entry.failures == 0 && entry.lock_level == 0 {
                attempts.remove(&self.0);
            }
        }
    }
}

/// `Err` carries the seconds to wait: the bucket is locked, or its remaining tries are all taken.
pub fn reserve_login(ip: &str) -> Result<LoginSlot, u64> {
    let now = SystemTime::now();
    if let Some(retry) = login_locked(ip, now) {
        return Err(retry);
    }
    let mut attempts = LOGIN_ATTEMPTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let entry = login_bucket(&mut attempts, ip, now);
    // A failure may have locked the bucket since the check above.
    if entry.lock_until > now || entry.failures.saturating_add(entry.pending) >= 5 {
        return Err(1);
    }
    entry.pending += 1;
    Ok(LoginSlot(ip.to_owned()))
}

fn login_bucket<'a>(
    attempts: &'a mut HashMap<String, LoginAttempt>,
    ip: &str,
    now: SystemTime,
) -> &'a mut LoginAttempt {
    if !attempts.contains_key(ip)
        && attempts.len() >= MAX_LOGIN_BUCKETS
        && let Some(oldest) = attempts
            .iter()
            .min_by_key(|(_, entry)| entry.last_fail)
            .map(|(ip, _)| ip.clone())
    {
        attempts.remove(&oldest);
    }
    attempts.entry(ip.to_owned()).or_insert(LoginAttempt {
        failures: 0,
        lock_until: UNIX_EPOCH,
        lock_level: 0,
        last_fail: now,
        pending: 0,
    })
}

fn setting_text<'a>(settings: &'a serde_json::Map<String, Value>, key: &str) -> &'a str {
    settings.get(key).and_then(Value::as_str).unwrap_or_default().trim()
}

/// Issuer, client id and client secret must all be present.
pub fn oidc_configured(settings: &serde_json::Map<String, Value>) -> bool {
    !setting_text(settings, "oidcIssuerUrl").trim_end_matches('/').is_empty()
        && !setting_text(settings, "oidcClientId").is_empty()
        && !setting_text(settings, "oidcClientSecret").is_empty()
}

/// Entry point and IdP certificate must both be present.
pub fn saml_configured(settings: &serde_json::Map<String, Value>) -> bool {
    !setting_text(settings, "samlEntryPoint").is_empty() && !setting_text(settings, "samlCert").is_empty()
}

/// The SSO-only gate: with an SSO auth mode, its IdP configured and a login by someone on the
/// allowed list, password login is refused.
pub fn sso_password_disabled(settings: &serde_json::Map<String, Value>) -> Option<&'static str> {
    let mode = settings.get("authMode").and_then(Value::as_str).unwrap_or_default();
    if !matches!(mode, "sso" | "saml" | "oidc") {
        return None;
    }
    if !sso::sso_login_proven(settings) {
        return None;
    }
    let sso_type = setting_text(settings, "ssoType").to_ascii_lowercase();
    let saml = sso_type == "saml" || (sso_type.is_empty() && mode == "saml");
    if saml {
        saml_configured(settings).then_some("Password login is disabled. Use SAML SSO sign in.")
    } else {
        oidc_configured(settings).then_some("Password login is disabled. Use OIDC sign in.")
    }
}

/// Whether the only password is the public `123456`, which proves nothing from another machine.
pub fn default_password_in_use(state: &AuthState, settings: &serde_json::Map<String, Value>) -> bool {
    state.initial_password.is_none() && setting_text(settings, "password").is_empty()
}

/// The owner's password as proof outside a login (the `x-9r-password` header), under login's
/// rules and on login's failure counters. A second factor cannot be given here, so with TOTP on
/// only a session or the CLI token will do.
pub async fn password_proof(
    state: &AuthState,
    peer: Option<SocketAddr>,
    headers: &HeaderMap,
    password: &str,
) -> Result<(), Response> {
    let refused = |status, message: &str| Err(json_error(status, message));
    if password.is_empty() {
        return refused(StatusCode::UNAUTHORIZED, "Invalid password");
    }
    let settings = current_settings(state).await;
    let host = headers.get(header::HOST).and_then(|value| value.to_str().ok()).unwrap_or_default();
    if tunnel_login_blocked(host, &settings) {
        return refused(StatusCode::FORBIDDEN, "Dashboard access via tunnel is disabled");
    }
    if let Some(message) = sso_password_disabled(&settings) {
        return refused(StatusCode::FORBIDDEN, message);
    }
    let remote_addr = peer.map(|peer| peer.to_string()).unwrap_or_default();
    let ip = clientip::login_client_ip_for(&remote_addr, headers);
    let locked = |retry: u64| {
        json_error(
            StatusCode::TOO_MANY_REQUESTS,
            &format!("Too many failed attempts. Try again in {retry}s."),
        )
    };
    let _slot = reserve_login(&ip).map_err(locked)?;
    let failed = |status, message: &str| {
        record_login_failure(&ip, SystemTime::now());
        match login_locked(&ip, SystemTime::now()) {
            Some(retry) => Err(locked(retry)),
            None => refused(status, message),
        }
    };
    if !verify_password(state, password).await.unwrap_or(false) {
        return failed(StatusCode::UNAUTHORIZED, "Invalid password");
    }
    if default_password_in_use(state, &settings) && !is_local_caller(peer, headers) {
        return refused(StatusCode::FORBIDDEN, "Default password must be changed before remote access.");
    }
    if totp_config(state).await.enabled {
        return failed(StatusCode::UNAUTHORIZED, "Two-factor authentication is on. Sign in first.");
    }
    record_login_success(&ip);
    Ok(())
}

pub fn login_locked(ip: &str, now: SystemTime) -> Option<u64> {
    let mut attempts = LOGIN_ATTEMPTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let entry = attempts.get(ip)?;
    if entry.last_fail + Duration::from_secs(3600) < now && entry.lock_until <= now {
        attempts.remove(ip);
        return None;
    }
    entry.lock_until.duration_since(now).ok().map(|remaining| {
        remaining
            .as_secs()
            .saturating_add(u64::from(remaining.subsec_nanos() > 0))
    })
}

pub fn record_login_failure(ip: &str, now: SystemTime) -> u8 {
    let mut attempts = LOGIN_ATTEMPTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let entry = login_bucket(&mut attempts, ip, now);
    entry.failures = entry.failures.saturating_add(1);
    entry.last_fail = now;
    if entry.failures >= 5 {
        entry.lock_until = now + LOGIN_LOCK_STEPS[entry.lock_level.min(LOGIN_LOCK_STEPS.len() - 1)];
        entry.lock_level += 1;
        entry.failures = 0;
    }
    5 - entry.failures
}

pub fn list_login_lockouts(now: SystemTime) -> Vec<LoginLockout> {
    let mut attempts = LOGIN_ATTEMPTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut lockouts = Vec::new();
    let mut precise = std::collections::HashMap::new();
    attempts.retain(|ip, entry| {
        if entry.lock_until <= now {
            return entry.last_fail + Duration::from_secs(3600) >= now;
        }
        precise.insert(ip.clone(), entry.lock_until);
        lockouts.push(LoginLockout {
            ip: ip.clone(),
            fails: entry.failures,
            lock_level: entry.lock_level,
            lock_until: entry
                .lock_until
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
            last_fail_at: entry
                .last_fail
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
        });
        true
    });
    // Sorted on the full-precision instant: the exposed seconds tie for locks set moments apart.
    lockouts.sort_by_key(|entry| std::cmp::Reverse(precise.get(&entry.ip).copied()));
    lockouts.truncate(100);
    lockouts
}

pub fn record_login_success(ip: &str) {
    let mut attempts = LOGIN_ATTEMPTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(entry) = attempts.get_mut(ip) else {
        return;
    };
    // Attempts still being verified keep their reservations.
    if entry.pending == 0 {
        attempts.remove(ip);
    } else {
        (entry.failures, entry.lock_level, entry.lock_until) = (0, 0, UNIX_EPOCH);
    }
}

pub fn clear_login_lockout(ip: &str) {
    LOGIN_ATTEMPTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(ip);
}

pub fn login_client_ip(request: &Request<Body>) -> String {
    clientip::login_client_ip_for(&middleware::remote_addr(request), request.headers())
}

#[derive(Debug, Deserialize)]
pub struct LoginRequest {
    pub password: String,
    /// `signin` (default), `client` or `signup`.
    #[serde(default)]
    pub mode: String,
    /// A client's login email; optional.
    #[serde(default)]
    pub email: String,
    #[serde(rename = "masterPassword", default)]
    pub master_password: String,
    #[serde(rename = "clientEmail", default)]
    pub client_email: String,
    #[serde(rename = "keyName", default)]
    pub key_name: String,
    #[serde(rename = "newPassword", default)]
    pub new_password: String,
    #[serde(rename = "totpCode", default)]
    pub totp_code: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TotpConfig {
    pub enabled: bool,
    pub secret: String,
    pub pending_secret: String,
    pub backup_hashes: Vec<String>,
    #[serde(default)]
    pub pending_backup_hashes: Vec<String>,
}

pub async fn totp_config(state: &AuthState) -> TotpConfig {
    let repo = state.repo.clone();
    task::spawn_blocking(move || {
        repo.get_kv("totp", "config")
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    })
    .await
    .unwrap_or_default()
}

async fn save_totp_config(state: &AuthState, config: TotpConfig) -> Result<(), String> {
    let value = serde_json::to_string(&config).map_err(|e| e.to_string())?;
    let repo = state.repo.clone();
    task::spawn_blocking(move || {
        repo.set_kv("totp", "config", &value)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

fn decode_base32(value: &str) -> Option<Vec<u8>> {
    let mut bits = 0_u32;
    let mut count = 0;
    let mut out = Vec::new();
    for byte in value.bytes().filter(|byte| *byte != b'=') {
        let upper = byte.to_ascii_uppercase();
        let digit = match upper {
            b'A'..=b'Z' => upper - b'A',
            b'2'..=b'7' => upper - b'2' + 26,
            _ => return None,
        };
        bits = (bits << 5) | u32::from(digit);
        count += 5;
        if count >= 8 {
            count -= 8;
            out.push((bits >> count) as u8);
        }
    }
    Some(out)
}

fn totp_code(secret: &str, timestamp: u64) -> Option<String> {
    let key = decode_base32(secret)?;
    let counter = timestamp / 30;
    let mut mac = Hmac::<Sha1>::new_from_slice(&key).ok()?;
    mac.update(&counter.to_be_bytes());
    let digest = mac.finalize().into_bytes();
    let offset = (digest[19] & 0x0f) as usize;
    let code = (u32::from(digest[offset] & 0x7f) << 24)
        | (u32::from(digest[offset + 1]) << 16)
        | (u32::from(digest[offset + 2]) << 8)
        | u32::from(digest[offset + 3]);
    Some(format!("{:06}", code % 1_000_000))
}

pub async fn verify_totp_login(state: &AuthState, code: &str) -> bool {
    let mut config = totp_config(state).await;
    if !config.enabled || config.secret.is_empty() || code.trim().is_empty() {
        return false;
    }
    if code.contains('-') {
        let normalized = code
            .trim()
            .chars()
            .filter(|character| *character != '-')
            .collect::<String>()
            .to_ascii_uppercase();
        if normalized.len() != 8
            || !normalized
                .bytes()
                .all(|byte| b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789".contains(&byte))
        {
            return false;
        }
        let hash = backup_code_hash(&normalized);
        if let Some(index) = config
            .backup_hashes
            .iter()
            .position(|stored| stored == &hash)
        {
            config.backup_hashes.remove(index);
            return save_totp_config(state, config).await.is_ok();
        }
        return false;
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |value| value.as_secs() as i64);
    let code = code.trim();
    if code.len() != 6 || !code.bytes().all(|byte| byte.is_ascii_digit()) {
        return false;
    }
    [-30_i64, 0, 30]
        .into_iter()
        .filter_map(|skew| {
            u64::try_from(now + skew)
                .ok()
                .and_then(|value| totp_code(&config.secret, value))
        })
        .any(|expected| expected == code)
}

#[derive(Deserialize)]
pub struct TotpAction {
    pub action: String,
    #[serde(default)]
    pub code: String,
}

pub fn totp_code_at(secret: &str, timestamp: u64) -> Option<String> {
    totp_code(secret, timestamp)
}

pub fn totp_code_for_test(secret: &str, timestamp: u64) -> Option<String> {
    totp_code(secret, timestamp)
}

pub fn verify_totp(secret: &str, code: &str, timestamp: u64) -> bool {
    let normalized = code.split_whitespace().collect::<String>();
    let Some(code) = Some(normalized.as_str())
        .filter(|value| value.len() == 6 && value.bytes().all(|byte| byte.is_ascii_digit()))
    else {
        return false;
    };
    let Some(secret_bytes) = decode_base32(secret.trim()) else {
        return false;
    };
    let secret = URL_SAFE_NO_PAD.encode(secret_bytes);
    [-30_i64, 0, 30]
        .into_iter()
        .filter_map(|skew| {
            u64::try_from(timestamp as i64 + skew)
                .ok()
                .and_then(|time| totp_code_from_bytes(&secret, time))
        })
        .any(|expected| expected == code)
}

fn totp_code_from_bytes(secret: &str, timestamp: u64) -> Option<String> {
    let bytes = URL_SAFE_NO_PAD.decode(secret).ok()?;
    let counter = timestamp / 30;
    let mut mac = Hmac::<Sha1>::new_from_slice(&bytes).ok()?;
    mac.update(&counter.to_be_bytes());
    let digest = mac.finalize().into_bytes();
    let offset = (digest[19] & 15) as usize;
    let code = (u32::from(digest[offset] & 127) << 24)
        | (u32::from(digest[offset + 1]) << 16)
        | (u32::from(digest[offset + 2]) << 8)
        | u32::from(digest[offset + 3]);
    Some(format!("{:06}", code % 1_000_000))
}

/// The name an authenticator app shows for a new enrolment.
const TOTP_ISSUER: &str = "Busbar";
const BACKUP_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

/// A fresh 20-byte RFC 4648 base32 secret (32 characters).
pub fn generate_totp_secret() -> Option<String> {
    let mut bytes = [0_u8; 20];
    rand::rngs::OsRng.try_fill_bytes(&mut bytes).ok()?;
    let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let mut secret = String::with_capacity(32);
    let (mut bits, mut count) = (0_u32, 0);
    for byte in bytes {
        bits = (bits << 8) | u32::from(byte);
        count += 8;
        while count >= 5 {
            count -= 5;
            secret.push(alphabet[((bits >> count) & 31) as usize] as char);
        }
    }
    if count > 0 {
        secret.push(alphabet[((bits << (5 - count)) & 31) as usize] as char);
    }
    Some(secret)
}

/// `count` single-use codes shaped `XXXX-XXXX`; the alphabet has 32 characters so `byte % 32`
/// is unbiased.
pub fn generate_backup_codes(count: usize) -> Option<Vec<String>> {
    (0..count)
        .map(|_| {
            let mut random = [0_u8; 8];
            rand::rngs::OsRng.try_fill_bytes(&mut random).ok()?;
            let mut code = String::with_capacity(9);
            for (index, byte) in random.into_iter().enumerate() {
                if index == 4 {
                    code.push('-');
                }
                code.push(BACKUP_ALPHABET[usize::from(byte) % BACKUP_ALPHABET.len()] as char);
            }
            Some(code)
        })
        .collect()
}

/// How a backup code is stored: whitespace and dashes stripped, uppercased, SHA-256 hex.
pub fn backup_code_hash(code: &str) -> String {
    let clean: String = code
        .trim()
        .to_uppercase()
        .chars()
        .filter(|ch| !matches!(ch, ' ' | '\t' | '-'))
        .collect();
    hex::encode(Sha256::digest(clean.as_bytes()))
}

/// The `otpauth://` URI an authenticator app scans (SHA1, 6 digits, 30 s). An empty account
/// defaults to the issuer.
pub fn otpauth_url(secret: &str, account: &str) -> String {
    let issuer = TOTP_ISSUER;
    let account = if account.is_empty() {
        issuer
    } else {
        account
    };
    let path = |value: &str| urlencoding_path(value);
    format!(
        "otpauth://totp/{}:{}?secret={secret}&issuer={}&algorithm=SHA1&digits=6&period=30",
        path(issuer),
        path(account),
        url::form_urlencoded::byte_serialize(issuer.as_bytes()).collect::<String>()
    )
}

fn urlencoding_path(value: &str) -> String {
    use std::fmt::Write as _;
    value.bytes().fold(String::new(), |mut out, byte| {
        if byte.is_ascii_alphanumeric() || b"-._~!$&'()*+,;=:@".contains(&byte) {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
        out
    })
}

pub async fn handle_totp(state: AuthState, action: TotpAction) -> Response {
    match action.action.as_str() {
        "setup" => {
            if totp_config(&state).await.enabled {
                return (
                    StatusCode::BAD_REQUEST,
                    [(header::CACHE_CONTROL, "no-store")],
                    Json(json!({"error":"TOTP is already enabled"})),
                )
                    .into_response();
            }
            let Some(secret) = generate_totp_secret() else {
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            };
            let Some(backup_codes) = generate_backup_codes(10) else {
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            };
            let mut cfg = totp_config(&state).await;
            cfg.pending_secret = secret.clone();
            cfg.pending_backup_hashes = backup_codes
                .iter()
                .map(|code| backup_code_hash(code))
                .collect();
            if save_totp_config(&state, cfg).await.is_err() {
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }
            (StatusCode::OK,[(header::CACHE_CONTROL,"no-store")],Json(json!({"secret":secret,"otpauthUrl":otpauth_url(&secret, ""),"backupCodes":backup_codes}))).into_response()
        }
        "enable" => {
            let mut cfg = totp_config(&state).await;
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |value| value.as_secs() as i64);
            let valid = !cfg.pending_secret.is_empty()
                && [-30_i64, 0, 30]
                .into_iter()
                .filter_map(|skew| {
                    u64::try_from(now + skew)
                        .ok()
                        .and_then(|value| totp_code(&cfg.pending_secret, value))
                })
                .any(|expected| expected == action.code);
            if !valid {
                return (
                    StatusCode::UNAUTHORIZED,
                    [(header::CACHE_CONTROL, "no-store")],
                    Json(json!({"error":"Invalid authenticator code"})),
                )
                    .into_response();
            }
            cfg.secret = cfg.pending_secret.clone();
            cfg.pending_secret.clear();
            cfg.backup_hashes = std::mem::take(&mut cfg.pending_backup_hashes);
            cfg.enabled = true;
            if save_totp_config(&state, cfg).await.is_err() {
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }
            (
                StatusCode::OK,
                [(header::CACHE_CONTROL, "no-store")],
                Json(json!({"enabled":true})),
            )
                .into_response()
        }
        "disable" => {
            if !verify_totp_login(&state, &action.code).await {
                return (
                    StatusCode::UNAUTHORIZED,
                    [(header::CACHE_CONTROL, "no-store")],
                    Json(json!({"error":"Invalid authenticator or backup code"})),
                )
                    .into_response();
            }
            let mut cfg = totp_config(&state).await;
            cfg.enabled = false;
            cfg.secret.clear();
            cfg.pending_secret.clear();
            cfg.backup_hashes.clear();
            if save_totp_config(&state, cfg).await.is_err() {
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }
            (
                StatusCode::OK,
                [(header::CACHE_CONTROL, "no-store")],
                Json(json!({"enabled":false})),
            )
                .into_response()
        }
        _ => (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"Unknown action"})),
        )
            .into_response(),
    }
}

pub async fn verify_password(state: &AuthState, password: &str) -> Result<bool, String> {
    if password.is_empty() {
        return Ok(false);
    }
    let repo = state.repo.clone();
    let stored = task::spawn_blocking(move || {
        repo.get_settings_raw().map(|s| {
            s.get("password")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        })
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())?;
    if !stored.is_empty() {
        return Ok(bcrypt::verify(password, &stored).unwrap_or(false));
    }
    use subtle::ConstantTimeEq;
    let initial = state.initial_password.as_deref().unwrap_or("123456");
    Ok(password.len() == initial.len() && password.as_bytes().ct_eq(initial.as_bytes()).into())
}

pub async fn current_settings(state: &AuthState) -> serde_json::Map<String, Value> {
    let repo = state.repo.clone();
    task::spawn_blocking(move || repo.get_settings_raw().unwrap_or_default())
        .await
        .unwrap_or_default()
}

pub async fn write_password(state: &AuthState, password: String) -> Result<(), String> {
    write_password_with(state, password, serde_json::Map::new()).await
}

/// [`write_password`] plus further settings, stored in the same write: either all land or none do.
pub async fn write_password_with(
    state: &AuthState,
    password: String,
    extra: serde_json::Map<String, Value>,
) -> Result<(), String> {
    let hash = task::spawn_blocking(move || {
        bcrypt::hash(password, bcrypt::DEFAULT_COST).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())??;
    let repo = state.repo.clone();
    task::spawn_blocking(move || {
        let mut settings = repo.get_settings_raw()?;
        let version = settings
            .get("tokenVersion")
            .and_then(Value::as_i64)
            .unwrap_or(0)
            + 1;
        settings.extend(extra);
        settings.insert("password".into(), Value::String(hash));
        settings.insert("tokenVersion".into(), Value::from(version));
        repo.update_settings_raw(&settings)
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())
}

pub fn extract_claims_for_cookie(cookie: &str, secret: &str) -> Option<SessionClaims> {
    let token = cookie
        .split(';')
        .find_map(|piece| piece.trim().strip_prefix("auth_token="))?;
    verify_session(token, secret, SystemTime::now())
}

#[cfg(test)]
#[path = "go_tests_auth.rs"]
mod go_tests_auth;
#[cfg(test)]
#[path = "go_tests_middleware.rs"]
mod go_tests_middleware;
#[cfg(test)]
mod tests {
    // go: internal/auth/totp_test.go::TestTotpCodeRfc6238Vectors
    #[test]
    fn totp_code_matches_rfc6238_sha1_six_digit_vector() {
        let secret = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
        assert_eq!(super::totp_code_at(secret, 59).as_deref(), Some("287082"));
    }
    use super::*;
    #[test]
    fn signs_and_verifies_hs256_session_and_rejects_expiry_or_tampering() {
        let now = UNIX_EPOCH + Duration::from_secs(1_000);
        let token = sign_session("secret", now, TOKEN_TTL, 0, "").expect("sign");
        assert!(verify_session(&token, "secret", now).is_some());
        assert!(verify_session(&token, "wrong", now).is_none());
        assert!(
            verify_session(&token, "secret", now + TOKEN_TTL + Duration::from_secs(1)).is_none()
        );
        assert!(verify_session(&format!("{token}x"), "secret", now).is_none());
    }

    /// Busbar signs its cookies with the same `jwt-secret` file.
    #[test]
    fn a_busbar_client_cookie_is_no_owner_session() {
        let now = SystemTime::now();
        let exp = now.duration_since(UNIX_EPOCH).unwrap().as_secs() + 60;
        let accepted = |role: Value| {
            let mut claims = json!({"authenticated": true, "exp": exp, "apiKeyId": "k", "clientEmail": "a@b.c"});
            if !role.is_null() {
                claims["role"] = role;
            }
            let part = |value: &Value| URL_SAFE_NO_PAD.encode(value.to_string());
            let input = format!("{}.{}", part(&json!({"alg": "HS256"})), part(&claims));
            let mut mac = HmacSha256::new_from_slice(b"secret").unwrap();
            mac.update(input.as_bytes());
            let token = format!("{input}.{}", URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes()));
            verify_session(&token, "secret", now).is_some()
        };
        assert!(accepted(Value::Null) && accepted(json!("master")));
        for role in [json!("client"), json!("Client"), json!("viewer"), json!(["client"])] {
            assert!(!accepted(role.clone()), "{role}");
        }
    }
    #[test]
    fn cli_token_derivation_matches_upstream_salt() {
        assert_eq!(derive_cli_token("machine", "secret").len(), 16);
        assert!(valid_cli_token(
            &derive_cli_token("machine", "secret"),
            &derive_cli_token("machine", "secret")
        ));
    }
}
