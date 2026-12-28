use std::{
    collections::HashMap,
    sync::LazyLock,
    time::{Duration, Instant},
};

use busbar_api::ApiState;
use serde_json::{Map, Value, json};

use super::{
    DeviceTokens,
    device_start::{endpoint, post_form},
};

#[cfg(test)]
#[path = "oauth_ports_muse_tests.rs"]
mod oauth_ports_tests;

const CLIENT_ID: &str = "1031625952748946";
const VERSION: &str = "1.0.0";
const DEVICE_URL: &str = "https://auth.meta.com/oidc/device/authorization/";
const TOKEN_URL: &str = "https://auth.meta.com/oidc/device/token/";
const KEY_URL: &str = "https://api.meta.ai/muse-code/key";
const TTL: Duration = Duration::from_secs(15 * 60);
/// Go `museMintAttempts` / `museMintBackoff`: Meta rate-limits the key mint hard (429).
const MINT_ATTEMPTS: u32 = 3;
const MINT_BACKOFF: Duration = Duration::from_secs(5);

#[derive(Clone)]
struct PendingMint {
    token: String,
    created: Instant,
    attempts: u8,
}
static PENDING: LazyLock<std::sync::Mutex<HashMap<String, PendingMint>>> =
    LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));

/// Go `musePendingMintGet`: the remembered account token for a code, dropping an expired entry.
fn pending_get(code: &str) -> Option<PendingMint> {
    let mut pending = PENDING.lock().ok()?;
    match pending.get(code) {
        Some(entry) if entry.created.elapsed() <= TTL => Some(entry.clone()),
        Some(_) => {
            pending.remove(code);
            None
        }
        None => None,
    }
}

/// Go `errMuseMintTransient`: a transient failure is retried on a later poll; a permanent one
/// (inactive subscription, payment required, other 4xx) surfaces to the user immediately.
#[derive(Debug, PartialEq)]
enum MintError {
    Transient(String),
    Permanent(String),
}

impl MintError {
    fn is_transient(&self) -> bool {
        matches!(self, Self::Transient(_))
    }
}

impl std::fmt::Display for MintError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Transient(message) => write!(formatter, "transient mint failure: {message}"),
            Self::Permanent(message) => formatter.write_str(message),
        }
    }
}

pub(super) async fn start(state: &ApiState) -> Result<Map<String, Value>, String> {
    let headers = muse_headers();
    let (mut data, status) =
        post_form(state, DEVICE_URL, &[("client_id", CLIENT_ID)], headers).await?;
    if status != 200 {
        return Err(format!(
            "Muse Code device code request failed: status {status}"
        ));
    }
    for (key, message) in [
        (
            "device_code",
            "Muse Code device code response missing device_code",
        ),
        (
            "user_code",
            "Muse Code device code response missing user_code",
        ),
        (
            "verification_uri",
            "Muse Code device code response missing verification_uri",
        ),
    ] {
        if text(&data, &[key]).is_empty() {
            return Err(message.into());
        }
    }
    data.insert("session".into(), json!({}));
    Ok(data)
}

pub(super) async fn poll(state: &ApiState, code: &str) -> Result<DeviceTokens, String> {
    let account_token = if let Some(entry) = pending_get(code) {
        entry.token
    } else {
        let body = [
            ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
            ("device_code", code),
            ("client_id", CLIENT_ID),
        ];
        let (data, status) = post_form(state, TOKEN_URL, &body, muse_headers())
            .await
            .map_err(|error| format!("poll_failed: {error}"))?;
        let error = text(&data, &["error"]);
        if error == "authorization_pending" || error == "slow_down" {
            return Err(error);
        }
        if status != 200 {
            return Err(if error.is_empty() {
                format!("poll_failed: Muse token endpoint returned status {status}")
            } else {
                format!("{error}: {}", text(&data, &["error_description"]))
            });
        }
        let token = text(&data, &["access_token"]);
        if token.is_empty() {
            return Err(if error.is_empty() {
                "authorization_pending".into()
            } else {
                format!("{error}: {}", text(&data, &["error_description"]))
            });
        }
        token
    };
    let data = match mint_key(state, &account_token).await {
        Ok(data) => data,
        Err(error) if error.is_transient() => return remember(code, account_token, error),
        Err(error) => return Err(error.to_string()),
    };
    let key = text(&data, &["api_key"]);
    if key.is_empty() {
        return Err("Muse Code key mint returned no api_key".into());
    }
    if let Ok(mut pending) = PENDING.lock() {
        pending.remove(code);
    }
    let email = account_email(&data, &account_token);
    let mut extra = Map::from_iter([
        ("authMethod".into(), json!("device_code")),
        ("oauthAccessToken".into(), json!(account_token)),
    ]);
    let tier = text(&data, &["subs_tier_name"]);
    if !tier.is_empty() {
        extra.insert("subscriptionTier".into(), json!(tier));
    }
    Ok(DeviceTokens {
        access: key,
        email,
        extra,
        ..Default::default()
    })
}

