use std::time::SystemTime;

use axum::{
    extract::FromRef,
    body::{Body, to_bytes},
    http::{HeaderValue, Request, StatusCode, header},
    response::{IntoResponse, Response},
};
use nr_auth::{
    LoginRequest, current_settings, session_cookie, sign_session, verify_password,
    write_password,
};
use rust_embed::RustEmbed;
use serde_json::{Value, json};

use crate::AppState;

#[derive(RustEmbed)]
#[folder = "../../web/"]
#[include = "dist/**"]
struct Dashboard;

struct JsonBody(&'static str);
impl IntoResponse for JsonBody {
    fn into_response(self) -> Response {
        (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "application/json")],
            self.0,
        )
            .into_response()
    }
}

pub(crate) async fn health_with_state(
    axum::extract::State(state): axum::extract::State<AppState>,
) -> Response {
    let draining = state.draining.load(std::sync::atomic::Ordering::SeqCst);
    if !draining {
        crate::jobs::stall::observe_slow_lag();
    }
    let (status, body) = if draining {
        (StatusCode::SERVICE_UNAVAILABLE, serde_json::json!({"status":"draining"}))
    } else {
        (
            StatusCode::OK,
            serde_json::json!({"status":"ok","stall":crate::jobs::stall_payload()}),
        )
    };
    (
        status,
        [
            (header::CONTENT_TYPE, "application/json"),
            (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*"),
        ],
        serde_json::to_vec(&body).expect("health payload serializes"),
    )
        .into_response()
}

pub(crate) async fn hello() -> impl IntoResponse {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json")],
        r#"{"status":"ok","message":"hello"}"#,
    )
}

