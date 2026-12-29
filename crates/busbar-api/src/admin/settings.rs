use crate::ApiState;
use busbar_auth::client_routes::{ClientSession, Principal};
use busbar_chat::token_saver::{CLIENT_SAVER_KEYS, key_saver_settings};
use axum::{
    Json, Router,
    body::to_bytes,
    extract::State,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, put},
};
use serde_json::{Map, Value, json};
use std::time::SystemTime;

use super::currency::{apply_display_currency_update, sanitize_display_currency};
use super::normalization::{apply_whitelabel_update, normalize_nav, sanitize_whitelabel};
use super::settings_validate::{
    apply_codex_plan_order_update, normalize_provider_thinking, validate_hook_settings,
    validate_numeric_settings, validate_provider_thinking,
};

const PROTECTED_KEYS: [&str; 7] = [
    "audit_chain_key",
    "password",
    "tokenVersion",
    "mitmSudoEncrypted",
    "ssoLastTestOk",
    "ssoLoginOk",
    "hasPassword",
];
const SECRET_KEYS: [&str; 3] = ["password", "oidcClientSecret", "webhookSecret"];
/// Written by the server or another endpoint, so no settings answer needs them.
const INTERNAL_SECRETS: [&str; 7] = [
    "audit_chain_key",
    "jwtSecret",
    "mitmSudoEncrypted",
    "outboundProxyPassword",
    "tailscaleAuthKey",
    "tunnelCfApiToken",
    "tunnelToken",
];
const WEBHOOK_FLAGS: [&str; 4] = ["usage", "quota", "error", "maskCredentials"];

pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route("/api/settings", get(read).put(write).patch(patch))
        .route("/settings", put(write).patch(write))
        .route(
            "/api/settings/webhook-events",
            get(webhook_events).post(save_webhook_events),
        )
}
fn error(s: StatusCode, m: impl Into<String>) -> Response {
    crate::media::error_json::json_error(s, m)
}

/// Go `pricing.SetUserPricingOverrides(settings.UserModelPricing)`: replaces the operator price
/// overlay the cost calculator reads. Boot and every settings write call it.
pub fn push_user_pricing(settings: &busbar_db::settings::SettingsData) {
    use busbar_policy::pricing::{ModelPricing, UserPricingOverrides, set_user_pricing_overrides};
    let overrides: UserPricingOverrides = settings
        .user_model_pricing
        .iter()
        .map(|(provider, models)| {
            let models = models
                .iter()
                .map(|(model, rates)| {
                    (
                        model.clone(),
                        ModelPricing {
                            input_per_1m: rates.input,
                            output_per_1m: rates.output,
                            cached_per_1m: rates.cached,
                            reasoning_per_1m: rates.reasoning,
                            cache_creation_per_1m: rates.cache_creation,
                            long_context: None,
                        },
                    )
                })
                .collect();
            (provider.clone(), models)
        })
        .collect();
    set_user_pricing_overrides(overrides);
}

/// Load all persisted model capability overrides, failing open to detected capabilities.
pub fn load_model_caps_overrides(repo: &busbar_db::repo::Repo) {
    let rows = repo.all_model_cap_overrides().unwrap_or_default();
    let rows = rows.into_iter().filter_map(|(key, raw)| {
        let (provider, model) = key.split_once('|')?;
        let value = busbar_providers::caps::decode_caps_override(raw.as_bytes()).ok()?;
        Some(((provider.to_owned(), model.to_owned()), value))
    }).collect();
    busbar_providers::caps::set_model_caps_overrides(rows);
}

/// Copies settings minus secrets and adds the derived `hasPassword`.
pub(super) fn sanitize_settings(raw: &Map<String, Value>) -> Map<String, Value> {
    let mut out = raw.clone();
    let has_password = raw
        .get("password")
        .and_then(Value::as_str)
        .is_some_and(|v| !v.is_empty());
    for key in SECRET_KEYS.into_iter().chain(INTERNAL_SECRETS) {
        out.remove(key);
    }
    out.remove("ssoLastTestOk");
    out.remove("ssoLoginOk");
    if let Some(value) = out.get("navVisibility") {
        match normalize_nav(value) {
            Some(value) => out.insert("navVisibility".into(), value),
            None => out.remove("navVisibility"),
        };
    }
    sanitize_display_currency(&mut out);
    sanitize_whitelabel(&mut out);
    out.insert("hasPassword".into(), Value::Bool(has_password));
    out
}

