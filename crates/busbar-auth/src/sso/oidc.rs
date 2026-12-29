//! OIDC: discovery + client-secret probe, Authorization Code + PKCE login flow and RS256
//! ID-token verification (Go `sso.go`, `oidc_flow.go`, `oidc_jwt.go`).

use super::{
    DEFAULT_SCOPES, DISCOVERY_PATH, MAX_SSO_BODY_BYTES, OIDC_CALLBACK, SsoState, append_cookie,
    expired_cookie, first_non_empty, flow_cookie, is_secure_request, origin_is_trustworthy,
    public_origin, query_params, random_url_token, read_cookie, read_settings, redirect,
    redirect_to_login_error, session_cookie_for, setting_str, write_error,
};
use crate::sso::access::{EMPTY_LIST, check_allowed, list_is_empty, record_login};
use crate::sso::gate::{fingerprint_oidc, record_sso_test_ok};
use axum::{
    Json,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode, Uri},
    response::{IntoResponse, Response},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use rsa::{BigUint, Pkcs1v15Sign, RsaPublicKey};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

const STATE_COOKIE: &str = "oidc_state";
const NONCE_COOKIE: &str = "oidc_nonce";
const VERIFIER_COOKIE: &str = "oidc_code_verifier";
const TEST_CODE: &str = "__oidc_test_invalid_code__";
const TEST_CODE_VERIFIER: &str = "__oidc_test_invalid_verifier__";
const HTTP_TIMEOUT: Duration = Duration::from_secs(15);
/// Fetching the keys on every callback would put the IdP in the login critical path twice.
const JWKS_CACHE_TTL: Duration = Duration::from_secs(10 * 60);

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct Discovery {
    pub issuer: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub jwks_uri: String,
}

/// Client-secret probe result; `valid` is tri-state like Next (`null` = could not tell).
pub(crate) struct ProbeOutcome {
    pub tested: bool,
    pub valid: Value,
    pub message: String,
}

fn discovery_error(issuer_url: &str) -> String {
    format!(
        "Failed to load OIDC discovery document from {}{DISCOVERY_PATH}",
        issuer_url.trim().trim_end_matches('/')
    )
}

/// Loads `<issuer>/.well-known/openid-configuration`.
pub(crate) async fn fetch_discovery(
    http: &reqwest::Client,
    issuer_url: &str,
) -> Result<Discovery, String> {
    let error = discovery_error(issuer_url);
    let url = format!(
        "{}{DISCOVERY_PATH}",
        issuer_url.trim().trim_end_matches('/')
    );
    let response = http
        .get(url)
        .timeout(HTTP_TIMEOUT)
        .send()
        .await
        .map_err(|_| error.clone())?;
    if !response.status().is_success() {
        return Err(error);
    }
    let body = response.bytes().await.map_err(|_| error.clone())?;
    serde_json::from_slice(&body[..body.len().min(MAX_SSO_BODY_BYTES)]).map_err(|_| error)
}

/// `(?i)client.*(invalid|failed|mismatch)`
fn describes_invalid_client(description: &str) -> bool {
    let lower = description.to_ascii_lowercase();
    lower.find("client").is_some_and(|at| {
        let rest = &lower[at + "client".len()..];
        ["invalid", "failed", "mismatch"]
            .iter()
            .any(|word| rest.contains(word))
    })
}

