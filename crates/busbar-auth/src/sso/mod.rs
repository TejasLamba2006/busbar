//! Single sign-on: dashboard OIDC/SAML settings endpoints, the browser login flows and the
//! SSO-only settings gate (Go `internal/handlers/sso`).

mod access;
mod gate;
mod oidc;
mod saml;
#[cfg(test)]
mod tests;

pub use access::{
    SSO_ALLOWED_KEY, SSO_LOGIN_OK_KEY, login_fingerprint, normalize_allowed, sso_login_proven,
};
pub use gate::{
    SSO_LAST_TEST_OK_KEY, check_sso_only_gate, fingerprint_oidc, fingerprint_saml, needs_sso_gate,
};

use crate::{AuthState, errors::json_error};
use axum::{
    Router,
    extract::FromRef,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use busbar_db::repo::Repo;
use serde_json::{Map, Value, json};
use std::{collections::HashMap, sync::Arc, time::SystemTime};

pub(crate) const DISCOVERY_PATH: &str = "/.well-known/openid-configuration";
pub(crate) const OIDC_CALLBACK: &str = "/api/auth/oidc/callback";
pub(crate) const SAML_ACS_PATH: &str = "/api/auth/saml/acs";
pub(crate) const SAML_METADATA_PATH: &str = "/api/auth/saml/metadata";
pub(crate) const DEFAULT_SCOPES: &str = "openid profile email";
pub(crate) const MAX_SSO_BODY_BYTES: usize = 1 << 20;
const FLOW_MAX_AGE: u32 = 10 * 60;

/// What the SSO handlers need from the application state.
#[derive(Clone)]
pub struct SsoState {
    pub repo: Arc<Repo>,
    pub http: reqwest::Client,
    pub auth: AuthState,
}

/// Routes for the dashboard SSO tests and the browser login flows. `S` is the application state
/// that can hand out an [`SsoState`].
pub fn dashboard_routes<S>() -> Router<S>
where
    S: Clone + Send + Sync + 'static,
    SsoState: FromRef<S>,
{
    Router::new()
        .route("/api/auth/oidc/test", post(oidc::handle_test))
        .route("/api/auth/saml/test", post(saml::handle_test))
}

pub fn public_routes<S>() -> Router<S>
where
    S: Clone + Send + Sync + 'static,
    SsoState: FromRef<S>,
{
    Router::new()
        .route("/api/auth/oidc/start", get(oidc::handle_start))
        .route("/api/auth/oidc/callback", get(oidc::handle_callback))
        .route("/api/auth/saml/start", get(saml::handle_start))
        .route("/api/auth/saml/acs", post(saml::handle_acs))
        .route("/api/auth/saml/metadata", get(saml::handle_metadata))
}

/// Settings row as a map; an unreadable row reads as empty, like Go's `settings, _ :=`.
pub(crate) async fn read_settings(state: &SsoState) -> Option<Map<String, Value>> {
    let repo = state.repo.clone();
    tokio::task::spawn_blocking(move || repo.get_settings_raw().ok())
        .await
        .ok()
        .flatten()
}

pub(crate) fn setting_str(settings: &Map<String, Value>, key: &str) -> String {
    settings
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

/// First value that is not blank.
pub(crate) fn first_non_empty<'a>(values: &[&'a str]) -> &'a str {
    values
        .iter()
        .copied()
        .find(|value| !value.trim().is_empty())
        .unwrap_or_default()
}

/// The flat `{ "error": message }` body the settings endpoints answer with.
pub(crate) fn write_error(status: StatusCode, message: &str) -> Response {
    (status, axum::Json(json!({"error": message}))).into_response()
}

pub(crate) fn xml_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}

/// Next's XML error document for the metadata endpoint.
pub(crate) fn write_metadata_error(message: &str) -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        [(header::CONTENT_TYPE, "application/xml")],
        format!(
            r#"<?xml version="1.0"?><Error>{}</Error>"#,
            xml_escape(message)
        ),
    )
        .into_response()
}

