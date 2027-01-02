//! OAuth device-code login endpoints and connection persistence.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;

use axum::{Json, Router, extract::State, http::StatusCode, response::IntoResponse, routing::post};
use busbar_api::ApiState;
use busbar_db::repo::Obj;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
#[path = "import_codex_minimax.rs"]
mod minimax;

#[cfg(test)]
#[path = "oauth1_device_context.rs"]
mod device_context_tests;
#[path = "device_glm.rs"]
mod device_glm;
#[path = "device_muse.rs"]
mod device_muse;
#[path = "device_opendesign.rs"]
mod device_opendesign;
#[path = "device_poll.rs"]
mod device_poll;
#[cfg(test)]
#[path = "device_qoder_catalog.rs"]
mod device_qoder_catalog;
#[path = "device_start.rs"]
mod device_start;
#[path = "device_zcode.rs"]
mod device_zcode;
#[cfg(test)]
#[path = "oauth_ports_device_tests.rs"]
mod oauth_ports_device_tests;
#[cfg(test)]
#[path = "p1_device_tests.rs"]
mod p1_device_tests;

#[derive(Default, Deserialize)]
#[serde(default)]
struct PollBody {
    provider: String,
    device_code: String,
    #[serde(rename = "deviceCode")]
    device_code_camel: String,
    session: Option<std::collections::HashMap<String, Value>>,
}

#[derive(Clone, Default)]
struct DeviceTokens {
    access: String,
    refresh: String,
    email: String,
    name: String,
    expires_in: i64,
    interval: i64,
    extra: serde_json::Map<String, Value>,
}

#[derive(Deserialize)]
struct StartRequest {
    provider: String,
    #[serde(default)]
    region: String,
    #[serde(default, rename = "startUrl")]
    start_url: String,
    #[serde(default, rename = "authMethod")]
    auth_method: String,
}

#[derive(Clone)]
struct DeviceFlowState {
    api: ApiState,
    qoder_endpoints: device_poll::QoderEndpoints,
    opendesign_endpoints: device_opendesign::OpenDesignEndpoints,
}

pub fn routes(state: ApiState) -> Router {
    routes_with_qoder_endpoints(state, device_poll::QoderEndpoints::default())
}

fn routes_with_qoder_endpoints(
    state: ApiState,
    qoder_endpoints: device_poll::QoderEndpoints,
) -> Router {
    routes_with_endpoints(
        state,
        qoder_endpoints,
        device_opendesign::OpenDesignEndpoints::default(),
    )
}

fn routes_with_endpoints(
    state: ApiState,
    qoder_endpoints: device_poll::QoderEndpoints,
    opendesign_endpoints: device_opendesign::OpenDesignEndpoints,
) -> Router {
    Router::new()
        .route("/api/oauth/device/start", post(start))
        .route("/api/oauth/device/poll", post(poll))
        .with_state(DeviceFlowState {
            api: state,
            qoder_endpoints,
            opendesign_endpoints,
        })
}

async fn start(
    State(flow): State<DeviceFlowState>,
    body: axum::body::Bytes,
) -> axum::response::Response {
    let state = &flow.api;
    let body = body.slice(..body.len().min(1 << 20));
    let Ok(body) = serde_json::from_slice::<StartRequest>(&body) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"unsupported provider for device flow"})),
        )
            .into_response();
    };
    if matches!(
        body.provider.as_str(),
        "minimax-code" | "minimax-code-global"
    ) {
        return minimax::start(state, &body.provider).await;
    }
    let provider = canonical(&body.provider);
    if !supported(&body.provider) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"unsupported provider for device flow"})),
        )
            .into_response();
    }
    match device_start::start(
        state,
        &provider,
        &body.region,
        &body.start_url,
        &body.auth_method,
        &flow.opendesign_endpoints,
    )
    .await
    {
        Ok(mut result) => {
            result.insert("provider".into(), json!(&body.provider));
            Json(result).into_response()
        }
        Err(error) => (StatusCode::BAD_GATEWAY, Json(json!({"error":error}))).into_response(),
    }
}

