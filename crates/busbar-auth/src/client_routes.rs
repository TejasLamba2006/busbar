//! Client sessions: a signed-in API key owner, and the only routes such a session may call.
//!
//! Everything is denied to a client unless [`CLIENT_ROUTES`] lists it. To open a route, add one
//! row with its method, path and scope function; a handler that answers with data must then
//! narrow that data with the [`Principal`] extractor.

use std::convert::Infallible;

use axum::{
    Json,
    body::Body,
    extract::{FromRequestParts, MatchedPath, State},
    http::{HeaderMap, HeaderValue, Method, Request, StatusCode, header, request::Parts},
    middleware::Next,
    response::{IntoResponse, Response},
};
use busbar_db::repo::{ApiKey, Repo};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::task;

use crate::{AuthState, SessionClaims, api_key_expired, cli_authorized, cookie_claims};

/// A signed-in client: the API key row it logs in with, re-read on this request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClientSession {
    pub key_id: String,
    /// The key's `clientEmail`, else its name.
    pub email: String,
}

/// Who a dashboard request acts for.
///
/// Take it as a handler argument (`principal: Principal`) on every route listed in
/// [`CLIENT_ROUTES`]. On [`Principal::Client`], return and change only what belongs to
/// `key_id`; never match on anything the request itself says about the caller. A request that
/// carries no client session is [`Principal::Master`]: the owner, the CLI token or a dashboard
/// that requires no login, all of which the route's own gate has already admitted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Principal {
    Master,
    Client(ClientSession),
}

impl<S: Send + Sync> FromRequestParts<S> for Principal {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Infallible> {
        Ok(parts.extensions.get::<Self>().cloned().unwrap_or(Self::Master))
    }
}

/// May this client make this request (`path` as requested)? Runs before the handler, off the async
/// threads, so it can check ownership of an id in the path and answer the refusal itself.
pub type Scope = fn(&Repo, &ClientSession, &str) -> Result<(), Response>;

/// The route serves a client the same as anyone.
pub fn unscoped(_: &Repo, _: &ClientSession, _: &str) -> Result<(), Response> {
    Ok(())
}

/// Whether the client owns connection `id`: 404 for anyone else's, as for none at all.
pub fn owns_connection(repo: &Repo, session: &ClientSession, path: &str) -> Result<(), Response> {
    // `/api/{providers|connections|usage}/{id}[/...]`
    let id = path.split('/').nth(3).unwrap_or_default();
    let row = repo
        .get_provider_connection_by_id(id)
        .map_err(|_| refusal(StatusCode::INTERNAL_SERVER_ERROR, "connection lookup failed"))?;
    if row.is_some_and(|row| connection_owner(&row.data).as_deref() == Some(&session.key_id)) {
        Ok(())
    } else {
        Err(refusal(StatusCode::NOT_FOUND, "Connection not found"))
    }
}

/// The key id a connection belongs to (`providerSpecificData.ownerKeyId`), from its data blob.
pub fn connection_owner(data: &str) -> Option<String> {
    if !data.contains("ownerKeyId") {
        return None;
    }
    serde_json::from_str::<Value>(data)
        .ok()?
        .pointer("/providerSpecificData/ownerKeyId")?
        .as_str()
        .filter(|owner| !owner.is_empty())
        .map(str::to_owned)
}

pub struct ClientRoute {
    pub method: Method,
    /// The route as the router declares it: a `{name}` segment is a parameter.
    pub path: &'static str,
    pub scope: Scope,
}

const fn open(method: Method, path: &'static str) -> ClientRoute {
    ClientRoute { method, path, scope: unscoped }
}

const fn owned(method: Method, path: &'static str) -> ClientRoute {
    ClientRoute { method, path, scope: owns_connection }
}