/// Exchanges a fake authorization code so the token endpoint validates the client credentials
/// without consuming a real code.
pub(crate) async fn probe_client_secret(
    http: &reqwest::Client,
    token_endpoint: &str,
    client_id: &str,
    client_secret: &str,
    redirect_uri: &str,
) -> Result<ProbeOutcome, reqwest::Error> {
    if client_secret.is_empty() {
        return Ok(ProbeOutcome {
            tested: false,
            valid: Value::Null,
            message: "No client secret was provided, so secret validation was skipped.".into(),
        });
    }
    if token_endpoint.is_empty() {
        return Ok(ProbeOutcome {
            tested: true,
            valid: Value::Null,
            message: "Discovery document did not include a token endpoint.".into(),
        });
    }
    let response = http
        .post(token_endpoint)
        .timeout(HTTP_TIMEOUT)
        .form(&[
            ("grant_type", "authorization_code"),
            ("client_id", client_id),
            ("client_secret", client_secret),
            ("code", TEST_CODE),
            ("redirect_uri", redirect_uri),
            ("code_verifier", TEST_CODE_VERIFIER),
        ])
        .send()
        .await?;
    let status = response.status();
    let body = response.bytes().await.unwrap_or_default();
    let data: Value =
        serde_json::from_slice(&body[..body.len().min(MAX_SSO_BODY_BYTES)]).unwrap_or(Value::Null);
    let text = |key: &str| {
        data.get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    let error_code = text("error").to_ascii_lowercase();
    let description = first_non_empty(&[&text("error_description"), &text("error")]).to_owned();
    if status.is_success() {
        return Ok(ProbeOutcome {
            tested: true,
            valid: json!(true),
            message: "Client secret was accepted by the token endpoint.".into(),
        });
    }
    if error_code == "invalid_client"
        || error_code == "unauthorized_client"
        || describes_invalid_client(&description)
    {
        let message = if description.is_empty() {
            "Client secret is not valid.".to_owned()
        } else {
            description
        };
        return Ok(ProbeOutcome {
            tested: true,
            valid: json!(false),
            message,
        });
    }
    let lower = description.to_ascii_lowercase();
    if error_code == "invalid_grant"
        || error_code == "invalid_code"
        || lower.contains("grant")
        || lower.contains("code")
    {
        return Ok(ProbeOutcome {
            tested: true,
            valid: json!(true),
            message: "Client secret was accepted; the token exchange failed only because the test authorization code is invalid.".into(),
        });
    }
    let message = if description.is_empty() {
        format!("Token endpoint responded with {}", status.as_u16())
    } else {
        description
    };
    Ok(ProbeOutcome {
        tested: true,
        valid: Value::Null,
        message,
    })
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct TestRequest {
    issuer_url: String,
    client_id: String,
    client_secret: String,
    scopes: String,
}

/// POST /api/auth/oidc/test
pub(super) async fn handle_test(
    State(state): State<SsoState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let request: TestRequest =
        serde_json::from_slice(&body[..body.len().min(MAX_SSO_BODY_BYTES)]).unwrap_or_default();
    let settings = read_settings(&state).await.unwrap_or_default();
    let issuer_url = first_non_empty(&[
        &request.issuer_url,
        &setting_str(&settings, "oidcIssuerUrl"),
    ])
    .to_owned();
    let client_id =
        first_non_empty(&[&request.client_id, &setting_str(&settings, "oidcClientId")]).to_owned();
    let scopes = first_non_empty(&[
        &request.scopes,
        &setting_str(&settings, "oidcScopes"),
        DEFAULT_SCOPES,
    ])
    .to_owned();
    let client_secret = if request.client_secret.is_empty() {
        setting_str(&settings, "oidcClientSecret")
    } else {
        request.client_secret
    };
    if issuer_url.is_empty() {
        return write_error(StatusCode::BAD_REQUEST, "Issuer URL is required");
    }
    if client_id.is_empty() {
        return write_error(StatusCode::BAD_REQUEST, "Client ID is required");
    }
    let discovery = match fetch_discovery(&state.http, &issuer_url).await {
        Ok(discovery) => discovery,
        Err(message) => return write_error(StatusCode::INTERNAL_SERVER_ERROR, &message),
    };
    let redirect_uri = format!("{}{OIDC_CALLBACK}", public_origin(&headers));
    let probe = match probe_client_secret(
        &state.http,
        &discovery.token_endpoint,
        &client_id,
        &client_secret,
        &redirect_uri,
    )
    .await
    {
        Ok(probe) => probe,
        Err(error) => return write_error(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string()),
    };
    let mut result = json!({
        "discoveryOk": true,
        "clientSecretTested": probe.tested,
        "clientSecretValid": probe.valid,
        "issuerUrl": issuer_url,
        "clientId": client_id,
        "scopes": scopes,
        "redirectUri": redirect_uri,
        "authorizationEndpoint": discovery.authorization_endpoint,
        "tokenEndpoint": discovery.token_endpoint,
        "jwksUri": discovery.jwks_uri,
        "message": probe.message,
        "ok": true,
    });
    if probe.tested && probe.valid == json!(false) {
        result["ok"] = json!(false);
        result["error"] = json!(format!(
            "Discovery loaded, but the client secret is not valid: {}",
            probe.message
        ));
        return Json(result).into_response();
    }
    // Record the pass so the SSO-only gate can allow this exact configuration later. A failed
    // secret check above records nothing, so it can never open the gate.
    let repo = state.repo.clone();
    let fingerprint = fingerprint_oidc(&issuer_url, &client_id, &client_secret);
    let recorded =
        tokio::task::spawn_blocking(move || record_sso_test_ok(&repo, "oidc", &fingerprint)).await;
    if !matches!(recorded, Ok(Ok(()))) {
        return write_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to record the SSO test result",
        );
    }
    Json(result).into_response()
}

struct OidcSettings {
    issuer_url: String,
    client_id: String,
    client_secret: String,
    scopes: String,
}

/// The configured OIDC client, or `None` when the install has not configured one.
fn read_oidc_settings(settings: &Map<String, Value>) -> Option<OidcSettings> {
    let issuer_url = setting_str(settings, "oidcIssuerUrl").trim().to_owned();
    let client_id = setting_str(settings, "oidcClientId").trim().to_owned();
    if issuer_url.is_empty() || client_id.is_empty() {
        return None;
    }
    let scopes = setting_str(settings, "oidcScopes").trim().to_owned();
    Some(OidcSettings {
        issuer_url,
        client_id,
        client_secret: setting_str(settings, "oidcClientSecret"),
        scopes: if scopes.is_empty() {
            DEFAULT_SCOPES.to_owned()
        } else {
            scopes
        },
    })
}

fn pkce_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

#[cfg(test)]
pub(super) fn challenge_for_test(verifier: &str) -> String {
    pkce_challenge(verifier)
}

/// GET /api/auth/oidc/start: builds the authorization URL and stashes the flow's secrets in
/// short-lived cookies.
pub(super) async fn handle_start(State(state): State<SsoState>, headers: HeaderMap) -> Response {
    let settings = read_settings(&state).await.unwrap_or_default();
    let Some(cfg) = read_oidc_settings(&settings) else {
        return redirect_to_login_error("oidc_not_configured");
    };
    // The redirect_uri derives from the request origin, and a forged one hands the code to
    // whoever forged it: refuse to start when nothing pins that origin.
    if !origin_is_trustworthy() {
        tracing::warn!(issuer = %cfg.issuer_url, "oidc start refused: BASE_URL is unset");
        return redirect_to_login_error("oidc_base_url_required");
    }
    if list_is_empty(&settings) {
        return redirect_to_login_error(EMPTY_LIST);
    }
    let discovery = match fetch_discovery(&state.http, &cfg.issuer_url).await {
        Ok(discovery) => discovery,
        Err(error) => {
            tracing::warn!(issuer = %cfg.issuer_url, %error, "oidc discovery failed");
            return redirect_to_login_error("oidc_discovery_failed");
        }
    };
    if discovery.authorization_endpoint.is_empty() {
        return redirect_to_login_error("oidc_no_authorization_endpoint");
    }
    let state_token = random_url_token(32);
    let nonce = random_url_token(32);
    let verifier = random_url_token(48);
    let redirect_uri = format!("{}{OIDC_CALLBACK}", public_origin(&headers));
    let query = {
        // Sorted, like Go's url.Values.Encode.
        let mut serializer = url::form_urlencoded::Serializer::new(String::new());
        for (key, value) in [
            ("client_id", cfg.client_id.as_str()),
            ("code_challenge", pkce_challenge(&verifier).as_str()),
            ("code_challenge_method", "S256"),
            ("nonce", nonce.as_str()),
            ("redirect_uri", redirect_uri.as_str()),
            ("response_type", "code"),
            ("scope", cfg.scopes.as_str()),
            ("state", state_token.as_str()),
        ] {
            serializer.append_pair(key, value);
        }
        serializer.finish()
    };
    let separator = if discovery.authorization_endpoint.contains('?') {
        '&'
    } else {
        '?'
    };
    let mut response = redirect(&format!(
        "{}{separator}{query}",
        discovery.authorization_endpoint
    ));
    let secure = is_secure_request(&headers);
    for (name, value) in [
        (STATE_COOKIE, &state_token),
        (NONCE_COOKIE, &nonce),
        (VERIFIER_COOKIE, &verifier),
    ] {
        append_cookie(&mut response, &flow_cookie(name, value, secure));
    }
    response
}

fn clear_flow_cookies(response: &mut Response, headers: &HeaderMap) {
    let secure = is_secure_request(headers);
    for name in [STATE_COOKIE, NONCE_COOKIE, VERIFIER_COOKIE] {
        append_cookie(response, &expired_cookie(name, secure));
    }
}

/// GET /api/auth/oidc/callback: exchanges the code, verifies the id_token and opens a session.
/// The flow cookies are single-use whatever happens.
pub(super) async fn handle_callback(
    State(state): State<SsoState>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let mut response = callback(&state, &headers, &uri).await;
    clear_flow_cookies(&mut response, &headers);
    response
}

async fn callback(state: &SsoState, headers: &HeaderMap, uri: &Uri) -> Response {
    let params = query_params(uri);
    let get = |key: &str| params.get(key).map(String::as_str).unwrap_or_default();
    if !get("error").is_empty() {
        return redirect_to_login_error(get("error"));
    }
    let (code, returned_state) = (get("code"), get("state"));
    if code.is_empty() || returned_state.is_empty() {
        return redirect_to_login_error("oidc_missing_code");
    }
    let stored_state = read_cookie(headers, STATE_COOKIE);
    let nonce = read_cookie(headers, NONCE_COOKIE);
    let verifier = read_cookie(headers, VERIFIER_COOKIE);
    // The values are generated here and compared against the same cookie jar: a mismatch is the
    // whole failure mode and there is no secret to leak by timing.
    if stored_state.is_empty()
        || nonce.is_empty()
        || verifier.is_empty()
        || stored_state != returned_state
    {
        return redirect_to_login_error("oidc_invalid_state");
    }
    let settings = read_settings(state).await.unwrap_or_default();
    let Some(cfg) = read_oidc_settings(&settings) else {
        return redirect_to_login_error("oidc_not_configured");
    };
    let Ok(discovery) = fetch_discovery(&state.http, &cfg.issuer_url).await else {
        return redirect_to_login_error("oidc_discovery_failed");
    };
    // The token exchange must repeat the redirect_uri the authorization request used, so both
    // sides derive it the same way and refuse the same case.
    if !origin_is_trustworthy() {
        return redirect_to_login_error("oidc_base_url_required");
    }
    let redirect_uri = format!("{}{OIDC_CALLBACK}", public_origin(headers));
    let token = match exchange_code(
        &state.http,
        &discovery.token_endpoint,
        &cfg,
        code,
        &redirect_uri,
        &verifier,
    )
    .await
    {
        Ok(token) => token,
        Err(error) => {
            tracing::warn!(%error, "oidc code exchange failed");
            return redirect_to_login_error("oidc_token_exchange_failed");
        }
    };
    if token.id_token.is_empty() {
        return redirect_to_login_error("oidc_no_id_token");
    }
    let issuer = if discovery.issuer.is_empty() {
        cfg.issuer_url.clone()
    } else {
        discovery.issuer.clone()
    };
    let claims = match verify_id_token(
        &state.http,
        &token.id_token,
        &issuer,
        &cfg.client_id,
        &discovery.jwks_uri,
        &nonce,
    )
    .await
    {
        Ok(claims) => claims,
        Err(error) => {
            tracing::warn!(%error, "oidc id_token rejected");
            return redirect_to_login_error("oidc_invalid_id_token");
        }
    };
    // Only `email` counts: a user can often choose `preferred_username` themselves.
    let email = pick_claim(&claims, &["email"]);
    if let Err(reason) = check_allowed(&settings, email_verified(&claims).then_some(&email)) {
        tracing::warn!(reason, "oidc login refused");
        return redirect_to_login_error(reason);
    }
    let name = pick_claim(&claims, &["name", "display_name", "given_name"]);
    let Ok(cookie) = session_cookie_for(state, headers, true, email, name).await else {
        return redirect_to_login_error("oidc_session_failed");
    };
    record_login(state, &settings, "oidc").await;
    let mut response = redirect("/dashboard");
    append_cookie(&mut response, &cookie);
    response
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct TokenResponse {
    id_token: String,
    error: String,
    error_description: String,
}

/// Redeems the authorization code at the token endpoint.
async fn exchange_code(
    http: &reqwest::Client,
    token_endpoint: &str,
    cfg: &OidcSettings,
    code: &str,
    redirect_uri: &str,
    verifier: &str,
) -> Result<TokenResponse, String> {
    if token_endpoint.is_empty() {
        return Err("oidc: discovery has no token endpoint".into());
    }
    let mut form = vec![
        ("grant_type", "authorization_code"),
        ("code", code),
        ("redirect_uri", redirect_uri),
        ("client_id", cfg.client_id.as_str()),
        ("code_verifier", verifier),
    ];
    if !cfg.client_secret.is_empty() {
        form.push(("client_secret", cfg.client_secret.as_str()));
    }
    let response = http
        .post(token_endpoint)
        .timeout(HTTP_TIMEOUT)
        .header("Accept", "application/json")
        .form(&form)
        .send()
        .await
        .map_err(|error| error.to_string())?;
    let status = response.status();
    let body = response.bytes().await.map_err(|error| error.to_string())?;
    let token: TokenResponse = serde_json::from_slice(&body[..body.len().min(MAX_SSO_BODY_BYTES)])
        .map_err(|error| format!("oidc: parse token response: {error}"))?;
    if !token.error.is_empty() {
        return Err(format!(
            "oidc: {}: {}",
            token.error, token.error_description
        ));
    }
    if status != StatusCode::OK {
        return Err(format!("oidc: token endpoint answered {}", status.as_u16()));
    }
    Ok(token)
}

/// OIDC Core's `email_verified`; some providers send it as text.
fn email_verified(claims: &Map<String, Value>) -> bool {
    match claims.get("email_verified") {
        Some(Value::Bool(verified)) => *verified,
        Some(Value::String(text)) => text.trim().eq_ignore_ascii_case("true"),
        _ => false,
    }
}

/// First non-blank string claim among the names.
fn pick_claim(claims: &Map<String, Value>, names: &[&str]) -> String {
    names
        .iter()
        .filter_map(|name| claims.get(*name)?.as_str())
        .map(str::trim)
        .find(|value| !value.is_empty())
        .unwrap_or_default()
        .to_owned()
}

// ---------- ID-token verification ----------
//
// An id_token is a JWS: header.claims.signature, RS256-signed by a key the issuer publishes as a
// JWKS. Only RS256 is implemented (what every mainstream IdP signs with); a provider offering only
// ES256 fails closed rather than having its token accepted unverified.

type KeySet = HashMap<String, RsaPublicKey>;
static JWKS_CACHE: LazyLock<Mutex<HashMap<String, (Instant, KeySet)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn cached_keys(jwks_uri: &str) -> Option<KeySet> {
    let cache = JWKS_CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    cache
        .get(jwks_uri)
        .filter(|(fetched_at, _)| fetched_at.elapsed() < JWKS_CACHE_TTL)
        .map(|(_, keys)| keys.clone())
}

/// The issuer's RSA keys by `kid` (a key without one is stored under the empty id), cached.
async fn signing_keys(http: &reqwest::Client, jwks_uri: &str) -> Result<KeySet, String> {
    if jwks_uri.is_empty() {
        return Err("oidc: discovery has no jwks_uri".into());
    }
    if let Some(keys) = cached_keys(jwks_uri) {
        return Ok(keys);
    }
    let response = http
        .get(jwks_uri)
        .timeout(HTTP_TIMEOUT)
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|error| format!("oidc: fetch jwks: {error}"))?;
    if response.status() != StatusCode::OK {
        return Err(format!(
            "oidc: jwks answered {}",
            response.status().as_u16()
        ));
    }
    let body = response
        .bytes()
        .await
        .map_err(|error| format!("oidc: fetch jwks: {error}"))?;
    let set: Value = serde_json::from_slice(&body[..body.len().min(MAX_SSO_BODY_BYTES)])
        .map_err(|error| format!("oidc: parse jwks: {error}"))?;
    let mut keys = KeySet::new();
    for jwk in set
        .get("keys")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let text = |key: &str| jwk.get(key).and_then(Value::as_str).unwrap_or_default();
        if text("kty") != "RSA" || text("n").is_empty() || text("e").is_empty() {
            continue;
        }
        let (Ok(modulus), Ok(exponent)) = (
            URL_SAFE_NO_PAD.decode(text("n")),
            URL_SAFE_NO_PAD.decode(text("e")),
        ) else {
            continue;
        };
        if let Ok(key) = RsaPublicKey::new(
            BigUint::from_bytes_be(&modulus),
            BigUint::from_bytes_be(&exponent),
        ) {
            keys.insert(text("kid").to_owned(), key);
        }
    }
    if keys.is_empty() {
        return Err("oidc: jwks carries no usable RSA key".into());
    }
    JWKS_CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(jwks_uri.to_owned(), (Instant::now(), keys.clone()));
    Ok(keys)
}