/// A client's token saver settings: the global values with its key's own over them.
fn client_settings(s: &ApiState, session: &ClientSession) -> Response {
    let settings = s.repo.get_settings_raw();
    let key = s.repo.get_api_key_by_id(&session.key_id);
    match (settings, key) {
        (Ok(global), Ok(Some(key))) => {
            let mut out: Map<String, Value> = global
                .into_iter()
                .filter(|(name, _)| CLIENT_SAVER_KEYS.contains(&name.as_str()))
                .collect();
            out.extend(key_saver_settings(&key));
            out.insert("isClientSession".into(), Value::Bool(true));
            ([(header::CACHE_CONTROL, "no-store")], Json(out)).into_response()
        }
        (Err(e), _) | (_, Err(e)) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        (Ok(_), Ok(None)) => error(StatusCode::NOT_FOUND, "API key not found"),
    }
}

/// Whether `value` fits the token saver setting `name`.
fn client_value_fits(name: &str, value: &Value) -> bool {
    match name {
        "headroomTimeoutMs" | "pxpipeTimeoutMs" => {
            value.as_u64().is_some_and(|ms| (100..=120_000).contains(&ms))
        }
        "pxpipeMinChars" => value.as_u64().is_some_and(|chars| chars <= 10_000_000),
        "cavemanLevel" | "ponytailLevel" => value.as_str().is_some_and(|level| level.len() <= 32),
        "customPrompt" => value.as_str().is_some_and(|text| text.len() <= 8000),
        _ => value.is_boolean(),
    }
}