/// Everything a client session may call that needs a session. A route marked [`open`] that
/// answers with data narrows it in its handler through [`Principal`].
pub const CLIENT_ROUTES: &[ClientRoute] = &[
    open(Method::GET, "/api/auth/status"),
    open(Method::POST, "/api/auth/logout"),
    open(Method::GET, "/api/version"),
    open(Method::GET, "/api/health"),
    open(Method::GET, "/api/providers"),
    open(Method::GET, "/api/providers/client"),
    open(Method::GET, "/api/providers/catalog"),
    open(Method::GET, "/api/connections"),
    open(Method::POST, "/api/providers"),
    open(Method::POST, "/api/connections"),
    open(Method::POST, "/api/providers/validate"),
    owned(Method::GET, "/api/providers/{id}"),
    owned(Method::PUT, "/api/providers/{id}"),
    owned(Method::DELETE, "/api/providers/{id}"),
    owned(Method::POST, "/api/providers/{id}/test"),
    owned(Method::GET, "/api/connections/{id}"),
    owned(Method::PUT, "/api/connections/{id}"),
    owned(Method::DELETE, "/api/connections/{id}"),
    owned(Method::POST, "/api/connections/{id}/test"),
    open(Method::GET, "/api/oauth/pkce/authorize"),
    open(Method::POST, "/api/oauth/pkce/exchange"),
    open(Method::GET, "/api/usage/stats"),
    open(Method::GET, "/api/usage/chart"),
    open(Method::GET, "/api/usage/history"),
    open(Method::GET, "/api/usage/providers"),
    open(Method::GET, "/api/usage/request-details"),
    owned(Method::GET, "/api/usage/{connection_id}"),
    owned(Method::GET, "/api/usage/{connection_id}/reset-credits"),
    owned(Method::POST, "/api/usage/{connection_id}/reset-credits/consume"),
    owned(Method::GET, "/api/usage/{connection_id}/claude-reset-credits"),
    owned(Method::POST, "/api/usage/{connection_id}/claude-reset-credits/consume"),
    open(Method::GET, "/api/settings"),
    open(Method::PATCH, "/api/settings"),
    open(Method::GET, "/api/models/disabled"),
    open(Method::POST, "/api/models/disabled"),
    open(Method::DELETE, "/api/models/disabled"),
    open(Method::PUT, "/api/models/disabled/{provider}"),
    open(Method::POST, "/api/playground/chat"),
    open(Method::POST, "/api/playground/image"),
    open(Method::POST, "/api/playground/tts"),
    open(Method::POST, "/api/playground/stt"),
    open(Method::POST, "/api/playground/embedding"),
    open(Method::POST, "/api/playground/video"),
    open(Method::GET, "/api/playground/video/{job}"),
    open(Method::GET, "/api/playground/models"),
];

/// Dashboard pages a client may open (each with its sub-paths).
const CLIENT_PAGES: [&str; 5] = [
    "/dashboard/providers",
    "/dashboard/playground",
    "/dashboard/usage",
    "/dashboard/quota",
    "/dashboard/token-saver",
];

pub(crate) fn client_page(path: &str) -> bool {
    CLIENT_PAGES.iter().any(|page| {
        path.strip_prefix(page)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    })
}

/// Routes that need no session at all, so a client cookie (live or dropped) changes nothing.
/// `/api/setup` and `/api/auth/reset-password` are absent on purpose: both can take over the
/// master password.
fn open_to_anyone(path: &str) -> bool {
    matches!(
        path,
        "/api/health"
            | "/api/auth/status"
            | "/api/auth/login"
            | "/api/auth/logout"
            | "/api/auth/oidc/start"
            | "/api/auth/oidc/callback"
            | "/api/auth/saml/start"
            | "/api/auth/saml/acs"
            | "/api/auth/saml/metadata"
            | "/api/version/status"
            | "/api/version/check"
    )
}

/// Whether the router route `matched` is the listed `pattern`. Parameters match only parameters,
/// so `/api/usage/{connection_id}` never covers `/api/usage/errors`.
fn route_matches(pattern: &str, matched: &str) -> bool {
    let mut actual = matched.split('/');
    pattern.split('/').all(|want| {
        actual.next().is_some_and(|got| {
            if want.starts_with('{') { got.starts_with('{') } else { want == got }
        })
    }) && actual.next().is_none()
}

/// Whether [`CLIENT_ROUTES`] lists the router route `matched`.
pub fn is_client_route(method: &Method, matched: &str) -> bool {
    CLIENT_ROUTES
        .iter()
        .any(|route| route.method == *method && route_matches(route.path, matched))
}

/// The claims of a well-signed, unexpired client cookie. Says nothing about the key yet.
pub(crate) fn client_claims(headers: &HeaderMap, state: &AuthState) -> Option<SessionClaims> {
    cookie_claims(headers, state).filter(|claims| claims.role == "client")
}

/// Ties a session to the key's secret, so rotating a leaked key ends the sessions it opened.
pub(crate) fn key_fingerprint(row: &ApiKey) -> String {
    let secret = row
        .lookup_hash
        .as_deref()
        .filter(|hash| !hash.is_empty())
        .unwrap_or(&row.key);
    hex::encode(Sha256::digest(secret.as_bytes()))
}

