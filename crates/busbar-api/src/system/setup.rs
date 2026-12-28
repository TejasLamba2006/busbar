use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant, SystemTime},
};

use axum::{
    Json,
    extract::{ConnectInfo, Extension, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use busbar_auth::{current_settings, session_cookie, sign_session, write_password_with};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::ApiState;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SetupRequest {
    password: Option<String>,
    #[serde(default)]
    skip_password: bool,
    #[serde(default = "default_advanced")]
    advanced_mode: bool,
}

fn default_advanced() -> bool {
    true
}

pub(super) async fn get_setup(
    State(state): State<ApiState>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
) -> Response {
    let settings = current_settings(&state.auth).await;
    let done = has_password(&settings)
        || state.auth.initial_password.is_some()
        || settings.get("requireLogin").and_then(Value::as_bool) == Some(false);
    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({"status": !done, "databaseType": "sqlite", "requestIsLocal": busbar_auth::is_local_caller(peer_addr(peer.as_ref()), &headers)})),
    )
        .into_response()
}

pub(super) async fn post_setup(
    State(state): State<ApiState>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let settings = current_settings(&state.auth).await;
    if has_password(&settings)
        || state.auth.initial_password.is_some()
        || settings.get("requireLogin").and_then(Value::as_bool) == Some(false)
    {
        return setup_error(
            StatusCode::FORBIDDEN,
            "Setup already completed or password path already chosen",
        );
    }
    // From a tunnel, a proxy or another host the caller needs proof: the CLI token.
    if !cli_token_sent(&state, &headers)
        && !busbar_auth::is_local_caller(peer_addr(peer.as_ref()), &headers)
    {
        return setup_error(
            StatusCode::FORBIDDEN,
            "Setup is only available from the local machine",
        );
    }
    let request = match serde_json::from_slice::<SetupRequest>(&body) {
        Ok(request) if body.len() <= 4096 => request,
        _ => return setup_error(StatusCode::BAD_REQUEST, "invalid JSON"),
    };

    // Personal mode hides the pages that only matter when someone else spends the quota. The list
    // only arranges the sidebar; the routes stay reachable.
    let mut updates = serde_json::Map::new();
    if !request.advanced_mode {
        updates.insert("navVisibility".into(), json!({"hidden": ["plans", "jailbreak"]}));
    }

    if request.skip_password {
        updates.insert("requireLogin".into(), Value::Bool(false));
        let repo = state.repo.clone();
        let result =
            tokio::task::spawn_blocking(move || repo.update_settings_raw(&updates)).await;
        if !matches!(result, Ok(Ok(()))) {
            return setup_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "failed to save setup settings",
            );
        }
        return signed_in(
            &state,
            &headers,
            json!({"success":true,"passwordSkipped":true}),
        )
        .await;
    }

    let password = request.password.unwrap_or_default().trim().to_owned();
    if password.len() < 8 {
        return setup_error(
            StatusCode::BAD_REQUEST,
            "Password must be at least 8 characters",
        );
    }
    if write_password_with(&state.auth, password, updates).await.is_err() {
        return setup_error(StatusCode::INTERNAL_SERVER_ERROR, "Failed to hash password");
    }
    signed_in(&state, &headers, json!({"success":true})).await
}

/// Answers `body` with a fresh session for the state the wizard just wrote, so the operator lands
/// in the dashboard they unlocked. The token carries the new epoch and password fingerprint.
async fn signed_in(state: &ApiState, headers: &HeaderMap, body: Value) -> Response {
    let settings = current_settings(&state.auth).await;
    let ttl = busbar_auth::session_ttl_from_settings(&settings);
    let token_version = settings
        .get("tokenVersion")
        .and_then(Value::as_i64)
        .unwrap_or_default();
    let password_hash = settings
        .get("password")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let Ok(token) = sign_session(
        &state.auth.jwt_secret,
        SystemTime::now(),
        ttl,
        token_version,
        password_hash,
    ) else {
        return setup_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to create session",
        );
    };
    let secure = headers
        .get(header::FORWARDED)
        .is_some_and(|v| v.to_str().unwrap_or_default().contains("proto=https"))
        || headers
            .get(header::REFERER)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.starts_with("https://"));
    let Ok(cookie) = axum::http::HeaderValue::from_str(&session_cookie(&token, ttl, secure)) else {
        return setup_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to create session",
        );
    };
    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, "no-store")],
        [(header::SET_COOKIE, cookie)],
        Json(body),
    )
        .into_response()
}