async fn poll(
    State(flow): State<DeviceFlowState>,
    body: axum::body::Bytes,
) -> axum::response::Response {
    let state = &flow.api;
    let body = body.slice(..body.len().min(1 << 20));
    let Ok(body) = serde_json::from_slice::<PollBody>(&body) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"unsupported provider for device flow"})),
        )
            .into_response();
    };
    if !supported(&body.provider)
        && !matches!(
            body.provider.as_str(),
            "minimax-code" | "minimax-code-global"
        )
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"unsupported provider for device flow"})),
        )
            .into_response();
    }
    let code = if body.device_code.is_empty() {
        body.device_code_camel
    } else {
        body.device_code
    };
    if matches!(
        body.provider.as_str(),
        "minimax-code" | "minimax-code-global"
    ) {
        return minimax::poll(state, &body.provider, &code, body.session.as_ref()).await;
    }
    if code.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"missing device_code"})),
        )
            .into_response();
    }
    let provider = canonical(&body.provider);
    let session = body
        .session
        .unwrap_or_default()
        .into_iter()
        .collect::<serde_json::Map<_, _>>();
    match device_poll::poll(
        state,
        &provider,
        &code,
        &session,
        &flow.qoder_endpoints,
        &flow.opendesign_endpoints,
    )
    .await
    {
        Ok(tokens) if tokens.access.trim().is_empty() => {
            let mut result = json!({"status":"pending","provider":body.provider});
            if tokens.interval > 0 {
                result["interval"] = json!(tokens.interval);
            }
            Json(result).into_response()
        }
        Ok(tokens) => {
            let (id, name, email) = save_connection(state, &provider, tokens.clone()).await;
            refresh_qoder_catalog_after_device_login(
                state,
                &provider,
                &tokens,
                flow.qoder_endpoints.origin.as_deref(),
            )
            .await;
            Json(json!({"status":"authorized","id":&id,"connectionId":&id,"provider":&body.provider,"name":&name,"email":&email})).into_response()
        }
        Err(error)
            if error.contains("authorization_pending")
                || error.contains("slow_down")
                || error.contains("pending")
                || error.contains("interval:") =>
        {
            let mut result = json!({"status":"pending","provider":body.provider});
            if let Some(interval) = error
                .split("interval:")
                .nth(1)
                .and_then(|v| v.split_whitespace().next())
                .and_then(|v| v.parse::<i64>().ok())
            {
                result["interval"] = json!(interval);
            }
            Json(result).into_response()
        }
        Err(error) => {
            Json(json!({"status":"error","error":&error,"provider":&body.provider})).into_response()
        }
    }
}

async fn refresh_qoder_catalog_after_device_login(
    state: &ApiState,
    provider: &str,
    tokens: &DeviceTokens,
    origin: Option<&str>,
) {
    if !matches!(provider, "qoder" | "qoder-cn" | "qoder-team") {
        return;
    }
    let user_id = str_value(&tokens.extra, &["userId"]);
    if tokens.access.trim().is_empty() || user_id.is_empty() {
        return;
    }
    let machine_id = str_value(&tokens.extra, &["machineId"]);
    let refresh = busbar_executor::refresh_qoder_catalog(
        &state.http,
        provider,
        &user_id,
        &tokens.access,
        &machine_id,
        origin,
    );
    match tokio::time::timeout(Duration::from_secs(10), refresh).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            tracing::warn!(provider, error = %error, "qoder post-login catalog refresh failed")
        }
        Err(_) => tracing::warn!(provider, "qoder post-login catalog refresh timed out"),
    }
}

fn supported(provider: &str) -> bool {
    matches!(
        provider,
        "qoder"
            | "qoder-cn"
            | "qoder-team"
            | "kilocode"
            | "grok-cli"
            | "github"
            | "kiro"
            | "kimi"
            | "kimi-coding"
            | "codebuddy-cn"
            | "codebuddy-intl"
            | "muse"
            | "minimax-code"
            | "minimax-code-global"
            | "nous"
            | "glm"
            | "zcode"
            | "workbuddy"
            | "opendesign"
            | "opencode-go"
            | "opencode-zen"
    )
}

fn canonical(provider: &str) -> String {
    if provider == "kimi-coding" {
        "kimi".into()
    } else {
        provider.into()
    }
}