pub(crate) async fn login(
    axum::extract::State(state): axum::extract::State<AppState>,
    request: Request<Body>,
) -> Response {
    let audit_context = nr_api::admin::audit_record::context(&request);
    let ip = nr_auth::login_client_ip(&request);
    let request_is_local = nr_auth::is_local_request(&request);
    let (parts, body) = request.into_parts();
    let headers = parts.headers;
    if let Some(retry) = nr_auth::login_locked(&ip, SystemTime::now()) {
        return login_locked_response(retry);
    }
    let bytes = match to_bytes(body, 1024 * 1024).await {
        Ok(value) => value,
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                JsonBody(r#"{"error":"failed to read body"}"#),
            )
                .into_response();
        }
    };
    // Go decodes into a struct with zero defaults, so `{}` is a wrong password (401), not bad JSON.
    let lenient = serde_json::from_slice::<Value>(&bytes).map(|mut value| {
        if let Value::Object(map) = &mut value {
            map.entry("password").or_insert_with(|| json!(""));
        }
        value
    });
    let payload: LoginRequest = match lenient.and_then(serde_json::from_value) {
        Ok(value) => value,
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                JsonBody(r#"{"error":"invalid JSON"}"#),
            )
                .into_response();
        }
    };
    let gate_settings = current_settings(&state.auth).await;
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    if nr_auth::tunnel_login_blocked(host, &gate_settings) {
        return (
            StatusCode::FORBIDDEN,
            axum::Json(json!({"error":"Dashboard access via tunnel is disabled"})),
        )
            .into_response();
    }
    if let Some(message) = sso_password_disabled(&gate_settings) {
        return (StatusCode::FORBIDDEN, axum::Json(json!({"error":message}))).into_response();
    }
    if !verify_password(&state.auth, &payload.password)
        .await
        .unwrap_or(false)
    {
        let remaining = nr_auth::record_login_failure(&ip, SystemTime::now());
        let api_state = nr_api::ApiState::from_ref(&state);
        if let Some(retry) = nr_auth::login_locked(&ip, SystemTime::now()) {
            nr_api::admin::audit_record::record_auth(&api_state, audit_context, "auth.login", StatusCode::TOO_MANY_REQUESTS.as_u16(), None, "/api/auth/login");
            return login_locked_response(retry);
        }
        nr_api::admin::audit_record::record_auth(&api_state, audit_context.clone(), "auth.login", StatusCode::UNAUTHORIZED.as_u16(), None, "/api/auth/login");
        return (
            StatusCode::UNAUTHORIZED,
            [(header::CACHE_CONTROL, "no-store")],
            axum::Json(json!({"error":format!("Invalid password. {remaining} attempt(s) left before lockout."),"remainingBeforeLock":remaining})),
        )
            .into_response();
    }
    nr_auth::record_login_success(&ip);
    if !payload.new_password.is_empty() {
        if payload.new_password.len() < 8 {
            return (
                StatusCode::BAD_REQUEST,
                JsonBody(r#"{"success":false,"error":"Password must be at least 8 characters"}"#),
            )
                .into_response();
        }
        if write_password(&state.auth, payload.new_password)
            .await
            .is_err()
        {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    } else if !gate_settings
        .get("password")
        .and_then(Value::as_str)
        .is_some_and(|hash| !hash.is_empty())
        && state.auth.initial_password.is_none()
        && !request_is_local
    {
        return (
            StatusCode::FORBIDDEN,
            [(header::CACHE_CONTROL, "no-store")],
            JsonBody(r#"{"success":false,"error":"Default password must be changed before remote access. Change it from the local machine (or set INITIAL_PASSWORD).","mustChangePassword":true}"#),
        )
            .into_response();
    }
    // The second factor comes last: no session is issued until the code passes, and a miss counts
    // toward the lockout.
    let totp = nr_auth::totp_config(&state.auth).await;
    if totp.enabled && !nr_auth::verify_totp_login(&state.auth, &payload.totp_code).await {
        let remaining = nr_auth::record_login_failure(&ip, SystemTime::now());
        nr_api::admin::audit_record::record_auth(&nr_api::ApiState::from_ref(&state), audit_context, "auth.login", StatusCode::UNAUTHORIZED.as_u16(), None, "/api/auth/login");
        return (
            StatusCode::UNAUTHORIZED,
            [(header::CACHE_CONTROL, "no-store")],
            axum::Json(json!({"error":format!("Invalid authenticator code. {remaining} attempt(s) left before lockout."),"remainingBeforeLock":remaining,"totpRequired":true})),
        )
            .into_response();
    }
    let settings = current_settings(&state.auth).await;
    let ttl = nr_auth::session_ttl_from_settings(&settings);
    let password = settings
        .get("password")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let token_version = settings
        .get("tokenVersion")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let token = match sign_session(
        &state.auth.jwt_secret,
        SystemTime::now(),
        ttl,
        token_version,
        password,
    ) {
        Ok(token) => token,
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    let secure = headers
        .get("x-forwarded-proto")
        .is_some_and(|value| value.as_bytes().eq_ignore_ascii_case(b"https"))
        || std::env::var("AUTH_COOKIE_SECURE")
            .is_ok_and(|value| value.eq_ignore_ascii_case("true"));
    let mut response = (
        StatusCode::OK,
        JsonBody(r#"{"success":true,"mustChangePassword":false}"#),
    )
        .into_response();
    if let Ok(value) = HeaderValue::from_str(&session_cookie(&token, ttl, secure)) {
        response.headers_mut().insert(header::SET_COOKIE, value);
    }
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    nr_api::admin::audit_record::record_auth(&nr_api::ApiState::from_ref(&state), audit_context, "auth.login", StatusCode::OK.as_u16(), Some(&token), "/api/auth/login");
    response
}

/// The 429 a locked login bucket answers with: the wait in `Retry-After` and in the body, plus how
/// the operator can recover.
fn login_locked_response(retry: u64) -> Response {
    const RESET_HINT: &str = "Forgot password? Reset to default via 9router-go CLI → Settings → Reset Password to Default.";
    (
        StatusCode::TOO_MANY_REQUESTS,
        [
            (
                header::RETRY_AFTER,
                HeaderValue::from_str(&retry.to_string())
                    .unwrap_or_else(|_| HeaderValue::from_static("30")),
            ),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
        ],
        axum::Json(json!({"error":format!("Too many failed attempts. Try again in {retry}s. {RESET_HINT}"),"retryAfter":retry,"resetHint":RESET_HINT})),
    )
        .into_response()
}

fn setting_text<'a>(settings: &'a serde_json::Map<String, Value>, key: &str) -> &'a str {
    settings.get(key).and_then(Value::as_str).unwrap_or_default().trim()
}

/// Issuer, client id and client secret must all be present.
fn oidc_configured(settings: &serde_json::Map<String, Value>) -> bool {
    !setting_text(settings, "oidcIssuerUrl").trim_end_matches('/').is_empty()
        && !setting_text(settings, "oidcClientId").is_empty()
        && !setting_text(settings, "oidcClientSecret").is_empty()
}

/// Entry point and IdP certificate must both be present.
fn saml_configured(settings: &serde_json::Map<String, Value>) -> bool {
    !setting_text(settings, "samlEntryPoint").is_empty() && !setting_text(settings, "samlCert").is_empty()
}

/// The SSO-only gate: with an SSO auth mode and its IdP configured, password login is refused.
fn sso_password_disabled(settings: &serde_json::Map<String, Value>) -> Option<&'static str> {
    let mode = settings.get("authMode").and_then(Value::as_str).unwrap_or_default();
    if !matches!(mode, "sso" | "saml" | "oidc") {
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

pub(crate) async fn totp_status(
    axum::extract::State(state): axum::extract::State<AppState>,
) -> Response {
    let config = nr_auth::totp_config(&state.auth).await;
    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, "no-store")],
        axum::Json(json!({"enabled":config.enabled,"backupCodesRemaining":config.backup_hashes.len(),"hasPendingSetup":!config.pending_secret.is_empty()})),
    )
        .into_response()
}

