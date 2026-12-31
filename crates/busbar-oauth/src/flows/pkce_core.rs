//! Authorization-code + PKCE core shared by the dashboard handlers and the loopback proxies
//! (Go `pkce.go`, `chatgpt.go`, `codex_account.go`, `naming.go`).

use busbar_auth::client_routes::{ClientSession, Principal};
use super::redirect::{
    CHATGPT_REDIRECT_URI, CODEX_REDIRECT_URI, callback_redirect_uri, exchange_redirect_uri,
};
use axum::{
    Json,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use busbar_api::ApiState;
use rand::RngCore;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, time::Duration};

pub(crate) const CHATGPT_ISSUER: &str = "https://auth.openai.com";
pub(crate) const CHATGPT_PLACEHOLDER_ID: &str = "dynamic_agent_client";
pub(crate) const CHATGPT_PLAN_SCOPE: &str = "chatgpt.tokens.use.direct";
const CHATGPT_ISSUED_ID_PREFIX: &str = "oaiapp_";
const CHATGPT_AGENT_NAME_HINT: &str = "ChatGPT";
pub(crate) const CODEX_AUTH_CLAIM_KEY: &str = "https://api.openai.com/auth";
pub(crate) const CODEX_PROXY_PORT: u16 = 1455;
pub(crate) const CHATGPT_PROXY_PORT: u16 = 1456;
/// Bounds the failure body kept for an error message: a provider answers a small JSON error, a
/// megabyte body is a proxy or CDN page.
const TOKEN_ERROR_BODY_CAP: usize = 8 << 10;

/// One standard OAuth2 authorization_code + PKCE provider.
#[derive(Clone, Default)]
pub(crate) struct PkceConfig {
    pub client_id: String,
    pub authorize_url: String,
    pub token_url: String,
    pub scope: String,
    pub extra_auth: Vec<(&'static str, &'static str)>,
    pub exchange_json: bool,
    pub include_state: bool,
    pub user_info_path: &'static str,
    pub discover_issuer: &'static str,
    /// Pins the callback for providers whose public client registered a single loopback URI.
    pub fixed_redirect_uri: Option<&'static str>,
    pub conn_prefix: &'static str,
    pub display: &'static str,
    pub email_from_id_token: bool,
    /// SIWC: authorize with the issued client id an earlier sign-in stored.
    pub dynamic_client: bool,
    /// Authorize params that only apply to a fresh dynamic registration.
    pub hint_auth: Vec<(&'static str, &'static str)>,
    pub send_nonce: bool,
    pub exchange_resource: &'static str,
}

pub(crate) fn pkce_lookup(provider: &str) -> Option<PkceConfig> {
    Some(match provider {
        "claude" => PkceConfig {
            client_id: "9d1c250a-e61b-44d9-88ed-5944d1962f5e".into(),
            authorize_url: "https://claude.ai/oauth/authorize".into(),
            token_url: "https://api.anthropic.com/v1/oauth/token".into(),
            scope: "org:create_api_key user:profile user:inference".into(),
            extra_auth: vec![("code", "true")],
            exchange_json: true,
            include_state: true,
            conn_prefix: "claude-",
            display: "Claude",
            ..PkceConfig::default()
        },
        "codex" => PkceConfig {
            client_id: "app_EMoamEEZ73f0CkXaXp7hrann".into(),
            authorize_url: "https://auth.openai.com/oauth/authorize".into(),
            token_url: "https://auth.openai.com/oauth/token".into(),
            scope: "openid profile email offline_access".into(),
            extra_auth: vec![
                ("id_token_add_organizations", "true"),
                ("codex_cli_simplified_flow", "true"),
                ("originator", "codex_cli_rs"),
            ],
            conn_prefix: "cx-",
            display: "Codex",
            email_from_id_token: true,
            fixed_redirect_uri: Some(CODEX_REDIRECT_URI),
            ..PkceConfig::default()
        },
        "xai" => PkceConfig {
            client_id: "b1a00492-073a-47ea-816f-4c329264a828".into(),
            authorize_url: "https://auth.x.ai/oauth2/authorize".into(),
            token_url: "https://auth.x.ai/oauth2/token".into(),
            scope: "openid profile email offline_access grok-cli:access api:access".into(),
            extra_auth: vec![("plan", "generic"), ("referrer", "cli-proxy-api")],
            discover_issuer: "https://auth.x.ai",
            conn_prefix: "xai-",
            display: "xAI",
            email_from_id_token: true,
            ..PkceConfig::default()
        },
        "agentastic" => PkceConfig {
            authorize_url: busbar_providers::agentastic::AUTHORIZE_URL.into(),
            token_url: busbar_providers::agentastic::TOKEN_URL.into(),
            conn_prefix: "ast-",
            display: "Agentastic",
            ..PkceConfig::default()
        },
        "gitlab" => PkceConfig {
            authorize_url: "https://gitlab.com/oauth/authorize".into(),
            token_url: "https://gitlab.com/oauth/token".into(),
            scope: "api read_user".into(),
            user_info_path: "/api/v4/user",
            conn_prefix: "gl-",
            display: "GitLab",
            ..PkceConfig::default()
        },
        "chatgpt" => PkceConfig {
            client_id: CHATGPT_PLACEHOLDER_ID.into(),
            authorize_url: format!("{CHATGPT_ISSUER}/api/accounts/authorize"),
            token_url: format!("{CHATGPT_ISSUER}/api/accounts/oauth/token"),
            scope: format!(
                "openid profile email offline_access resource.invoke {CHATGPT_PLAN_SCOPE}"
            ),
            hint_auth: vec![("agent_name_hint", CHATGPT_AGENT_NAME_HINT)],
            send_nonce: true,
            exchange_resource: "https://api.openai.com/v1",
            dynamic_client: true,
            conn_prefix: "cgt-",
            display: "ChatGPT (plan)",
            fixed_redirect_uri: Some(CHATGPT_REDIRECT_URI),
            ..PkceConfig::default()
        },
        _ => return None,
    })
}