/// `aud` is either a string or an array of strings.
fn audience_matches(raw: Option<&Value>, want: &str) -> bool {
    match raw {
        Some(Value::String(value)) => value == want,
        Some(Value::Array(items)) => items.iter().any(|item| item.as_str() == Some(want)),
        _ => false,
    }
}

fn numeric_claim(value: Option<&Value>) -> Option<i64> {
    match value? {
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|f| f as i64)),
        _ => None,
    }
}

/// Validates the signature and the claims that matter (issuer, audience, expiry, nonce) and
/// returns the claim set.
pub(crate) async fn verify_id_token(
    http: &reqwest::Client,
    id_token: &str,
    issuer: &str,
    audience: &str,
    jwks_uri: &str,
    nonce: &str,
) -> Result<Map<String, Value>, String> {
    let parts: Vec<&str> = id_token.split('.').collect();
    if parts.len() != 3 {
        return Err("oidc: id_token is not a JWS".into());
    }
    let header: Value = URL_SAFE_NO_PAD
        .decode(parts[0])
        .map_err(|error| format!("oidc: decode header: {error}"))
        .and_then(|raw| {
            serde_json::from_slice(&raw).map_err(|error| format!("oidc: parse header: {error}"))
        })?;
    let alg = header
        .get("alg")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if alg != "RS256" {
        // Refusing an algorithm the code did not implement is the whole defence against
        // `alg: none` and against a token signed with a key type the verifier would misread.
        return Err(format!("oidc: unsupported alg {alg:?}"));
    }
    let kid = header
        .get("kid")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let mut keys = signing_keys(http, jwks_uri).await?;
    if !keys.contains_key(kid) {
        // The kid may have rotated; refresh once.
        JWKS_CACHE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(jwks_uri);
        keys = signing_keys(http, jwks_uri).await?;
    }
    let key = match keys.get(kid) {
        Some(key) => key,
        // A single-key set is unambiguous even when the kid is missing.
        None if keys.len() == 1 => keys.values().next().ok_or("oidc: no key")?,
        None => return Err(format!("oidc: no key matches kid {kid:?}")),
    };
    let signature = URL_SAFE_NO_PAD
        .decode(parts[2])
        .map_err(|error| format!("oidc: decode signature: {error}"))?;
    let digest = Sha256::digest(format!("{}.{}", parts[0], parts[1]).as_bytes());
    key.verify(Pkcs1v15Sign::new::<Sha256>(), &digest, &signature)
        .map_err(|_| "oidc: signature does not verify".to_owned())?;
    let claims: Map<String, Value> = URL_SAFE_NO_PAD
        .decode(parts[1])
        .map_err(|error| format!("oidc: decode claims: {error}"))
        .and_then(|raw| {
            serde_json::from_slice(&raw).map_err(|error| format!("oidc: parse claims: {error}"))
        })?;
    // Signature valid; now the claims have to mean what they say. OIDC Core requires iss and exp.
    let iss = claims
        .get("iss")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if iss.trim().is_empty() {
        return Err("oidc: missing iss claim".into());
    }
    if !issuer.is_empty() && iss != issuer {
        return Err(format!("oidc: issuer {iss:?} does not match {issuer:?}"));
    }
    if !audience_matches(claims.get("aud"), audience) {
        return Err(format!("oidc: audience does not include {audience:?}"));
    }
    let exp = numeric_claim(claims.get("exp")).ok_or("oidc: missing exp claim")?;
    let now = chrono::Utc::now().timestamp();
    if now >= exp {
        return Err("oidc: id_token expired".into());
    }
    if let Some(nbf) = numeric_claim(claims.get("nbf"))
        && now < nbf
    {
        return Err("oidc: id_token is not valid yet".into());
    }
    // The nonce binds this token to the request that started the flow.
    if !nonce.is_empty()
        && claims
            .get("nonce")
            .and_then(Value::as_str)
            .unwrap_or_default()
            != nonce
    {
        return Err("oidc: nonce mismatch".into());
    }
    Ok(claims)
}