pub(crate) async fn totp_post(
    axum::extract::State(state): axum::extract::State<AppState>,
    request: Request<Body>,
) -> Response {
    let bytes = match to_bytes(request.into_body(), 64 * 1024).await {
        Ok(value) => value,
        Err(_) => return StatusCode::BAD_REQUEST.into_response(),
    };
    let action = match serde_json::from_slice::<nr_auth::TotpAction>(&bytes) {
        Ok(value) => value,
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                axum::Json(json!({"error":"invalid JSON"})),
            )
                .into_response();
        }
    };
    nr_auth::handle_totp(state.auth, action).await
}

pub(crate) async fn logout(
    axum::extract::State(state): axum::extract::State<AppState>,
    request: Request<Body>,
) -> Response {
    let audit_context = nr_api::admin::audit_record::context(&request);
    nr_api::admin::audit_record::record_auth(&nr_api::ApiState::from_ref(&state), audit_context, "auth.logout", StatusCode::OK.as_u16(), None, "/api/auth/logout");
    (
        StatusCode::OK,
        [
            (
                header::SET_COOKIE,
                HeaderValue::from_static("auth_token=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0"),
            ),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
        ],
        JsonBody(r#"{"success":true}"#),
    )
        .into_response()
}

pub(crate) async fn auth_status(
    axum::extract::State(state): axum::extract::State<AppState>,
    request: Request<Body>,
) -> Response {
    let (parts, _body) = request.into_parts();
    let headers = parts.headers;
    let local = parts
        .extensions
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .is_some_and(|peer| peer.0.ip().is_loopback());
    let settings = current_settings(&state.auth).await;
    let require_login = settings
        .get("requireLogin")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let claims = nr_auth::session_claims(&headers, &state.auth);
    let session_valid = nr_auth::current_session(headers.clone(), &state.auth).await;
    let oidc_login = claims.as_ref().is_some_and(|claims| claims.oidc_login);
    let saml_login = claims.as_ref().is_some_and(|claims| claims.saml_login);
    let display_name = claims
        .as_ref()
        .and_then(|claims| claims.display_name.as_deref())
        .unwrap_or("Password user");
    let login_method = if oidc_login {
        "OIDC"
    } else if saml_login {
        "SAML"
    } else {
        "Password"
    };
    let label = |key: &str, fallback: &'static str| {
        settings
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(fallback)
            .to_owned()
    };
    let status = json!({ "oidcLoginLabel": label("oidcLoginLabel", "Sign in with OIDC"), "samlLoginLabel": label("samlLoginLabel", "Sign in with SAML SSO"), "requireLogin": require_login, "authMode": settings.get("authMode").and_then(Value::as_str).unwrap_or("password"), "ssoType":settings.get("ssoType").and_then(Value::as_str).unwrap_or("oidc"), "oidcConfigured":oidc_configured(&settings),"samlConfigured":saml_configured(&settings),"hasPassword":settings.get("password").and_then(Value::as_str).is_some_and(|value|!value.is_empty()),"requestIsLocal":local,"initialPasswordSet":state.auth.initial_password.is_some(),"displayName":display_name,"loginMethod":login_method,"authenticated":session_valid,"oidcLogin":oidc_login,"samlLogin":saml_login,"oidcName":claims.as_ref().and_then(|claims|claims.display_name.as_deref()),"oidcEmail":claims.as_ref().and_then(|claims|claims.email.as_deref()),"samlName":claims.as_ref().and_then(|claims|claims.display_name.as_deref()),"samlEmail":claims.as_ref().and_then(|claims|claims.email.as_deref()),"appName":settings.get("appName").and_then(Value::as_str).unwrap_or(""),"appTagline":settings.get("appTagline").and_then(Value::as_str).unwrap_or(""),"loginLogo":settings.get("loginLogo").and_then(Value::as_str).unwrap_or("") });
    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, "no-store")],
        axum::Json(status),
    )
        .into_response()
}