/// Authorize-step redirect: a provider with a fixed loopback URI (Codex, ChatGPT) always wins
/// over the dashboard-derived value, or auth.openai.com answers `invalid_authorize_request`.
pub(crate) fn callback_redirect_uri_for(
    cfg: Option<&PkceConfig>,
    redirect_param: Option<&str>,
    headers: &HeaderMap,
) -> String {
    match cfg.and_then(|cfg| cfg.fixed_redirect_uri) {
        Some(fixed) => fixed.to_owned(),
        None => callback_redirect_uri(redirect_param, headers),
    }
}

/// Exchange-step twin of [`callback_redirect_uri_for`]; both legs must send the same value.
pub(crate) fn exchange_redirect_uri_for(
    cfg: Option<&PkceConfig>,
    headers: &HeaderMap,
    camel: &str,
    snake: &str,
) -> String {
    match cfg.and_then(|cfg| cfg.fixed_redirect_uri) {
        Some(fixed) => fixed.to_owned(),
        None => exchange_redirect_uri(headers, camel, snake),
    }
}

// ---------- small helpers ----------

pub(crate) fn random_string(n: usize) -> String {
    const LETTERS: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let mut bytes = vec![0u8; n];
    rand::rng().fill_bytes(&mut bytes);
    bytes
        .iter()
        .map(|byte| char::from(LETTERS[usize::from(*byte) % LETTERS.len()]))
        .collect()
}

pub(crate) fn random_b64(n: usize) -> String {
    let mut bytes = vec![0u8; n];
    rand::rng().fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

/// PKCE code verifier: 48 random bytes, unreserved characters only.
pub(crate) fn pkce_verifier() -> String {
    random_b64(48)
}

pub(crate) fn sha256_base64(input: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(input.as_bytes()))
}

pub(crate) fn sha256_hex(input: &str) -> String {
    hex::encode(Sha256::digest(input.as_bytes()))
}

pub(crate) fn short_hash(input: &str) -> String {
    sha256_hex(input)[..12].to_owned()
}

/// Email, else an explicit name, else the provider default.
pub(crate) fn connection_display_name(
    provider: &str,
    name: &str,
    email: &str,
    fallback: &str,
) -> String {
    if !email.is_empty() {
        email.to_owned()
    } else if !name.trim().is_empty() {
        name.to_owned()
    } else if !fallback.is_empty() {
        fallback.to_owned()
    } else {
        provider.to_owned()
    }
}

fn string_claim<'a>(claims: Option<&'a Map<String, Value>>, key: &str) -> &'a str {
    claims
        .and_then(|claims| claims.get(key))
        .and_then(Value::as_str)
        .unwrap_or_default()
}

/// Base64url-decode a JWT payload, tolerating padding. Signature checks are the token
/// endpoint's job; these claims are routing metadata only.
pub(crate) fn decode_jwt_claims(token: &str) -> Option<Map<String, Value>> {
    let payload = token.split('.').nth(1).filter(|part| !part.is_empty())?;
    let raw = URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')).ok()?;
    serde_json::from_slice::<Map<String, Value>>(&raw).ok()
}