fn peer_addr(peer: Option<&Extension<ConnectInfo<SocketAddr>>>) -> Option<SocketAddr> {
    peer.map(|Extension(ConnectInfo(peer))| *peer)
}

fn cli_token_sent(state: &ApiState, headers: &HeaderMap) -> bool {
    headers
        .get(busbar_auth::CLI_TOKEN_HEADER)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|token| busbar_auth::valid_cli_token(token, &state.auth.cli_token))
}

/// What `Origin` does not show (checked by `is_local_caller`): the browser's cross-site verdict,
/// and a foreign `Referer`.
fn from_foreign_page(headers: &HeaderMap) -> bool {
    headers.get("sec-fetch-site").is_some_and(|site| site.as_bytes().eq_ignore_ascii_case(b"cross-site"))
        || headers.get(header::REFERER).is_some_and(|referer| {
            !referer
                .to_str()
                .ok()
                .and_then(|referer| url::Url::parse(referer).ok())
                .and_then(|url| url.host_str().map(str::to_owned))
                .is_some_and(|host| {
                    host == "localhost"
                        || host.trim_matches(['[', ']']).parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
                })
        })
}

const RESET_WINDOW: Duration = Duration::from_secs(600);
const RESET_LIMIT: usize = 3;
static RESET_HITS: LazyLock<Mutex<HashMap<String, Vec<Instant>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub(super) async fn reset_password(
    State(state): State<ApiState>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    raw_body: axum::body::Bytes,
) -> Response {
    let peer = peer.map(|Extension(ConnectInfo(peer))| peer);
    let Some(peer) = peer else {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"error":"Password reset is only available from localhost"})),
        )
            .into_response();
    };
    let peer_key = peer.ip().to_string();
    // Go counts the attempt before any other check, so a caller hammering the route is limited
    // whether or not it gets the body right.
    let limited = {
        let now = Instant::now();
        let mut buckets = RESET_HITS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if buckets.len() >= 1000 && !buckets.contains_key(&peer_key) {
            buckets.retain(|_, hits| {
                hits.iter()
                    .any(|hit| now.duration_since(*hit) < RESET_WINDOW)
            });
        }
        let hits = buckets.entry(peer_key).or_default();
        hits.retain(|hit| now.duration_since(*hit) < RESET_WINDOW);
        if hits.len() >= RESET_LIMIT {
            let remaining = RESET_WINDOW.saturating_sub(now.duration_since(hits[0]));
            Some((remaining.as_secs() + u64::from(remaining.subsec_nanos() > 0)).max(1))
        } else {
            hits.push(now);
            None
        }
    };
    if let Some(retry_after) = limited {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            [(header::RETRY_AFTER, retry_after.to_string())],
            Json(json!({"error":"Too many password reset attempts. Try again later."})),
        )
            .into_response();
    }
    // As Busbar: the CLI token, or the signed-in owner at this machine.
    if !cli_token_sent(&state, &headers)
        && !(busbar_auth::is_local_caller(Some(peer), &headers)
            && !from_foreign_page(&headers)
            && busbar_auth::current_session(headers.clone(), &state.auth).await)
    {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"error":"Password reset needs the CLI token, or your signed-in session on localhost"})),
        )
            .into_response();
    }
    let body = serde_json::from_slice::<ResetRequest>(&raw_body.slice(..raw_body.len().min(4096)));
    if !matches!(body, Ok(ResetRequest { confirm: true })) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"Password reset requires explicit confirmation: POST {\\\"confirm\\\":true}"})),
        )
            .into_response();
    }
    let repo = state.repo.clone();
    let changed = tokio::task::spawn_blocking(move || {
        let mut settings = repo.get_settings_raw()?;
        settings.insert("password".into(), Value::String(String::new()));
        let version = settings
            .get("tokenVersion")
            .and_then(Value::as_i64)
            .unwrap_or_default()
            + 1;
        settings.insert("tokenVersion".into(), Value::from(version));
        repo.update_settings_raw(&settings)
    })
    .await;
    if !matches!(changed, Ok(Ok(()))) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":"failed to reset password"})),
        )
            .into_response();
    }
    (StatusCode::OK, Json(json!({"success":true}))).into_response()
}

#[derive(Deserialize)]
pub(super) struct ResetRequest {
    confirm: bool,
}

fn has_password(settings: &serde_json::Map<String, Value>) -> bool {
    settings
        .get("password")
        .and_then(Value::as_str)
        .is_some_and(|value| !value.is_empty())
}

fn setup_error(status: StatusCode, error: &str) -> Response {
    (
        status,
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({"success":false,"error":error})),
    )
        .into_response()
}