async fn patch(State(s): State<ApiState>, principal: Principal, request: axum::extract::Request) -> Response {
    let Principal::Client(session) = principal else {
        return write(State(s), request).await;
    };
    let body = match to_bytes(request.into_body(), 64 * 1024).await {
        Ok(body) => body,
        Err(_) => return error(StatusCode::BAD_REQUEST, "failed to read body"),
    };
    let Ok(mut updates) = serde_json::from_slice::<Map<String, Value>>(&body) else {
        return error(StatusCode::BAD_REQUEST, "invalid JSON");
    };
    // Anything else in the body, `_limits` included, is ignored.
    updates.retain(|name, _| CLIENT_SAVER_KEYS.contains(&name.as_str()));
    if let Some((name, _)) = updates.iter().find(|(name, value)| !client_value_fits(name, value)) {
        return error(StatusCode::BAD_REQUEST, format!("Invalid {name}"));
    }
    if let Err(e) = s.repo.merge_api_key_token_saver(&session.key_id, &updates) {
        return error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    // The engine caches the key row; the change applies from the next request.
    busbar_auth::invalidate_api_key(&session.key_id);
    client_settings(&s, &session)
}

async fn read(State(s): State<ApiState>, principal: Principal) -> Response {
    if let Principal::Client(session) = &principal {
        return client_settings(&s, session);
    }
    match s.repo.get_settings_raw() {
        Ok(raw) => (StatusCode::OK, Json(sanitize_settings(&raw))).into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

/// Verifies the current password and stores the new one (bumping the session epoch).
async fn change_password(state: &ApiState, current: &str, new: &str) -> Result<(), String> {
    let settings = busbar_auth::current_settings(&state.auth).await;
    let has_hash = settings
        .get("password")
        .and_then(Value::as_str)
        .is_some_and(|hash| !hash.is_empty());
    let valid = if has_hash {
        busbar_auth::verify_password(&state.auth, current).await?
    } else {
        let initial = state.auth.initial_password.as_deref().unwrap_or("123456");
        current.is_empty() || current == initial || current == "123456"
    };
    if !valid {
        return Err("Invalid current password".into());
    }
    busbar_auth::write_password(&state.auth, new.to_owned()).await
}

fn forwarded_https(headers: &HeaderMap) -> bool {
    let header_has = |name: &str, needle: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.to_ascii_lowercase().contains(needle))
    };
    header_has("x-forwarded-proto", "https") || header_has("forwarded", "proto=https")
}

/// Signs a fresh session for the caller, carrying SSO identity claims over.
async fn session_cookie_for(
    state: &ApiState,
    headers: &HeaderMap,
    claims: Option<&busbar_auth::SessionClaims>,
    timeout_override: Option<&str>,
) -> Option<HeaderValue> {
    let settings = busbar_auth::current_settings(&state.auth).await;
    let ttl = match timeout_override.and_then(busbar_auth::session_ttl_value) {
        Some(ttl) => ttl,
        None => busbar_auth::session_ttl_from_settings(&settings),
    };
    let version = settings
        .get("tokenVersion")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let password = settings
        .get("password")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let secret = &state.auth.jwt_secret;
    let token = match claims.filter(|c| c.oidc_login || c.saml_login) {
        Some(c) => busbar_auth::sign_sso_session(
            secret,
            SystemTime::now(),
            ttl,
            version,
            password,
            c.oidc_login,
            c.email.clone().unwrap_or_default(),
            c.display_name.clone().unwrap_or_default(),
        ),
        None => busbar_auth::sign_session(secret, SystemTime::now(), ttl, version, password),
    }
    .ok()?;
    HeaderValue::from_str(&busbar_auth::session_cookie(
        &token,
        ttl,
        forwarded_https(headers),
    ))
    .ok()
}

async fn write(State(s): State<ApiState>, request: axum::extract::Request) -> Response {
    let audit_context = super::audit_record::context(&request);
    let (parts, body) = request.into_parts();
    let bytes = match to_bytes(body, 2 * 1024 * 1024).await {
        Ok(v) => v,
        Err(_) => return error(StatusCode::BAD_REQUEST, "failed to read body"),
    };
    let audit_fields = super::audit_record::field_names(&bytes);
    let mut updates: Map<String, Value> = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(_) => return error(StatusCode::BAD_REQUEST, "invalid JSON"),
    };
    for k in PROTECTED_KEYS {
        if updates.contains_key(k) {
            return error(StatusCode::BAD_REQUEST, format!("setting {k} is read-only"));
        }
    }
    if let Some(v) = updates.get("sessionTimeout")
        && v.as_str().and_then(busbar_auth::session_ttl_value).is_none()
    {
        return error(
            StatusCode::BAD_REQUEST,
            "sessionTimeout must be one of 15m, 1h, 24h, 7d, never",
        );
    }
    let session_timeout_changed = updates.contains_key("sessionTimeout");
    let timeout_override = updates
        .get("sessionTimeout")
        .and_then(Value::as_str)
        .map(str::to_owned);

    let mut cookie = None;
    let wants_password_change = updates.contains_key("newPassword");
    let new_password = updates.remove("newPassword");
    let current_password = updates.remove("currentPassword");
    if wants_password_change {
        let new = new_password
            .as_ref()
            .and_then(Value::as_str)
            .unwrap_or_default();
        let current = current_password
            .as_ref()
            .and_then(Value::as_str)
            .unwrap_or_default();
        if new.is_empty() {
            return error(StatusCode::BAD_REQUEST, "newPassword is required");
        }
        // Read before the change: it bumps the epoch and invalidates this token.
        let claims = busbar_auth::session_claims(&parts.headers, &s.auth);
        if let Err(message) = change_password(&s, current, new).await {
            return error(StatusCode::UNAUTHORIZED, message);
        }
        cookie = session_cookie_for(
            &s,
            &parts.headers,
            claims.as_ref(),
            timeout_override.as_deref(),
        )
        .await;
    }

    if let Err(message) = validate_provider_thinking(updates.get("providerThinking")) {
        return error(StatusCode::BAD_REQUEST, message);
    }
    normalize_provider_thinking(&mut updates);
    if let Err(message) = validate_hook_settings(&updates) {
        return error(StatusCode::BAD_REQUEST, message);
    }
    if let Err(message) = validate_numeric_settings(&updates) {
        return error(StatusCode::BAD_REQUEST, message);
    }
    if let Some(value) = updates.get("navVisibility").cloned() {
        updates.insert(
            "navVisibility".into(),
            normalize_nav(&value).unwrap_or(Value::Null),
        );
    }
    apply_display_currency_update(&mut updates);
    apply_codex_plan_order_update(&mut updates);
    // Auto-ping payloads merge into the stored value, so a write that knows only `connections`
    // cannot delete the schedules (or the reverse); a bad payload is refused before the write.
    let mut stored_settings = None;
    for provider in busbar_policy::schedule::PROVIDERS {
        let key = busbar_policy::schedule::settings_key(provider);
        let Some(payload) = updates.get(&key) else {
            continue;
        };
        let stored = stored_settings.get_or_insert_with(|| s.repo.get_settings_raw().unwrap_or_default());
        let merged = busbar_policy::schedule::merge_config(stored.get(&key).unwrap_or(&Value::Null), payload);
        match merged {
            Ok(merged) => {
                updates.insert(key, merged);
            }
            Err(message) => return error(StatusCode::BAD_REQUEST, format!("{key}: {message}")),
        }
    }
    apply_whitelabel_update(&mut updates);
    // A blank secret means "not present here", not "clear it" (issue #1749).
    for key in SECRET_KEYS {
        if updates
            .get(key)
            .and_then(Value::as_str)
            .is_some_and(|v| v.trim().is_empty())
        {
            updates.remove(key);
        }
    }
    if let Some(value) = updates.get(busbar_auth::sso::SSO_ALLOWED_KEY) {
        match busbar_auth::sso::normalize_allowed(value) {
            Ok(list) => updates.insert(busbar_auth::sso::SSO_ALLOWED_KEY.into(), list),
            Err(message) => return error(StatusCode::BAD_REQUEST, message),
        };
    }
    if busbar_auth::sso::needs_sso_gate(&updates) {
        let mut merged = match s.repo.get_settings_raw() {
            Ok(current) => current,
            Err(error_) => return error(StatusCode::INTERNAL_SERVER_ERROR, error_.to_string()),
        };
        merged.extend(updates.clone());
        if let Err(message) = busbar_auth::sso::check_sso_only_gate(&merged) {
            return error(StatusCode::BAD_REQUEST, message);
        }
    }
    // Busbar's CLI reads `port.json` at the next start.
    let server_port = updates.get("serverPort").map(|value| {
        value
            .as_u64()
            .or_else(|| value.as_str()?.parse().ok())
            .and_then(|port| u16::try_from(port).ok())
            .filter(|port| *port > 0)
    });
    if server_port == Some(None) {
        return error(StatusCode::BAD_REQUEST, "serverPort must be an integer between 1 and 65535");
    }
    if let Some(Some(port)) = server_port {
        updates.insert("serverPort".into(), port.into());
    }
    let cleared_logo = super::logo::cleared_by_update(&s, &updates);
    if let Err(e) = s.repo.update_settings_raw(&updates) {
        return error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    if let Some(Some(port)) = server_port
        && let Err(e) = busbar_core::config::write_port_file(&s.config.data_dir, port)
    {
        return error(StatusCode::INTERNAL_SERVER_ERROR, format!("write port.json: {e}"));
    }
    if let Ok(saved) = busbar_db::settings::get_settings(&s.db) {
        push_user_pricing(&saved);
    }
    // Go `TokenSaver.UpdateFromSettings`: a settings write replaces the CLI/env pins.
    s.chat.saver_flags.write().superseded_by_settings_write();
    super::audit_record::record(
        &s,
        audit_context,
        "/api/settings",
        "",
        200,
        &audit_fields,
    );
    if let Some(previous) = cleared_logo {
        super::logo::remove_uploaded(&s, &previous).await;
    }
    // A password change re-issued the cookie already; its epoch bump nulls old claims.
    if session_timeout_changed
        && cookie.is_none()
        && let Some(claims) = busbar_auth::session_claims(&parts.headers, &s.auth)
    {
        cookie = session_cookie_for(&s, &parts.headers, Some(&claims), None).await;
    }
    let mut response = read(State(s), Principal::Master).await;
    if let Some(cookie) = cookie {
        response.headers_mut().append(header::SET_COOKIE, cookie);
    }
    response
}

#[derive(serde::Deserialize, Default)]
#[serde(default)]
struct EventsPayload {
    events: std::collections::BTreeMap<String, bool>,
}

fn webhook_view(settings: &busbar_db::settings::SettingsData) -> Value {
    let events = &settings.webhook_events;
    json!({
        "webhookEnabled": settings.webhook_enabled,
        "webhookConfigured": !settings.webhook_url.is_empty(),
        "events": {
            "usage": events.usage,
            "quota": events.quota,
            "error": events.error,
            "maskCredentials": events.masking_enabled(),
        },
    })
}

fn webhook_settings(state: &ApiState) -> busbar_db::settings::SettingsData {
    busbar_db::settings::get_settings(&state.db).unwrap_or_default()
}

async fn webhook_events(State(s): State<ApiState>) -> Response {
    (StatusCode::OK, Json(webhook_view(&webhook_settings(&s)))).into_response()
}

async fn save_webhook_events(
    State(s): State<ApiState>,
    request: axum::extract::Request,
) -> Response {
    let bytes = match to_bytes(request.into_body(), 128 * 1024).await {
        Ok(v) => v,
        Err(_) => return error(StatusCode::BAD_REQUEST, "failed to read body"),
    };
    let Ok(payload) = serde_json::from_slice::<EventsPayload>(&bytes) else {
        return error(StatusCode::BAD_REQUEST, "invalid JSON");
    };
    if let Some(unknown) = payload
        .events
        .keys()
        .find(|key| !WEBHOOK_FLAGS.contains(&key.as_str()))
    {
        return error(
            StatusCode::BAD_REQUEST,
            format!("unknown event flag {unknown}"),
        );
    }
    let mut settings = webhook_settings(&s);
    let events = &mut settings.webhook_events;
    for (flag, value) in payload.events {
        match flag.as_str() {
            "usage" => events.usage = value,
            "quota" => events.quota = value,
            "error" => events.error = value,
            _ => events.mask_credentials = Some(value),
        }
    }
    let mut update = Map::new();
    update.insert(
        "webhookEvents".into(),
        serde_json::to_value(&settings.webhook_events).unwrap_or_default(),
    );
    if let Err(e) = s.repo.update_settings_raw(&update) {
        return error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    (StatusCode::OK, Json(webhook_view(&settings))).into_response()
}

#[cfg(test)]
mod busbar_port_tests {
    use crate::admin::test_support::{call, test_state};

    #[tokio::test]
    async fn saving_server_port_as_busbar_writes_port_json_and_refuses_a_bad_value() {
        let (_file, state) = test_state();
        let saved = state.config.data_dir.join("port.json");
        let (status, _) = call(&state, "PUT", "/api/settings", Some(r#"{"serverPort":70000}"#)).await;
        assert_eq!(status, 400);
        assert!(!saved.exists());
        let (status, _) = call(&state, "PUT", "/api/settings", Some(r#"{"serverPort":4321}"#)).await;
        assert_eq!(status, 200);
        assert_eq!(std::fs::read_to_string(saved).unwrap(), r#"{"port":4321}"#);
    }

    #[tokio::test]
    async fn settings_answers_hold_no_secret_and_cannot_replace_the_audit_key() {
        let (_file, state) = test_state();
        state.repo.set_audit_chain_key(&[7; 32]).unwrap();
        let mut raw = state.repo.get_settings_raw().unwrap();
        for key in super::SECRET_KEYS.into_iter().chain(super::INTERNAL_SECRETS).filter(|key| *key != "audit_chain_key") {
            raw.insert(key.into(), format!("secret-{key}").into());
        }
        state.repo.update_settings_raw(&raw).unwrap();
        let (_, read) = call(&state, "GET", "/api/settings", None).await;
        let (status, saved) = call(&state, "PATCH", "/api/settings", Some(r#"{"theme":"dark"}"#)).await;
        assert_eq!(status, 200);
        let (status, _) = call(&state, "PATCH", "/api/settings", Some(r#"{"audit_chain_key":"AAAA"}"#)).await;
        assert_eq!(status, 400);
        for answer in [read.to_string(), saved.to_string()] {
            assert!(!answer.contains("secret-") && !answer.contains("audit_chain_key"), "{answer}");
        }
        assert_eq!(state.repo.audit_chain_key().unwrap(), Some(vec![7; 32]));
    }
}