/// First email-shaped identity claim of a JWT (Go `extractEmailFromJWT`).
pub(crate) fn extract_email_from_jwt(token: &str) -> String {
    let Some(claims) = decode_jwt_claims(token) else {
        return String::new();
    };
    ["email", "unique_name", "preferred_username", "sub"]
        .iter()
        .filter_map(|key| claims.get(*key)?.as_str())
        .find(|value| value.contains('@'))
        .unwrap_or_default()
        .to_owned()
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct CodexAccountClaims {
    pub email: String,
    pub account_id: String,
    pub plan_type: String,
}

/// Email, ChatGPT account id and plan from the Codex id_token. The namespaced block wins; the
/// root-level claims are the legacy fallback.
pub(crate) fn codex_account_info(id_token: &str) -> CodexAccountClaims {
    let Some(payload) = decode_jwt_claims(id_token) else {
        return CodexAccountClaims::default();
    };
    let auth = payload.get(CODEX_AUTH_CLAIM_KEY).and_then(Value::as_object);
    let first = |a: &str, b: &str| {
        let value = string_claim(auth, a);
        if value.is_empty() {
            string_claim(Some(&payload), b)
        } else {
            value
        }
    };
    CodexAccountClaims {
        email: string_claim(Some(&payload), "email").to_owned(),
        account_id: first("chatgpt_account_id", "account_id").to_owned(),
        plan_type: first("chatgpt_plan_type", "plan_type").to_owned(),
    }
}

// ---------- ChatGPT (SIWC) ----------

/// The value when it is an OpenAI-issued SIWC client id, else empty. An unvalidated id must never
/// reach the token endpoint: the exchange would burn the one-time code.
pub(crate) fn chatgpt_issued_client_id(value: &str) -> String {
    let value = value.trim();
    match value.strip_prefix(CHATGPT_ISSUED_ID_PREFIX) {
        Some(rest)
            if !rest.is_empty()
                && rest
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')) =>
        {
            value.to_owned()
        }
        _ => String::new(),
    }
}

pub(crate) fn encode_query(params: &BTreeMap<&str, String>) -> String {
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    for (key, value) in params {
        serializer.append_pair(key, value);
    }
    serializer.finish()
}

/// SIWC authorize URL. The `agent_name_hint` only applies to a fresh registration.
// Parameters mirror the SIWC authorization request's independent wire fields.
#[allow(clippy::too_many_arguments, reason = "authorization URL fields map one-to-one to the provider protocol")]
pub(crate) fn chatgpt_authorize_url(
    authorize_url: &str,
    issued_client_id: &str,
    redirect_uri: &str,
    state: &str,
    challenge: &str,
    nonce: &str,
    scope: &str,
    resource: &str,
) -> String {
    let mut client_id = chatgpt_issued_client_id(issued_client_id);
    if client_id.is_empty() {
        client_id = CHATGPT_PLACEHOLDER_ID.to_owned();
    }
    let mut params = BTreeMap::from([
        ("client_id", client_id.clone()),
        ("response_type", "code".to_owned()),
        ("redirect_uri", redirect_uri.to_owned()),
        ("scope", scope.to_owned()),
        ("resource", resource.to_owned()),
        ("state", state.to_owned()),
        ("nonce", nonce.to_owned()),
        ("code_challenge_method", "S256".to_owned()),
        ("code_challenge", challenge.to_owned()),
    ]);
    if client_id == CHATGPT_PLACEHOLDER_ID {
        params.insert("agent_name_hint", CHATGPT_AGENT_NAME_HINT.to_owned());
    }
    format!("{authorize_url}?{}", encode_query(&params))
}

/// Issued client id an existing chatgpt connection stored, so a fresh sign-in reuses this
/// host's registration instead of registering another.
pub(crate) fn retained_chatgpt_client_id(state: &ApiState) -> String {
    let Ok(connections) = state.repo.get_provider_connections("chatgpt", false) else {
        return String::new();
    };
    connections
        .iter()
        .filter_map(|connection| serde_json::from_str::<Value>(&connection.data).ok())
        .map(|data| {
            chatgpt_issued_client_id(
                data.pointer("/providerSpecificData/clientId")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
            )
        })
        .find(|id| !id.is_empty())
        .unwrap_or_default()
}

/// Nonce binding the returned id_token to this attempt.
pub(crate) fn chatgpt_nonce() -> String {
    random_b64(24)
}

fn chatgpt_scopes(scope: &str) -> Vec<String> {
    scope.split_whitespace().map(str::to_owned).collect()
}

/// Checks the id_token's issuer, audience, expiry and nonce and returns (subject, email). The
/// signature is deliberately not verified: the token arrives over TLS from the token endpoint.
pub(crate) fn chatgpt_verify_identity(
    id_token: &str,
    client_id: &str,
    nonce: &str,
) -> Result<(String, String), String> {
    let invalid = || "ChatGPT identity validation failed; start sign-in again".to_owned();
    let claims = decode_jwt_claims(id_token)
        .ok_or_else(|| "ChatGPT sign-in returned no identity token".to_owned())?;
    let text = |key: &str| string_claim(Some(&claims), key);
    if !text("iss").is_empty() && text("iss") != CHATGPT_ISSUER {
        return Err(invalid());
    }
    if !text("aud").is_empty() && text("aud") != client_id {
        return Err(invalid());
    }
    let expiry = match claims.get("exp") {
        Some(Value::Number(number)) => number.as_f64().unwrap_or(0.0),
        Some(Value::String(text)) => text.parse().unwrap_or(0.0),
        _ => 0.0,
    };
    if expiry > 0.0 && chrono::Utc::now().timestamp() as f64 > expiry.trunc() {
        return Err("ChatGPT identity token expired; start sign-in again".into());
    }
    if !nonce.is_empty() && text("nonce") != nonce {
        return Err(invalid());
    }
    Ok((text("sub").to_owned(), text("email").to_owned()))
}

// ---------- exchange ----------

#[derive(Default)]
pub(crate) struct PkceExchangeBody {
    pub provider: String,
    pub code: String,
    pub code_verifier: String,
    pub redirect_uri: String,
    pub redirect_uri_snake: String,
    pub state: String,
    pub name: String,
    pub base_url: String,
    pub client_id: String,
    pub client_secret: String,
    pub nonce: String,
}

impl PkceExchangeBody {
    /// Lenient parse like Go (`_ = json.Unmarshal`): bad or missing fields stay empty.
    pub(crate) fn parse(raw: &[u8]) -> Self {
        let value: Value = serde_json::from_slice(raw).unwrap_or(Value::Null);
        let text = |key: &str| {
            value
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        Self {
            provider: text("provider"),
            code: text("code"),
            code_verifier: text("codeVerifier"),
            redirect_uri: text("redirectUri"),
            redirect_uri_snake: text("redirect_uri"),
            state: text("state"),
            name: text("name"),
            base_url: text("baseUrl"),
            client_id: text("clientId"),
            client_secret: text("clientSecret"),
            nonce: text("nonce"),
        }
    }
}

/// Failure of one exchange step plus the HTTP status it surfaces as.
#[derive(Debug)]
pub(crate) struct ExchangeError {
    pub status: StatusCode,
    pub message: String,
    /// OAuth error code of the token endpoint, when the body carries one.
    pub code: String,
}

pub(crate) fn exchange_fail(status: StatusCode, message: impl Into<String>) -> ExchangeError {
    ExchangeError {
        status,
        message: message.into(),
        code: String::new(),
    }
}

impl ExchangeError {
    pub(crate) fn into_response(self) -> Response {
        (self.status, Json(json!({"error": self.message}))).into_response()
    }
}

/// One resolved authorization_code exchange.
#[derive(Clone)]
pub(crate) struct PkceExchange {
    pub cfg: PkceConfig,
    pub provider: String,
    pub code: String,
    pub code_verifier: String,
    pub state: String,
    pub name: String,
    pub redirect_uri: String,
    pub client_id: String,
    pub client_secret: String,
    pub token_url: String,
    /// Self-hosted GitLab base, empty for hosted providers.
    pub base: String,
    /// SIWC attempt nonce the returned id_token must repeat.
    pub nonce: String,
    /// The signed-in client the account is stored for; `None` stores it as the operator's.
    pub client: Option<ClientSession>,
}

impl PkceExchange {
    pub(crate) fn new(cfg: PkceConfig, provider: &str) -> Self {
        Self {
            client_id: cfg.client_id.clone(),
            token_url: cfg.token_url.clone(),
            cfg,
            provider: provider.to_owned(),
            code: String::new(),
            code_verifier: String::new(),
            state: String::new(),
            name: String::new(),
            redirect_uri: String::new(),
            client_secret: String::new(),
            base: String::new(),
            nonce: String::new(),
            client: None,
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct PkceTokens {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_in: i64,
    pub scope: String,
    pub id_token: String,
    /// OpenAI's SIWC gate, stored verbatim.
    pub earliest_refresh_at: Option<Value>,
}

#[derive(Debug)]
pub(crate) struct PkceExchangeResult {
    pub connection_id: String,
    pub name: String,
    pub email: String,
}

struct OidcEndpoints {
    token_url: String,
    authorize_url: String,
}

/// OIDC discovery for xAI; any failure falls back to the static endpoints.
async fn discover_oidc_endpoints(http: &reqwest::Client, issuer: &str) -> Option<OidcEndpoints> {
    let response = http
        .get(format!(
            "{}/.well-known/openid-configuration",
            issuer.trim_end_matches('/')
        ))
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let document: Value = serde_json::from_slice(&response.bytes().await.ok()?).ok()?;
    let field = |key: &str| {
        document
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
    };
    let (authorize_url, token_url) = (field("authorization_endpoint"), field("token_endpoint"));
    if !authorize_url.starts_with("https://") || !token_url.starts_with("https://") {
        return None;
    }
    Some(OidcEndpoints {
        token_url: token_url.to_owned(),
        authorize_url: authorize_url.to_owned(),
    })
}

/// Validates the request and fills in the provider's endpoints. The only network I/O is xAI's
/// OIDC discovery, so a bad request never reaches the token endpoint.
pub(crate) async fn resolve_pkce_exchange(
    http: &reqwest::Client,
    lookup: &(dyn Fn(&str) -> Option<PkceConfig> + Sync),
    body: &PkceExchangeBody,
    headers: &HeaderMap,
) -> Result<PkceExchange, ExchangeError> {
    let Some(cfg) = lookup(&body.provider) else {
        return Err(exchange_fail(
            StatusCode::BAD_REQUEST,
            "unsupported provider (want claude|codex|xai|gitlab)",
        ));
    };
    // Claude appends state after '#'.
    let code = body.code.split('#').next().unwrap_or_default();
    if code.is_empty() {
        return Err(exchange_fail(
            StatusCode::BAD_REQUEST,
            "missing code parameter",
        ));
    }
    if body.code_verifier.is_empty() {
        return Err(exchange_fail(
            StatusCode::BAD_REQUEST,
            "missing codeVerifier parameter",
        ));
    }
    let redirect_uri = exchange_redirect_uri_for(
        Some(&cfg),
        headers,
        &body.redirect_uri,
        &body.redirect_uri_snake,
    );
    let discover_issuer = cfg.discover_issuer;
    let mut exchange = PkceExchange::new(cfg, &body.provider);
    exchange.code = code.to_owned();
    exchange.code_verifier = body.code_verifier.clone();
    exchange.state = body.state.clone();
    exchange.name = body.name.clone();
    exchange.redirect_uri = redirect_uri;
    exchange.client_secret = body.client_secret.clone();
    match body.provider.as_str() {
        "gitlab" => {
            exchange.base = match body.base_url.strip_suffix('/').unwrap_or(&body.base_url) {
                "" => "https://gitlab.com".to_owned(),
                base => base.to_owned(),
            };
            exchange.token_url = format!("{}/oauth/token", exchange.base);
            if !body.client_id.is_empty() {
                exchange.client_id = body.client_id.clone();
            }
        }
        "xai" => {
            if let Some(discovered) = discover_oidc_endpoints(http, discover_issuer).await {
                exchange.token_url = discovered.token_url;
            }
        }
        "chatgpt" => {
            // The exchange must carry the client id OpenAI issued on the callback; the
            // placeholder is not a credential, and the one-time code must not be burned.
            let issued = chatgpt_issued_client_id(&body.client_id);
            if issued.is_empty() {
                return Err(exchange_fail(
                    StatusCode::BAD_REQUEST,
                    "ChatGPT did not return an issued client id; start sign-in again",
                ));
            }
            exchange.client_id = issued;
            exchange.nonce = body.nonce.trim().to_owned();
        }
        _ => {}
    }
    Ok(exchange)
}

fn truncate_for_error_message(message: &str) -> String {
    let joined = message.split_whitespace().collect::<Vec<_>>().join(" ");
    if joined.len() <= 300 {
        return joined;
    }
    let mut end = 300;
    while !joined.is_char_boundary(end) {
        end -= 1;
    }
    joined[..end].to_owned()
}

/// Shapes one failed token response into an actionable message: a provider's JSON error keeps its
/// description, anything else names the endpoint host and says a middlebox answered.
pub(crate) fn pkce_token_error_message(token_url: &str, body: &[u8]) -> String {
    let body = &body[..body.len().min(TOKEN_ERROR_BODY_CAP)];
    if let Ok(Value::Object(wire)) = serde_json::from_slice::<Value>(body) {
        let text = |key: &str| wire.get(key).and_then(Value::as_str).unwrap_or_default();
        let detail = [text("error_description"), text("message")]
            .into_iter()
            .find(|value| !value.is_empty())
            .unwrap_or_default();
        let error = text("error");
        if !detail.is_empty() {
            if !error.is_empty() && error != detail {
                return format!("{} ({error})", truncate_for_error_message(detail));
            }
            return truncate_for_error_message(detail);
        }
        if !error.is_empty() {
            return truncate_for_error_message(error);
        }
    }
    let host = url::Url::parse(token_url)
        .ok()
        .and_then(|url| {
            url.host_str().map(|host| match url.port() {
                Some(port) => format!("{host}:{port}"),
                None => host.to_owned(),
            })
        })
        .unwrap_or_else(|| token_url.to_owned());
    format!(
        "non-JSON body from {host}: a proxy or CDN between this host and the provider failed the request — check this host's egress proxy"
    )
}

/// OAuth error code of a rejected token response (`invalid_grant` is the one the SIWC proxy retries).
fn oauth_error_code(body: &[u8]) -> String {
    let body = &body[..body.len().min(TOKEN_ERROR_BODY_CAP)];
    let Ok(Value::Object(wire)) = serde_json::from_slice::<Value>(body) else {
        return String::new();
    };
    ["error", "error_code"]
        .iter()
        .filter_map(|key| wire.get(*key)?.as_str())
        .find(|value| !value.is_empty())
        .unwrap_or_default()
        .to_owned()
}

impl PkceExchange {
    /// Swaps the authorization code for tokens. Claude uses a JSON body, everyone else a form.
    pub(crate) async fn request_token(
        &self,
        http: &reqwest::Client,
    ) -> Result<PkceTokens, ExchangeError> {
        let request = if self.cfg.exchange_json {
            let mut payload = json!({
                "code": self.code,
                "grant_type": "authorization_code",
                "client_id": self.client_id,
                "redirect_uri": self.redirect_uri,
                "code_verifier": self.code_verifier,
            });
            if self.cfg.include_state {
                payload["state"] = json!(self.state);
            }
            http.post(&self.token_url).json(&payload)
        } else {
            let mut form = vec![
                ("grant_type", "authorization_code"),
                ("client_id", self.client_id.as_str()),
                ("code", self.code.as_str()),
                ("redirect_uri", self.redirect_uri.as_str()),
                ("code_verifier", self.code_verifier.as_str()),
            ];
            // SIWC: the plan quota is scoped to the resource.
            if !self.cfg.exchange_resource.is_empty() {
                form.push(("resource", self.cfg.exchange_resource));
            }
            if !self.client_secret.is_empty() {
                form.push(("client_secret", self.client_secret.as_str()));
            }
            http.post(&self.token_url).form(&form)
        };
        let response = request
            .header("Accept", "application/json")
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .map_err(|error| {
                exchange_fail(
                    StatusCode::BAD_GATEWAY,
                    format!("token exchange to {} failed: {error}", self.token_url),
                )
            })?;
        let status = response.status();
        let body = response
            .bytes()
            .await
            .map_err(|_| exchange_fail(StatusCode::BAD_GATEWAY, "failed to read token response"))?;
        if status != StatusCode::OK {
            tracing::warn!(provider = %self.provider, status = status.as_u16(), bytes = body.len(), "pkce token exchange non-200");
            let mut fail = exchange_fail(
                StatusCode::BAD_GATEWAY,
                format!(
                    "token exchange returned status {}: {}",
                    status.as_u16(),
                    pkce_token_error_message(&self.token_url, &body)
                ),
            );
            fail.code = oauth_error_code(&body);
            return Err(fail);
        }
        let wire: Value = serde_json::from_slice(&body).map_err(|_| {
            exchange_fail(StatusCode::BAD_GATEWAY, "failed to decode token response")
        })?;
        let text = |key: &str| {
            wire.get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let access_token = text("access_token");
        if access_token.is_empty() {
            return Err(exchange_fail(
                StatusCode::BAD_GATEWAY,
                "missing access_token in token response",
            ));
        }
        Ok(PkceTokens {
            access_token,
            refresh_token: text("refresh_token"),
            expires_in: wire
                .get("expires_in")
                .and_then(|value| value.as_i64().or_else(|| value.as_f64().map(|f| f as i64)))
                .unwrap_or(0),
            scope: text("scope"),
            id_token: text("id_token"),
            earliest_refresh_at: wire
                .get("earliest_refresh_at")
                .filter(|value| value.as_f64().is_some_and(|number| number > 0.0))
                .cloned(),
        })
    }

    /// Maps tokens plus provider claims onto the connection's stored data blob; returns the email.
    pub(crate) async fn build_connection_data(
        &self,
        http: &reqwest::Client,
        tokens: &PkceTokens,
    ) -> Result<(Map<String, Value>, String), ExchangeError> {
        let mut email = String::new();
        let mut extra = Map::new();
        if self.cfg.email_from_id_token {
            let info = codex_account_info(&tokens.id_token);
            email = if info.email.is_empty() {
                extract_email_from_jwt(&tokens.id_token)
            } else {
                info.email.clone()
            };
            if !tokens.id_token.is_empty() {
                extra.insert("idToken".into(), json!(tokens.id_token));
            }
            if !info.account_id.is_empty() || !info.plan_type.is_empty() {
                let mut specific = Map::new();
                if !info.account_id.is_empty() {
                    specific.insert("chatgptAccountId".into(), json!(info.account_id));
                }
                if !info.plan_type.is_empty() {
                    specific.insert("chatgptPlanType".into(), json!(info.plan_type));
                }
                extra.insert("providerSpecificData".into(), Value::Object(specific));
            }
        }
        if !self.cfg.user_info_path.is_empty() && !self.base.is_empty() {
            let url = format!("{}{}", self.base, self.cfg.user_info_path);
            if let Ok(user) = fetch_oauth_user_info(http, &url, &tokens.access_token).await {
                for key in ["email", "public_email"] {
                    if let Some(found) = user
                        .get(key)
                        .and_then(Value::as_str)
                        .filter(|v| !v.is_empty())
                    {
                        email = found.to_owned();
                        break;
                    }
                }
                extra.insert("gitlabUser".into(), user);
                extra.insert("gitlabBaseUrl".into(), json!(self.base));
            }
        }
        if self.cfg.dynamic_client {
            let (subject, verified_email) =
                chatgpt_verify_identity(&tokens.id_token, &self.client_id, &self.nonce)
                    .map_err(|message| exchange_fail(StatusCode::BAD_GATEWAY, message))?;
            email = if verified_email.is_empty() {
                extract_email_from_jwt(&tokens.id_token)
            } else {
                verified_email
            };
            if !tokens.id_token.is_empty() {
                extra.insert("idToken".into(), json!(tokens.id_token));
            }
            let scopes = chatgpt_scopes(&tokens.scope);
            extra.insert(
                "providerSpecificData".into(),
                json!({
                    "issuer": CHATGPT_ISSUER,
                    "subject": subject,
                    "clientId": self.client_id,
                    "scopes": if scopes.is_empty() { Value::Null } else { json!(scopes) },
                    "earliestRefreshAt": tokens.earliest_refresh_at,
                    "planScopeGranted": scopes.iter().any(|scope| scope == CHATGPT_PLAN_SCOPE),
                }),
            );
        }
        let mut data = Map::new();
        data.insert("apiKey".into(), json!(tokens.access_token));
        data.insert("accessToken".into(), json!(tokens.access_token));
        if !tokens.refresh_token.is_empty() {
            data.insert("refreshToken".into(), json!(tokens.refresh_token));
        }
        if !email.is_empty() {
            data.insert("email".into(), json!(email));
        }
        data.extend(extra);
        if tokens.expires_in > 0 {
            data.insert(
                "expiresAt".into(),
                json!(
                    (chrono::Utc::now() + chrono::Duration::seconds(tokens.expires_in))
                        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
                ),
            );
        }
        Ok((data, email))
    }
}

/// The signed-in user's profile document; the error names why it could not be read.
pub(crate) async fn fetch_oauth_user_info(
    http: &reqwest::Client,
    url: &str,
    access_token: &str,
) -> Result<Value, String> {
    let response = http
        .get(url)
        .bearer_auth(access_token)
        .header("Accept", "application/json")
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .map_err(|error| error.to_string())?;
    if response.status() != StatusCode::OK {
        return Err(format!("userinfo status {}", response.status().as_u16()));
    }
    let bytes = response.bytes().await.map_err(|error| error.to_string())?;
    serde_json::from_slice::<Value>(&bytes)
        .map_err(|error| error.to_string())
        .and_then(|value| {
            if value.is_object() {
                Ok(value)
            } else {
                Err("userinfo is not an object".to_owned())
            }
        })
}

/// A codex login whose id_token carried no ChatGPT account id authorizes but can never complete
/// a call (the codex backend rejects requests without `chatgpt-account-id`).
pub(crate) fn validate_codex_connection_data(
    provider: &str,
    data: &Map<String, Value>,
) -> Result<(), ExchangeError> {
    if provider != "codex" {
        return Ok(());
    }
    let has_account = data
        .get("providerSpecificData")
        .and_then(Value::as_object)
        .and_then(|specific| specific.get("chatgptAccountId")?.as_str())
        .is_some_and(|id| !id.trim().is_empty());
    if has_account {
        Ok(())
    } else {
        Err(exchange_fail(
            StatusCode::BAD_GATEWAY,
            "codex login did not return a ChatGPT account id — please try logging in again",
        ))
    }
}

/// Upserts a connection row, keeping the stored refresh token when the response omitted one
/// (Codex only rotates it on the first exchange).
pub(crate) async fn persist_connection(
    state: &ApiState,
    connection_id: &str,
    provider: &str,
    name: &str,
    data: &mut Map<String, Value>,
    refresh_token: &str,
) -> Result<(), String> {
    let _lock = busbar_chat::service::lock_oauth_connection(connection_id).await;
    let existing = state
        .repo
        .get_provider_connection_by_id(connection_id)
        .map_err(|error| error.to_string())?;
    if let Some(existing) = &existing {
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
        let encoded = serde_json::to_string(data).map_err(|error| error.to_string())?;
        return state
            .repo
            .replace_provider_connection_payload(connection_id, name, &encoded)
            .map_err(|error| error.to_string());
    }
    state
        .repo
        .create_provider_connection(connection_id, provider, "oauth", name, None, data)
        .map_err(|error| error.to_string())
}

/// Runs the token swap and persists the resulting connection (shared by HTTP and proxy paths).
pub(crate) async fn complete_pkce_exchange(
    state: &ApiState,
    exchange: &PkceExchange,
) -> Result<PkceExchangeResult, ExchangeError> {
    if exchange.provider == super::agentastic::PROVIDER {
        return super::agentastic::complete(state, exchange).await;
    }
    let tokens = exchange.request_token(&state.http).await?;
    let (mut data, email) = exchange.build_connection_data(&state.http, &tokens).await?;
    validate_codex_connection_data(&exchange.provider, &data)?;
    let name = connection_display_name(
        &exchange.provider,
        &exchange.name,
        &email,
        exchange.cfg.display,
    );
    if let Some(session) = &exchange.client {
        let (connection_id, name) =
            busbar_api::providers::save_client_sign_in(state, session, &exchange.provider, &name, data)
                .await
                .map_err(|error| {
                    exchange_fail(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        format!("failed to save connection: {error}"),
                    )
                })?;
        return Ok(PkceExchangeResult { connection_id, name, email });
    }
    let connection_id = format!(
        "{}{}",
        exchange.cfg.conn_prefix,
        short_hash(&tokens.access_token)
    );
    persist_connection(
        state,
        &connection_id,
        &exchange.provider,
        &name,
        &mut data,
        &tokens.refresh_token,
    )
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

// ---------- handlers ----------

fn json_error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({"error": message}))).into_response()
}

/// Refuses a client every sign-in but these two: they reach fixed addresses only and save nothing
/// except the client's own account.
pub(crate) fn client_refusal(principal: &Principal, provider: &str) -> Option<Response> {
    let refused = matches!(principal, Principal::Client(_)) && !matches!(provider, "claude" | "codex");
    refused.then(|| json_error(StatusCode::BAD_REQUEST, "Invalid provider"))
}

/// GET /api/oauth/pkce/authorize
pub(crate) async fn authorize(
    state: &ApiState,
    lookup: &(dyn Fn(&str) -> Option<PkceConfig> + Sync),
    query: &std::collections::HashMap<String, String>,
    headers: &HeaderMap,
) -> Response {
    let get = |key: &str| query.get(key).map(String::as_str).unwrap_or_default();
    let provider = get("provider");
    let Some(cfg) = lookup(provider) else {
        return json_error(
            StatusCode::BAD_REQUEST,
            "unsupported provider (want claude|codex|xai|gitlab|chatgpt)",
        );
    };
    if provider == super::agentastic::PROVIDER {
        return super::agentastic::authorize(state, &cfg.authorize_url, query, headers);
    }
    let redirect_uri = callback_redirect_uri_for(
        Some(&cfg),
        query.get("redirect_uri").map(String::as_str),
        headers,
    );
    let request_state = match get("state") {
        "" => random_string(32),
        value => value.to_owned(),
    };
    let verifier = pkce_verifier();
    let challenge = sha256_base64(&verifier);

    let mut client_id = cfg.client_id.clone();
    let mut nonce = String::new();
    if cfg.dynamic_client {
        let retained = chatgpt_issued_client_id(get("clientId"));
        let retained = if retained.is_empty() {
            retained_chatgpt_client_id(state)
        } else {
            retained
        };
        if !retained.is_empty() {
            client_id = retained;
        }
    }
    if cfg.send_nonce {
        nonce = chatgpt_nonce();
    }
    let mut params = BTreeMap::from([
        ("response_type", "code".to_owned()),
        ("client_id", client_id.clone()),
        ("redirect_uri", redirect_uri.clone()),
        ("scope", cfg.scope.clone()),
        ("code_challenge", challenge.clone()),
        ("code_challenge_method", "S256".to_owned()),
        ("state", request_state.clone()),
    ]);
    if !nonce.is_empty() {
        params.insert("nonce", nonce.clone());
    }
    // The registration hint only applies while the placeholder id is in play; the resource always.
    if cfg.dynamic_client {
        if client_id == cfg.client_id {
            for (key, value) in &cfg.hint_auth {
                params.insert(key, (*value).to_owned());
            }
        }
        if !cfg.exchange_resource.is_empty() {
            params.insert("resource", cfg.exchange_resource.to_owned());
        }
    }
    let mut authorize_url = cfg.authorize_url.clone();
    if provider == "gitlab" {
        let base_url = get("baseUrl");
        let base = match base_url.strip_suffix('/').unwrap_or(base_url) {
            "" => "https://gitlab.com",
            base => base,
        };
        authorize_url = format!("{base}/oauth/authorize");
        if !get("clientId").is_empty() {
            params.insert("client_id", get("clientId").to_owned());
        }
    }
    for (key, value) in &cfg.extra_auth {
        params.insert(key, (*value).to_owned());
    }
    // xAI: fresh nonce per request + runtime OIDC discovery.
    if provider == "xai" {
        let mut bytes = [0u8; 16];
        rand::rng().fill_bytes(&mut bytes);
        params.insert("nonce", hex::encode(bytes));
        if let Some(discovered) = discover_oidc_endpoints(&state.http, cfg.discover_issuer).await {
            authorize_url = discovered.authorize_url;
        }
    }
    let auth_url = format!("{authorize_url}?{}", encode_query(&params));
    Json(json!({
        "url": auth_url,
        "authUrl": auth_url,
        "state": request_state,
        "codeVerifier": verifier,
        "codeChallenge": challenge,
        "redirectUri": redirect_uri,
        "flowType": "authorization_code_pkce",
        "provider": provider,
        "nonce": nonce,
    }))
    .into_response()
}

/// POST /api/oauth/pkce/exchange
pub(crate) async fn exchange(
    state: &ApiState,
    lookup: &(dyn Fn(&str) -> Option<PkceConfig> + Sync),
    body: &[u8],
    headers: &HeaderMap,
    principal: Principal,
) -> Response {
    let body = PkceExchangeBody::parse(&body[..body.len().min(1 << 20)]);
    if let Some(refusal) = client_refusal(&principal, &body.provider) {
        return refusal;
    }
    let mut exchange = match resolve_pkce_exchange(&state.http, lookup, &body, headers).await {
        Ok(exchange) => exchange,
        Err(fail) => return fail.into_response(),
    };
    if let Principal::Client(session) = principal {
        exchange.client = Some(session);
    }
    match complete_pkce_exchange(state, &exchange).await {
        Ok(result) => Json(json!({
            "status": "authorized",
            "id": result.connection_id,
            "connectionId": result.connection_id,
            "provider": exchange.provider,
            "name": result.name,
            "email": result.email,
        }))
        .into_response(),
        Err(fail) => fail.into_response(),
    }
}

/// Go `url.QueryUnescape`: `+` is a space and a malformed `%` escape is an error.
fn query_unescape(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'%' => {
                let hex = bytes.get(index + 1..index + 3)?;
                out.push(u8::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok()?);
                index += 3;
            }
            b'+' => {
                out.push(b' ');
                index += 1;
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    Some(String::from_utf8_lossy(&out).into_owned())
}

/// Authorization code pasted as a bare code, a `code=` query string or a full callback URL,
/// percent-decoded until stable (Go `cleanAuthCode`).
pub(crate) fn clean_auth_code(code: &str) -> String {
    let mut code = code.trim().to_owned();
    if code.is_empty() {
        return code;
    }
    if code.contains("code=") {
        let from_url = url::Url::parse(&code).ok().and_then(|url| {
            url.query_pairs()
                .find(|(key, _)| key == "code")
                .map(|(_, value)| value.into_owned())
                .filter(|value| !value.is_empty())
        });
        code = from_url.unwrap_or_else(|| {
            let after = code.split("code=").nth(1).unwrap_or(&code);
            after.split('&').next().unwrap_or(after).to_owned()
        });
    }
    while code.contains('%') {
        match query_unescape(&code) {
            Some(unescaped) if unescaped != code => code = unescaped,
            _ => break,
        }
    }
    code.trim().to_owned()
}

/// Creates or replaces a connection through the vault-aware repo API (Go `upsertSealedConnection`).
pub(crate) fn upsert_connection(
    state: &ApiState,
    id: &str,
    provider: &str,
    auth_type: &str,
    name: &str,
    data: &Map<String, Value>,
) -> Result<(), String> {
    let existing = state
        .repo
        .get_provider_connection_by_id(id)
        .map_err(|error| error.to_string())?;
    if existing.is_some() {
        let encoded = serde_json::to_string(data).map_err(|error| error.to_string())?;
        return state
            .repo
            .replace_provider_connection_payload(id, name, &encoded)
            .map_err(|error| error.to_string());
    }
    state
        .repo
        .create_provider_connection(id, provider, auth_type, name, None, data)
        .map_err(|error| error.to_string())
}

/// Go `upsertOAuthExchangeConnection`: creates or updates an exchange login's connection
/// through the vault-aware repo API. With `preserve_refresh`, a re-login whose payload carries
/// no refresh token keeps the one already stored.
pub(crate) fn upsert_exchange_connection(
    state: &ApiState,
    id: &str,
    provider: &str,
    name: &str,
    data: &mut Map<String, Value>,
    preserve_refresh: bool,
) -> Result<(), String> {
    let existing = state
        .repo
        .get_provider_connection_by_id(id)
        .map_err(|error| error.to_string())?;
    let Some(existing) = existing else {
        return state
            .repo
            .create_provider_connection(id, provider, "oauth", name, None, data)
            .map_err(|error| error.to_string());
    };
    let carries_refresh = data
        .get("refreshToken")
        .and_then(Value::as_str)
        .is_some_and(|token| !token.is_empty());
    if preserve_refresh
        && !carries_refresh
        && let Some(previous) = serde_json::from_str::<Value>(&existing.data)
            .ok()
            .and_then(|old| {
                old.get("refreshToken")
                    .and_then(Value::as_str)
                    .filter(|token| !token.is_empty())
                    .map(str::to_owned)
            })
    {
        data.insert("refreshToken".into(), json!(previous));
    }
    let encoded = serde_json::to_string(data).map_err(|error| error.to_string())?;
    state
        .repo
        .replace_provider_connection_payload(id, name, &encoded)
        .map_err(|error| error.to_string())
}

pub(crate) fn json_error_response(status: StatusCode, message: &str) -> Response {
    json_error(status, message)
}

#[cfg(test)]
mod clean_code_tests {
    use super::clean_auth_code;

    #[test]
    fn extracts_and_decodes_pasted_codes() {
        assert_eq!(clean_auth_code("  abc  "), "abc");
        assert_eq!(
            clean_auth_code("https://x.test/cb?code=4%2F0Abc&state=s"),
            "4/0Abc"
        );
        assert_eq!(clean_auth_code("code=4%252Fxyz&state=s"), "4/xyz");
        assert_eq!(clean_auth_code(""), "");
    }
}