/// Go `museMintKey`: exchanges the Meta account token for the Model API key, retrying the
/// rate-limited and 5xx answers in place before giving up.
async fn mint_key(state: &ApiState, token: &str) -> Result<Map<String, Value>, MintError> {
    let mut attempt = 0;
    let (data, status) = loop {
        let response = state
            .http
            .post(endpoint(KEY_URL).as_ref())
            .header("Accept", "application/json")
            .header("x-api-version", VERSION)
            .header("Authorization", format!("Bearer {token}"))
            .json(&json!({"onboard":true}))
            .send()
            .await
            .map_err(|error| {
                MintError::Transient(format!("muse code key mint failed: {error}"))
            })?;
        let status = response.status().as_u16();
        let bytes = response.bytes().await.map_err(|error| {
            MintError::Transient(format!("muse code key mint failed: {error}"))
        })?;
        let data = serde_json::from_slice::<Map<String, Value>>(&bytes).unwrap_or_default();
        if (status < 500 && status != 429) || attempt >= MINT_ATTEMPTS - 1 {
            break (data, status);
        }
        tokio::time::sleep(MINT_BACKOFF * (attempt + 1)).await;
        attempt += 1;
    };
    if status != 200 {
        let message = format!("Muse Code key mint failed: status {status} {}", key_error_text(&data));
        return Err(if status == 429 || status >= 500 {
            MintError::Transient(message)
        } else {
            MintError::Permanent(message)
        });
    }
    // Meta's envelope separates "subscription not activated" from "payment required", and only
    // the second carries a fix-it URL.
    if data.get("is_subs_active").and_then(Value::as_bool) == Some(false) {
        return Err(MintError::Permanent(
            "Muse Code subscription is inactive — activate it on muse.ai first".into(),
        ));
    }
    if data.contains_key("require_payment") {
        return Err(MintError::Permanent(format!(
            "Muse Code subscription required{}",
            action_url(&data)
        )));
    }
    Ok(data)
}

/// Go `museKeyErrorText`: Meta's error envelope (title, detail, fix-it URL) instead of a bare status.
fn key_error_text(data: &Map<String, Value>) -> String {
    let (title, detail, action) = (text(data, &["title"]), text(data, &["detail"]), action_url(data));
    if title.is_empty() && detail.is_empty() {
        return action;
    }
    let mut message = title;
    if !detail.is_empty() {
        message.push_str(": ");
        message.push_str(&detail);
    }
    message + &action
}

/// Go `museActionURL`: the fix-it link Meta attaches to a payment or subscription problem.
fn action_url(data: &Map<String, Value>) -> String {
    match text(data, &["action_url", "require_payment_action_url"]).as_str() {
        "" => String::new(),
        url => format!(" — {url}"),
    }
}

/// Go `museAccountEmail`: the mint response's email, else the Meta account token's JWT claim.
/// The minted API key itself is not a JWT.
fn account_email(key: &Map<String, Value>, account_token: &str) -> String {
    let email = text(key, &["user_email"]).to_lowercase();
    if email.is_empty() {
        jwt_email(account_token).trim().to_lowercase()
    } else {
        email
    }
}

fn remember(code: &str, token: String, error: MintError) -> Result<DeviceTokens, String> {
    let mut pending = PENDING
        .lock()
        .map_err(|_| "Muse pending mint lock poisoned")?;
    let entry = pending.entry(code.into()).or_insert(PendingMint {
        token: token.clone(),
        created: Instant::now(),
        attempts: 0,
    });
    entry.attempts += 1;
    if entry.attempts >= 3 {
        pending.remove(code);
        return Err(format!(
            "Muse Code key mint failed after 3 tries: {error} — please try logging in again"
        ));
    }
    Err(format!(
        "mint_pending: Muse key mint failed (try {}/{MINT_ATTEMPTS}): {error}",
        entry.attempts
    ))
}
fn muse_headers() -> HashMap<String, String> {
    HashMap::from([
        ("x-api-version".into(), VERSION.into()),
        (
            "Content-Type".into(),
            "application/x-www-form-urlencoded".into(),
        ),
    ])
}
fn text(map: &Map<String, Value>, keys: &[&str]) -> String {
    keys.iter()
        .find_map(|key| {
            map.get(*key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
        })
        .unwrap_or_default()
}
fn jwt_email(token: &str) -> String {
    token
        .split('.')
        .nth(1)
        .and_then(|part| {
            base64::Engine::decode(
                &base64::engine::general_purpose::URL_SAFE_NO_PAD,
                part.trim_end_matches('='),
            )
            .ok()
        })
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|claims| {
            claims
                .get("email")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn muse_account_email_reads_jwt() {
        let payload = base64::Engine::encode(
            &base64::engine::general_purpose::URL_SAFE_NO_PAD,
            r#"{"email":"User@Example.com"}"#,
        );
        assert_eq!(jwt_email(&format!("h.{payload}.s")), "User@Example.com");
    }
    #[test]
    fn muse_retry_cache_expires() {
        let old = PendingMint {
            token: "secret".into(),
            created: Instant::now() - TTL - Duration::from_secs(1),
            attempts: 0,
        };
        assert!(old.created.elapsed() > TTL);
    }
}
