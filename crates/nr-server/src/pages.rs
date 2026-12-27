use std::{borrow::Cow, time::SystemTime};

use axum::{
    extract::FromRef,
    body::{Body, to_bytes},
    http::{HeaderValue, Request, StatusCode, header},
    response::{IntoResponse, Response},
};
use nr_auth::{
    LoginRequest, current_settings, session_cookie, sign_session, verify_password,
    write_password, oidc_configured, saml_configured, sso_password_disabled,
};
use nr_api::admin::audit_record::ClientActor;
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
    let attempt = Attempt {
        state: &state,
        audit: audit_context,
        ip,
        secure: is_secure(&headers),
    };
    // Held until this handler returns: parallel requests cannot outrun the failure count.
    let _slot = match nr_auth::reserve_login(&attempt.ip) {
        Ok(slot) => slot,
        Err(retry) => return login_locked_response(retry),
    };
    // SSO-only mode turns the master password off; a client still signs in with its key.
    let sso = sso_password_disabled(&gate_settings);
    let signup = payload.mode == "signup";
    let as_client = payload.mode == "client" && !payload.email.trim().is_empty();
    if signup && let Some(message) = sso {
        return (StatusCode::FORBIDDEN, axum::Json(json!({"error":message}))).into_response();
    }
    let master_password = if signup {
        &payload.master_password
    } else {
        &payload.password
    };
    let is_master = !as_client
        && sso.is_none()
        && verify_password(&state.auth, master_password)
            .await
            .unwrap_or(false);
    if signup && !is_master {
        return attempt.refused("Only Master password can create client accounts.");
    }
    if !is_master {
        let Some(key) =
            nr_auth::authenticate_client_key(&state.auth, &payload.email, &payload.password).await
        else {
            let client = as_client || !payload.email.trim().is_empty();
            let response = attempt.refused(if client {
                "Invalid credentials."
            } else {
                "Invalid password."
            });
            // Without an email this was a password login, which SSO-only mode refuses.
            return match sso {
                Some(message) if !client && response.status() == StatusCode::UNAUTHORIZED => (
                    StatusCode::FORBIDDEN,
                    axum::Json(json!({"error":message})),
                )
                    .into_response(),
                _ => response,
            };
        };
        // The failure count stays: a key holder must not be able to reset the bucket between
        // guesses at the master password.
        return attempt.client_session(&key, "Client signed in", None).await;
    }

    // Before `newPassword`, or choosing one would claim the install from anywhere.
    if !request_is_local && nr_auth::default_password_in_use(&state.auth, &gate_settings) {
        return (
            StatusCode::FORBIDDEN,
            [(header::CACHE_CONTROL, "no-store")],
            JsonBody(r#"{"success":false,"error":"Default password must be changed before remote access. Change it from the local machine (or set INITIAL_PASSWORD).","mustChangePassword":true}"#),
        )
            .into_response();
    }
    if !payload.new_password.is_empty() && !signup && payload.new_password.len() < 8 {
        return (
            StatusCode::BAD_REQUEST,
            JsonBody(r#"{"success":false,"error":"Password must be at least 8 characters"}"#),
        )
            .into_response();
    }
    // The second factor comes last: no session is issued and no password changes until the code
    // passes, and a miss counts toward the lockout.
    let totp = nr_auth::totp_config(&state.auth).await;
    if totp.enabled && !nr_auth::verify_totp_login(&state.auth, &payload.totp_code).await {
        return attempt.refused_totp();
    }
    nr_auth::record_login_success(&attempt.ip);
    if signup {
        return attempt.signup(&payload).await;
    }
    if !payload.new_password.is_empty()
        && write_password(&state.auth, payload.new_password).await.is_err()
    {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    attempt.master_session().await
}

fn is_secure(headers: &axum::http::HeaderMap) -> bool {
    headers
        .get("x-forwarded-proto")
        .is_some_and(|value| value.as_bytes().eq_ignore_ascii_case(b"https"))
        || std::env::var("AUTH_COOKIE_SECURE").is_ok_and(|value| value.eq_ignore_ascii_case("true"))
}

/// Busbar's signup email shape, `^[^\s@]+@[^\s@]+\.[^\s@]+$`.
fn valid_email(email: &str) -> bool {
    !email.contains(char::is_whitespace)
        && email.split_once('@').is_some_and(|(name, domain)| {
            !name.is_empty()
                && !domain.contains('@')
                && domain
                    .match_indices('.')
                    .any(|(at, _)| at > 0 && at + 1 < domain.len())
        })
}

/// One login request after its body was read.
struct Attempt<'a> {
    state: &'a AppState,
    audit: nr_api::admin::audit_record::RequestContext,
    ip: String,
    secure: bool,
}

impl Attempt<'_> {
    fn record(&self, status: StatusCode, token: Option<&str>, client: Option<ClientActor<'_>>) {
        nr_api::admin::audit_record::record_auth(
            &nr_api::ApiState::from_ref(self.state),
            self.audit.clone(),
            "auth.login",
            status.as_u16(),
            token,
            "/api/auth/login",
            client,
        );
    }

    /// Counts a failure toward the lockout all login modes share.
    fn refused(&self, message: &str) -> Response {
        let remaining = nr_auth::record_login_failure(&self.ip, SystemTime::now());
        if let Some(retry) = nr_auth::login_locked(&self.ip, SystemTime::now()) {
            self.record(StatusCode::TOO_MANY_REQUESTS, None, None);
            return login_locked_response(retry);
        }
        self.record(StatusCode::UNAUTHORIZED, None, None);
        (
            StatusCode::UNAUTHORIZED,
            [(header::CACHE_CONTROL, "no-store")],
            axum::Json(json!({"error":format!("{message} {remaining} attempt(s) left before lockout."),"remainingBeforeLock":remaining})),
        )
            .into_response()
    }

    /// A refusal that tells the page to ask for the authenticator code.
    fn refused_totp(&self) -> Response {
        let remaining = nr_auth::record_login_failure(&self.ip, SystemTime::now());
        self.record(StatusCode::UNAUTHORIZED, None, None);
        (
            StatusCode::UNAUTHORIZED,
            [(header::CACHE_CONTROL, "no-store")],
            axum::Json(json!({"error":format!("Invalid authenticator code. {remaining} attempt(s) left before lockout."),"remainingBeforeLock":remaining,"totpRequired":true})),
        )
            .into_response()
    }

    async fn session_settings(&self) -> (std::time::Duration, i64, String) {
        let settings = current_settings(&self.state.auth).await;
        (
            nr_auth::session_ttl_from_settings(&settings),
            settings.get("tokenVersion").and_then(Value::as_i64).unwrap_or(0),
            settings
                .get("password")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
        )
    }

    fn signed_in(&self, token: &str, ttl: std::time::Duration, body: Value) -> Response {
        let mut response = (
            StatusCode::OK,
            [(header::CACHE_CONTROL, "no-store")],
            axum::Json(body),
        )
            .into_response();
        if let Ok(value) = HeaderValue::from_str(&session_cookie(token, ttl, self.secure)) {
            response.headers_mut().insert(header::SET_COOKIE, value);
        }
        response
    }

    async fn master_session(&self) -> Response {
        let (ttl, version, password) = self.session_settings().await;
        let Ok(token) = sign_session(
            &self.state.auth.jwt_secret,
            SystemTime::now(),
            ttl,
            version,
            &password,
        ) else {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        };
        self.record(StatusCode::OK, Some(&token), None);
        self.signed_in(
            &token,
            ttl,
            json!({"success":true,"role":"master","mustChangePassword":false}),
        )
    }

    /// `new_key` is the plaintext of a key made by this request; it is never shown again.
    async fn client_session(
        &self,
        key: &nr_db::repo::ApiKey,
        summary: &'static str,
        new_key: Option<String>,
    ) -> Response {
        let (ttl, version, _) = self.session_settings().await;
        let Ok(token) = nr_auth::sign_client_session(
            &self.state.auth.jwt_secret,
            SystemTime::now(),
            ttl,
            version,
            key,
        ) else {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        };
        let email = nr_auth::client_routes::client_email(key);
        self.record(StatusCode::OK, Some(&token), Some(ClientActor { email: &email, summary }));
        let mut body = json!({"success":true,"role":"client","clientEmail":email,"mustChangePassword":false});
        if let Some(new_key) = new_key {
            body["apiKey"] = new_key.into();
        }
        self.signed_in(&token, ttl, body)
    }

    async fn signup(&self, payload: &LoginRequest) -> Response {
        let email = payload.client_email.trim().to_lowercase();
        if !valid_email(&email) {
            return (
                StatusCode::BAD_REQUEST,
                JsonBody(r#"{"error":"A valid client email is required."}"#),
            )
                .into_response();
        }
        let name = payload.key_name.trim();
        let params = nr_api::admin::keys::new_key_params(Some(
            if name.is_empty() { &email } else { name }.to_owned(),
        ));
        let (id, secret) = (params.id.clone(), params.key.clone());
        let repo = self.state.repo.clone();
        let rules = nr_db::repo::KeyRules {
            client_email: Some(Some(email)),
            ..Default::default()
        };
        let created = tokio::task::spawn_blocking(move || {
            repo.create_api_key_with_rules(params, &rules)?;
            repo.get_api_key_by_id(&id)
        })
        .await;
        let Ok(Ok(Some(key))) = created else {
            tracing::error!("client signup could not create the API key");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        };
        self.client_session(&key, "Client account created and signed in", Some(secret))
            .await
    }
}

/// The 429 a locked login bucket answers with: the wait in `Retry-After` and in the body, plus how
/// the operator can recover.
fn login_locked_response(retry: u64) -> Response {
    let cli = if nr_core::config::is_busbar() { "Busbar" } else { "9router-go" };
    let reset_hint = format!("Forgot password? Reset to default via {cli} CLI → Settings → Reset Password to Default.");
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
        axum::Json(json!({"error":format!("Too many failed attempts. Try again in {retry}s. {reset_hint}"),"retryAfter":retry,"resetHint":reset_hint})),
    )
        .into_response()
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
    nr_api::admin::audit_record::record_auth(&nr_api::ApiState::from_ref(&state), audit_context, "auth.logout", StatusCode::OK.as_u16(), None, "/api/auth/logout", None);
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
    let peer = parts
        .extensions
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|peer| peer.0);
    let local = nr_auth::is_local_caller(peer, &headers);
    let settings = current_settings(&state.auth).await;
    let require_login = settings
        .get("requireLogin")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let client = nr_auth::client_routes::client_session(&headers, &state.auth).await;
    let claims = nr_auth::current_session_claims(&headers, &state.auth).await;
    let session_valid = claims.is_some() || client.is_some();
    let role = match (&client, &claims) {
        (Some(_), _) => Some("client"),
        (None, Some(_)) => Some("master"),
        (None, None) => None,
    };
    let oidc_login = claims.as_ref().is_some_and(|claims| claims.oidc_login);
    let saml_login = claims.as_ref().is_some_and(|claims| claims.saml_login);
    let display_name = client
        .as_ref()
        .map(|client| client.email.as_str())
        .or_else(|| claims.as_ref().and_then(|claims| claims.display_name.as_deref()))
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
    let status = json!({ "oidcLoginLabel": label("oidcLoginLabel", "Sign in with OIDC"), "samlLoginLabel": label("samlLoginLabel", "Sign in with SAML SSO"), "requireLogin": require_login, "authMode": settings.get("authMode").and_then(Value::as_str).unwrap_or("password"), "ssoType":settings.get("ssoType").and_then(Value::as_str).unwrap_or("oidc"), "oidcConfigured":oidc_configured(&settings),"samlConfigured":saml_configured(&settings),"hasPassword":settings.get("password").and_then(Value::as_str).is_some_and(|value|!value.is_empty()),"requestIsLocal":local,"initialPasswordSet":state.auth.initial_password.is_some(),"displayName":display_name,"loginMethod":login_method,"authenticated":session_valid,"oidcLogin":oidc_login,"samlLogin":saml_login,"oidcName":claims.as_ref().and_then(|claims|claims.display_name.as_deref()),"oidcEmail":claims.as_ref().and_then(|claims|claims.email.as_deref()),"samlName":claims.as_ref().and_then(|claims|claims.display_name.as_deref()),"samlEmail":claims.as_ref().and_then(|claims|claims.email.as_deref()),"appName":settings.get("appName").and_then(Value::as_str).unwrap_or(""),"appTagline":settings.get("appTagline").and_then(Value::as_str).unwrap_or(""),"loginLogo":settings.get("loginLogo").and_then(Value::as_str).unwrap_or(""),"role":role,"clientEmail":client.as_ref().map(|client| &client.email),"apiKeyId":client.as_ref().map(|client| &client.key_id) });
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
    let client = nr_auth::client_routes::client_session(&headers, &state.auth).await;
    let authenticated = client.is_some() || nr_auth::current_session(headers, &state.auth).await;
    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, "no-store")],
        axum::Json(json!({"clientEmail":client.map(|client| client.email),"requireLogin":settings.get("requireLogin").and_then(Value::as_bool).unwrap_or(true),"tunnelDashboardAccess":settings.get("tunnelDashboardAccess").and_then(Value::as_bool).unwrap_or(true),"tunnelUrl":settings.get("tunnelUrl").and_then(Value::as_str).unwrap_or(""),"tailscaleUrl":settings.get("tailscaleUrl").and_then(Value::as_str).unwrap_or(""),"authenticated":authenticated})),
    )
        .into_response()
}