/// The client name of a key: `clientEmail`, else its name.
pub fn client_email(row: &ApiKey) -> String {
    row.extra
        .get("clientEmail")
        .and_then(Value::as_str)
        .filter(|email| !email.trim().is_empty())
        .or(row.name.as_deref())
        .unwrap_or_default()
        .trim()
        .to_owned()
}

/// Whether this key row may hold a session at all.
pub(crate) fn may_log_in(row: &ApiKey) -> bool {
    row.is_active == 1 && !api_key_expired(row) && row.refused_rule().is_none()
}

fn live_session(repo: &Repo, claims: &SessionClaims) -> Option<ClientSession> {
    let settings = repo.get_settings_raw().ok()?;
    let version = settings.get("tokenVersion").and_then(Value::as_i64).unwrap_or(0).max(0);
    if claims.token_version != version || claims.api_key_id.is_empty() {
        return None;
    }
    let row = repo.get_api_key_by_id(&claims.api_key_id).ok().flatten()?;
    // Busbar tokens carry no fingerprint.
    let current = claims.password_fingerprint.is_empty()
        || claims.password_fingerprint == key_fingerprint(&row);
    (current && may_log_in(&row)).then(|| ClientSession {
        email: client_email(&row),
        key_id: row.id,
    })
}

/// The client session of a request, re-reading the key row. `None` for every other caller and for
/// a client whose key was disabled, deleted, expired or rotated.
pub async fn client_session(headers: &HeaderMap, state: &AuthState) -> Option<ClientSession> {
    let claims = client_claims(headers, state)?;
    let repo = state.repo.clone();
    task::spawn_blocking(move || live_session(&repo, &claims))
        .await
        .ok()
        .flatten()
}

/// Busbar's `{"error": "..."}`, which its page code reads.
fn refusal(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({"error": message}))).into_response()
}

fn forbidden() -> Response {
    refusal(StatusCode::FORBIDDEN, "Forbidden: Master account required")
}

/// Applies the allowlist to a request with a client cookie. `Ok(true)`: an allowed client, run the
/// handler (its [`Principal`] is in the extensions). `Ok(false)`: not for this gate, carry on.
/// `Err`: the refusal.
pub(crate) async fn admit_client(
    state: &AuthState,
    request: &mut Request<Body>,
) -> Result<bool, Response> {
    let Some(claims) = client_claims(request.headers(), state) else {
        return Ok(false);
    };
    // The host's CLI token outranks whatever cookie the browser also sent.
    if cli_authorized(request.headers(), state) {
        return Ok(false);
    }
    let path = request.uri().path().to_owned();
    let matched = request.extensions().get::<MatchedPath>().map_or("", MatchedPath::as_str);
    let route = CLIENT_ROUTES
        .iter()
        .find(|route| route.method == *request.method() && route_matches(route.path, matched));
    let repo = state.repo.clone();
    let scope = route.map(|route| route.scope);
    let open = open_to_anyone(&path);
    let verdict = task::spawn_blocking(move || {
        let session = live_session(&repo, &claims)?;
        let allowed = scope.map(|scope| scope(&repo, &session, &path));
        Some((session, allowed))
    })
    .await
    .map_err(|_| forbidden())?;
    match verdict {
        Some((session, Some(Ok(())))) => {
            request.extensions_mut().insert(Principal::Client(session));
            Ok(true)
        }
        Some((_, Some(Err(refusal)))) => Err(refusal),
        _ if open => Ok(false),
        Some(_) => Err(forbidden()),
        None => {
            // The session is dropped: clear the cookie so the browser goes back to the login page.
            let mut response = refusal(
                StatusCode::UNAUTHORIZED,
                "Unauthorized: dashboard session required",
            );
            response.headers_mut().insert(
                header::SET_COOKIE,
                HeaderValue::from_static("auth_token=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0"),
            );
            Err(response)
        }
    }
}

/// [`admit_client`] as a layer, for route groups that no other auth gate covers.
pub async fn deny_clients(
    State(state): State<AuthState>,
    mut request: Request<Body>,
    next: Next,
) -> Response {
    match admit_client(&state, &mut request).await {
        Ok(_) => next.run(request).await,
        Err(refusal) => refusal,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_parameter_segment_matches_a_parameter_only() {
        assert!(route_matches("/api/providers/{id}", "/api/providers/{id}"));
        for path in ["/api/providers", "/api/providers/", "/api/providers/a", "/api/providers/{id}/b"] {
            assert!(!route_matches("/api/providers/{id}", path), "{path}");
        }
        assert!(client_page("/dashboard/usage/cache"));
        assert!(!client_page("/dashboard/usagex") && !client_page("/dashboard"));
    }
}