fn base_url() -> Option<String> {
    std::env::var("BASE_URL")
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

/// The externally visible origin for the SSO flows: `BASE_URL` when set, otherwise the request
/// `Host` — never `X-Forwarded-Host`/`-Proto`. Those are what an attacker in front of an
/// unvalidating proxy controls, and the value becomes the OIDC redirect_uri / SAML ACS URL; a
/// forged one delivers the authorization code to the attacker's host.
pub(crate) fn public_origin(headers: &HeaderMap) -> String {
    if let Some(base) = base_url() {
        return base.trim_end_matches('/').to_owned();
    }
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    format!("http://{host}")
}

/// Whether [`public_origin`] can be used as a redirect_uri: only when `BASE_URL` pins it. This
/// server never terminates TLS itself, so the request-arrived-over-TLS escape hatch of the Go
/// server has no equivalent here.
pub(crate) fn origin_is_trustworthy() -> bool {
    base_url().is_some()
}

/// Flow cookies are `Secure` only when the browser reached us over HTTPS through a proxy.
pub(crate) fn is_secure_request(headers: &HeaderMap) -> bool {
    headers
        .get("x-forwarded-proto")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.eq_ignore_ascii_case("https"))
}

pub(crate) fn flow_cookie(name: &str, value: &str, secure: bool) -> String {
    format!(
        "{name}={value}; Path=/; HttpOnly; SameSite=Lax; Max-Age={FLOW_MAX_AGE}{}",
        if secure { "; Secure" } else { "" }
    )
}

pub(crate) fn expired_cookie(name: &str, secure: bool) -> String {
    format!(
        "{name}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0{}",
        if secure { "; Secure" } else { "" }
    )
}

pub(crate) fn append_cookie(response: &mut Response, cookie: &str) {
    if let Ok(value) = HeaderValue::from_str(cookie) {
        response.headers_mut().append(header::SET_COOKIE, value);
    }
}

/// First non-empty cookie value by name.
pub(crate) fn read_cookie(headers: &HeaderMap, name: &str) -> String {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|line| line.split(';'))
        .filter_map(|part| part.trim().split_once('='))
        .find(|(key, value)| *key == name && !value.is_empty())
        .map(|(_, value)| value.to_owned())
        .unwrap_or_default()
}

pub(crate) fn redirect(location: &str) -> Response {
    match HeaderValue::from_str(location) {
        Ok(value) => (StatusCode::FOUND, [(header::LOCATION, value)]).into_response(),
        Err(_) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "bad redirect target"),
    }
}

/// Sends the browser back to the login page with the reason in the query, which the SPA reads.
pub(crate) fn redirect_to_login_error(reason: &str) -> Response {
    redirect(&format!("/login?error={}", urlencoding_query(reason)))
}

fn urlencoding_query(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

pub(crate) fn random_url_token(bytes: usize) -> String {
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    let mut data = vec![0u8; bytes];
    rand::RngCore::fill_bytes(&mut rand::rng(), &mut data);
    URL_SAFE_NO_PAD.encode(data)
}

/// Query string parameters of a request URI.
pub(crate) fn query_params(uri: &axum::http::Uri) -> HashMap<String, String> {
    url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
        .into_owned()
        .collect()
}

/// Mints the dashboard session cookie for a verified SSO login, with the configured session
/// lifetime and the settings' revocation epoch (token version + password fingerprint).
pub(crate) async fn session_cookie_for(
    state: &SsoState,
    headers: &HeaderMap,
    oidc: bool,
    email: String,
    name: String,
) -> Result<String, ()> {
    let settings = read_settings(state).await.unwrap_or_default();
    let ttl = crate::session_ttl_from_settings(&settings);
    let token = crate::sign_sso_session(
        &state.auth.jwt_secret,
        SystemTime::now(),
        ttl,
        settings
            .get("tokenVersion")
            .and_then(Value::as_i64)
            .unwrap_or(0),
        settings
            .get("password")
            .and_then(Value::as_str)
            .unwrap_or_default(),
        oidc,
        email,
        name,
    )
    .map_err(|_| ())?;
    let secure = is_secure_request(headers)
        || std::env::var("AUTH_COOKIE_SECURE")
            .is_ok_and(|value| value.trim().eq_ignore_ascii_case("true"));
    Ok(crate::session_cookie(&token, ttl, secure))
}