pub(crate) async fn static_asset(uri: axum::http::Uri, headers: axum::http::HeaderMap) -> Response {
    if Dashboard::get("dist/index.html").is_some() {
        let busbar = nr_core::config::is_busbar();
        return crate::dist::serve(
            &|name| {
                branded_asset(busbar, name, &|name| {
                    Dashboard::get(&format!("dist/{name}")).map(|file| file.data)
                })
            },
            uri.path(),
            &headers,
        );
    }
    let page = assets_missing_page(nr_core::config::is_busbar());
    let mut response = (StatusCode::SERVICE_UNAVAILABLE, page).into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    response
        .headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from_static("60"));
    response
}

/// Served when the binary carries no dashboard build.
fn assets_missing_page(busbar: bool) -> &'static str {
    if busbar {
        "<!doctype html><html><head><title>Busbar dashboard unavailable</title></head><body><h1>Dashboard assets unavailable</h1><p>Reinstall with <code>npm install -g busbar-ai@next</code>, then run <code>busbar restart</code>.</p></body></html>"
    } else {
        "<!doctype html><html><head><title>9Router dashboard unavailable</title></head><body><h1>Dashboard assets unavailable</h1><p>Build the dashboard with <code>cd web &amp;&amp; bun run build</code>, then restart rs-router.</p></body></html>"
    }
}

