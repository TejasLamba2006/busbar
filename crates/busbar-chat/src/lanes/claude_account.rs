//! The real account uuid of a Claude OAuth connection (Go `claudeAccountUUID`): read from Anthropic's
//! OAuth profile, reused for 12 hours, and a miss keeps the derived uuid for five minutes.

use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use serde_json::Value;

const IDENTITY_TTL: Duration = Duration::from_secs(12 * 60 * 60);
const IDENTITY_RETRY: Duration = Duration::from_secs(5 * 60);
const PROFILE_TIMEOUT: Duration = Duration::from_secs(5);
const OFFICIAL_PROFILE_URL: &str = "https://api.anthropic.com/api/oauth/profile";

static PROFILE_URL: LazyLock<parking_lot::RwLock<String>> =
    LazyLock::new(|| parking_lot::RwLock::new(OFFICIAL_PROFILE_URL.to_owned()));

struct Entry {
    uuid: Option<String>,
    fetched_at: Instant,
}

static CACHE: LazyLock<parking_lot::Mutex<HashMap<String, Entry>>> =
    LazyLock::new(Default::default);

/// Points the lookup at a stand-in profile endpoint (tests only; the official URL is the default).
#[doc(hidden)]
pub fn set_profile_url(url: &str) {
    *PROFILE_URL.write() = url.to_owned();
    CACHE.lock().clear();
}

fn is_account_uuid(value: &str) -> bool {
    super::claude::is_lower_uuid(value)
}

/// The profile's account uuid for a connection, or `None` while the derived one stands in. The
/// first call of a connection waits for the profile (5 s at most); later calls read the cache.
pub async fn account_uuid(
    connection_id: &str,
    access_token: &str,
    proxy_url: Option<&str>,
    cli_version: &str,
) -> Option<String> {
    if connection_id.is_empty() || !access_token.contains("sk-ant-oat") {
        return None;
    }
    let stale = {
        let cache = CACHE.lock();
        match cache.get(connection_id) {
            Some(entry) if entry.uuid.is_some() && entry.fetched_at.elapsed() < IDENTITY_TTL => {
                return entry.uuid.clone();
            }
            Some(entry) if entry.uuid.is_none() && entry.fetched_at.elapsed() < IDENTITY_RETRY => {
                return None;
            }
            Some(entry) => entry.uuid.clone(),
            None => None,
        }
    };
    // A failed refresh keeps the last known uuid.
    let uuid = fetch(access_token, proxy_url, cli_version).await.or(stale);
    CACHE.lock().insert(
        connection_id.to_owned(),
        Entry {
            uuid: uuid.clone(),
            fetched_at: Instant::now(),
        },
    );
    if uuid.is_none() {
        tracing::warn!(connection = connection_id, "claude account identity lookup failed, using the derived uuid");
    }
    uuid
}

async fn fetch(access_token: &str, proxy_url: Option<&str>, cli_version: &str) -> Option<String> {
    let url = PROFILE_URL.read().clone();
    let overridden = url != OFFICIAL_PROFILE_URL;
    let client = busbar_executor::shared_http_pool()
        .client(proxy_url, "rustls", &url, overridden)
        .await
        .ok()?;
    let response = client
        .get(&url)
        .timeout(PROFILE_TIMEOUT)
        .bearer_auth(access_token)
        .header("accept", "application/json")
        .header("anthropic-beta", "oauth-2025-04-20")
        .header("anthropic-version", "2023-06-01")
        .header("user-agent", format!("claude-cli/{cli_version} (external, cli)"))
        .send()
        .await
        .ok()?;
    if response.status() != reqwest::StatusCode::OK {
        return None;
    }
    let bytes = response.bytes().await.ok()?;
    if bytes.len() > 1 << 20 {
        return None;
    }
    let profile: Value = serde_json::from_slice(&bytes).ok()?;
    let uuid = profile
        .pointer("/account/uuid")
        .and_then(Value::as_str)?
        .trim()
        .to_lowercase();
    is_account_uuid(&uuid).then_some(uuid)
}