pub(crate) async fn require_login_status(
    axum::extract::State(state): axum::extract::State<AppState>,
    request: Request<Body>,
) -> Response {
    let (parts, _body) = request.into_parts();
    let headers = parts.headers;
    let settings = current_settings(&state.auth).await;
    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, "no-store")],
        axum::Json(json!({"requireLogin":settings.get("requireLogin").and_then(Value::as_bool).unwrap_or(true),"tunnelDashboardAccess":settings.get("tunnelDashboardAccess").and_then(Value::as_bool).unwrap_or(true),"tunnelUrl":settings.get("tunnelUrl").and_then(Value::as_str).unwrap_or(""),"tailscaleUrl":settings.get("tailscaleUrl").and_then(Value::as_str).unwrap_or(""),"authenticated":nr_auth::current_session(headers,&state.auth).await})),
    )
        .into_response()
}

pub(crate) async fn static_asset(uri: axum::http::Uri, headers: axum::http::HeaderMap) -> Response {
    if Dashboard::get("dist/index.html").is_some() {
        return crate::dist::serve(
            &|name| Dashboard::get(&format!("dist/{name}")).map(|file| file.data),
            uri.path(),
            &headers,
        );
    }
    let mut response=(StatusCode::SERVICE_UNAVAILABLE, "<!doctype html><html><head><title>9Router dashboard unavailable</title></head><body><h1>Dashboard assets unavailable</h1><p>Build the dashboard with <code>cd web &amp;&amp; bun run build</code>, then restart rs-router.</p></body></html>").into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    response
        .headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from_static("60"));
    response
}

pub fn dashboard_page_routes(state: AppState) -> axum::Router<AppState> {
    use axum::{middleware, routing::get};
    axum::Router::new()
        .route("/dashboard", get(static_asset))
        .route("/dashboard/{*path}", get(static_asset))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            crate::middleware::dashboard_page_gate,
        ))
}