/// The bundle is built as 9router-go. Running as Busbar, the same build serves Busbar's name,
/// logo and web manifest; a user's own branding (settings) still replaces them in the page.
fn branded_asset(
    busbar: bool,
    name: &str,
    lookup: &dyn Fn(&str) -> Option<Cow<'static, [u8]>>,
) -> Option<Cow<'static, [u8]>> {
    if !busbar {
        return lookup(name);
    }
    let plain = name
        .strip_suffix(".br")
        .or_else(|| name.strip_suffix(".gz"))
        .unwrap_or(name);
    let replacement = match plain {
        "favicon.svg" => "busbar/favicon.svg",
        "favicon.ico" => "busbar/favicon.ico",
        "icons/icon-192.png" => "busbar/apple-touch-icon.png",
        "manifest.webmanifest" | "manifest.json" => "busbar/manifest.webmanifest",
        "index.html" => "index.html",
        _ => return lookup(name),
    };
    // The precompressed siblings still hold the unbranded files.
    if plain != name {
        return None;
    }
    let data = lookup(replacement)?;
    if plain != "index.html" {
        return Some(data);
    }
    let page = String::from_utf8_lossy(&data)
        .replace("9router-go - High-Throughput AI Gateway", "Busbar: AI Infrastructure Management")
        .replace("9router-go", "Busbar");
    Some(Cow::Owned(page.into_bytes()))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_missing_assets_page_names_the_running_product() {
        let busbar = assets_missing_page(true);
        assert!(busbar.contains("busbar restart") && !busbar.contains("9Router") && !busbar.contains("rs-router"));
        assert!(assets_missing_page(false).contains("restart rs-router"));
    }

    #[test]
    fn busbar_serves_its_own_name_logo_and_manifest() {
        let bundle = |name: &str| -> Option<Cow<'static, [u8]>> {
            Some(Cow::Owned(match name {
                "index.html" => b"<title>9router-go - High-Throughput AI Gateway</title><meta content=\"9router-go\">".to_vec(),
                other => other.as_bytes().to_vec(),
            }))
        };
        let get = |busbar, name| {
            branded_asset(busbar, name, &bundle).map(|data| String::from_utf8(data.into_owned()).unwrap())
        };
        assert_eq!(
            get(true, "index.html").unwrap(),
            "<title>Busbar: AI Infrastructure Management</title><meta content=\"Busbar\">"
        );
        assert_eq!(get(true, "favicon.svg").unwrap(), "busbar/favicon.svg");
        assert_eq!(get(true, "manifest.json").unwrap(), "busbar/manifest.webmanifest");
        assert_eq!(get(true, "index.html.br"), None);
        assert_eq!(get(true, "assets/app.js.br").unwrap(), "assets/app.js.br");
        assert_eq!(get(false, "favicon.svg").unwrap(), "favicon.svg");
    }
}