/// Go `zcodeExistingIdentity`: the ACTIVE zcode row already stored for this z.ai account
/// (matched by email), with its providerSpecificData. A row the operator disabled must not
/// supply the identity a new sign-in preserves.
fn zcode_existing_identity(
    state: &ApiState,
    email: &str,
) -> Option<(String, serde_json::Map<String, Value>)> {
    let email = email.trim();
    if email.is_empty() {
        return None;
    }
    state
        .repo
        .get_provider_connections("zcode", true)
        .ok()?
        .into_iter()
        .filter(|connection| connection.is_active != 0)
        .find_map(|connection| {
            let saved = serde_json::from_str::<Value>(&connection.data).ok()?;
            let same_account = saved
                .get("email")
                .and_then(Value::as_str)
                .is_some_and(|saved| saved.trim().eq_ignore_ascii_case(email));
            same_account.then(|| {
                let previous = saved
                    .get("providerSpecificData")
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                (connection.id, previous)
            })
        })
}

async fn save_connection(
    state: &ApiState,
    provider: &str,
    mut tokens: DeviceTokens,
) -> (String, String, String) {
    // A PAT login never passes through the Qoder poll, so the Teams suffix is applied here too.
    device_poll::apply_qoder_team_identity(provider, &mut tokens);
    if tokens.email.is_empty() {
        tokens.email = email_from_jwt(&tokens.access);
    }
    let email = tokens.email.clone();
    let name = if !email.is_empty() {
        email.clone()
    } else if !tokens.name.trim().is_empty() {
        tokens.name.clone()
    } else {
        match provider {
            "qoder" => "Qoder",
            "qoder-cn" => "Qoder CN",
            "qoder-team" => "Qoder Teams",
            "kilocode" => "KiloCode",
            "grok-cli" => "Grok CLI",
            "github" => "GitHub",
            "kiro" => "Kiro",
            "kimi" => "Kimi",
            "muse" => "Muse",
            "codebuddy-cn" | "codebuddy-intl" => "CodeBuddy",
            "workbuddy" => "WorkBuddy",
            "zcode" => "ZCode",
            "opendesign" => "OpenDesign",
            "nous" => "Nous Research",
            "glm" => "Zai GLM Coding",
            "opencode-go" => "OpenCode Go",
            "opencode-zen" => "OpenCode Zen",
            "minimax-code" => "MiniMax Code",
            "minimax-code-global" => "MiniMax Code Global",
            _ => provider,
        }
        .to_string()
    };
    let digest = Sha256::digest(tokens.access.as_bytes());
    let mut id = format!(
        "{provider}-{}",
        digest[..6]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    );
    let mut data = Obj::new();
    let api_key = tokens
        .extra
        .get("apiKey")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .unwrap_or(&tokens.access)
        .to_owned();
    data.insert("apiKey".into(), json!(api_key));
    data.insert("accessToken".into(), json!(&tokens.access));
    if !tokens.refresh.is_empty() {
        data.insert("refreshToken".into(), json!(tokens.refresh));
    }
    if !email.is_empty() {
        data.insert("email".into(), json!(&email));
    }
    if let Some(base_url) = tokens.extra.get("inferenceBaseUrl") {
        data.insert("inferenceBaseUrl".into(), base_url.clone());
    }
    if provider == "muse"
        && let Some(account_token) = tokens.extra.get("oauthAccessToken")
    {
        data.insert("oauthAccessToken".into(), account_token.clone());
    }
    let mut specific = serde_json::Map::new();
    specific.insert("authMethod".into(), json!("device"));
    for (key, value) in tokens.extra {
        if key != "apiKey" {
            specific.insert(key, value);
        }
    }
    data.insert("providerSpecificData".into(), Value::Object(specific));
    data.insert(
        "expiresAt".into(),
        if tokens.expires_in > 0 {
            SystemTime::now()
                .checked_add(Duration::from_secs(tokens.expires_in as u64))
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .and_then(|duration| {
                    chrono::DateTime::from_timestamp(duration.as_secs() as i64, 0)
                        .map(|timestamp| json!(timestamp.to_rfc3339()))
                })
                .unwrap_or(Value::Null)
        } else {
            Value::Null
        },
    );
    // A re-login mints a new plan JWT, so hashing the credential would leave the old row (now
    // dead) active. Anchor the row on the account and keep the device identity the gateway knows.
    if provider == "zcode"
        && let Some((previous_id, previous)) = zcode_existing_identity(state, &email)
    {
        id = previous_id;
        if let Some(Value::Object(current)) = data.get_mut("providerSpecificData") {
            for key in ["deviceId", "sessionSeed", "accountUUID"] {
                if let Some(value) = previous
                    .get(key)
                    .filter(|value| value.as_str().is_some_and(|text| !text.is_empty()))
                {
                    current.insert(key.into(), value.clone());
                }
            }
        }
    }
    let _lock = busbar_chat::service::lock_oauth_connection(&id).await;
    if let Ok(Some(existing)) = state.repo.get_provider_connection_by_id(&id) {
        let old: Value = serde_json::from_str(&existing.data).unwrap_or(Value::Null);
        let parked = old.get("testStatus").and_then(Value::as_str) == Some("reauth_required");
        if !parked
            && !data.contains_key("refreshToken")
            && let Some(refresh) = old
                .get("refreshToken")
                .filter(|value| value.as_str().is_some_and(|token| !token.is_empty()))
        {
            data.insert("refreshToken".into(), refresh.clone());
        }
    }
    busbar_chat::service::clear_oauth_park(&mut data);
    if provider == "muse" {
        let now = chrono::Utc::now().to_rfc3339();
        let _ = state.repo.db().with(|connection| {
            connection.execute(
                "UPDATE providerConnections SET isActive = 0, updatedAt = ? WHERE provider = ? AND id != ? AND isActive = 1",
                rusqlite::params![now, provider, id],
            ).map(|_| ()).map_err(|error| busbar_core::Error::Db(error.to_string()))
        });
    }
    if state
        .repo
        .get_provider_connection_by_id(&id)
        .ok()
        .flatten()
        .is_some()
    {
        let _ = state.repo.replace_provider_connection_payload(
            &id,
            &name,
            &serde_json::to_string(&data).unwrap_or_default(),
        );
    } else {
        let _ = state
            .repo
            .create_provider_connection(&id, provider, "oauth", &name, None, &data);
    }
    (id, name, email)
}

fn email_from_jwt(token: &str) -> String {
    let Some(payload) = token.split('.').nth(1) else {
        return String::new();
    };
    let Ok(bytes) = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(payload) else {
        return String::new();
    };
    let Ok(claims) = serde_json::from_slice::<Value>(&bytes) else {
        return String::new();
    };
    ["email", "unique_name", "preferred_username", "sub"]
        .into_iter()
        .filter_map(|key| claims.get(key).and_then(Value::as_str))
        .find(|value| value.contains('@'))
        .unwrap_or_default()
        .to_string()
}

fn str_value(map: &serde_json::Map<String, Value>, keys: &[&str]) -> String {
    keys.iter()
        .find_map(|key| {
            map.get(*key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        })
        .unwrap_or_default()
}

#[cfg(test)]
#[path = "oauth1_device_opencode.rs"]
mod opencode_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_provider_dispatch_accepts_known_families() {
        for provider in [
            "qoder", "opencode-go", "opencode-zen", "minimax-code", "minimax-code-global", "workbuddy",
            "opendesign",
        ] {
            assert!(supported(provider), "{provider}");
        }
        for provider in ["google", "minimax"] {
            assert!(!supported(provider), "{provider}");
        }
        assert_eq!(canonical("kimi-coding"), "kimi");
        assert_eq!(canonical("minimax-code-global"), "minimax-code-global");
    }

    #[test]
    fn jwt_email_extraction_requires_email_shaped_claim() {
        let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(r#"{"sub":"person@example.com"}"#);
        assert_eq!(
            email_from_jwt(&format!("header.{payload}.sig")),
            "person@example.com"
        );
        let payload =
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(r#"{"sub":"not-an-email"}"#);
        assert_eq!(email_from_jwt(&format!("header.{payload}.sig")), "");
        assert_eq!(email_from_jwt("not-a-jwt"), "");
    }
}
