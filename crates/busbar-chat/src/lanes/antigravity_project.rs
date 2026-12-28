use std::{collections::HashMap, sync::LazyLock, time::Duration};

use reqwest::{StatusCode, header};

use crate::egress_client::Dial;
use serde_json::{Value, json};
use tokio::sync::Mutex;

const LOAD_CODE_ASSIST_URL: &str = "https://cloudcode-pa.googleapis.com/v1internal:loadCodeAssist";
const ONBOARD_USER_URL: &str = "https://cloudcode-pa.googleapis.com/v1internal:onboardUser";
const PROJECT_CACHE_TTL: Duration = Duration::from_secs(10 * 60);
const DEFAULT_RETRY_DELAY: Duration = Duration::from_secs(2);
const DEFAULT_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(15);
const DEFAULT_ATTEMPTS: usize = 5;

#[derive(Clone)]
pub struct Endpoints {
    pub load_code_assist: String,
    pub onboard_user: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            load_code_assist: LOAD_CODE_ASSIST_URL.into(),
            onboard_user: ONBOARD_USER_URL.into(),
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ProbeResult {
    pub project_id: Option<String>,
    pub auth_failed: bool,
    pub no_project: bool,
}

static NO_PROJECT: LazyLock<Mutex<HashMap<String, tokio::time::Instant>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub async fn project_probe_cached(connection_id: &str) -> bool {
    if connection_id.is_empty() {
        return false;
    }
    let mut cache = NO_PROJECT.lock().await;
    let Some(expires) = cache.get(connection_id).copied() else {
        return false;
    };
    if tokio::time::Instant::now() < expires {
        true
    } else {
        cache.remove(connection_id);
        false
    }
}

pub async fn cache_project_missing(connection_id: &str) {
    if !connection_id.is_empty() {
        NO_PROJECT
            .lock()
            .await
            .entry(connection_id.to_owned())
            .or_insert_with(|| tokio::time::Instant::now() + PROJECT_CACHE_TTL);
    }
}

pub async fn fetch_project_id(
    client: &impl Dial,
    access_token: &str,
    connection_data: Option<&Value>,
) -> ProbeResult {
    fetch_project_id_with_endpoints(client, access_token, connection_data, Endpoints::default())
        .await
}

pub async fn fetch_project_id_with_endpoints(
    client: &impl Dial,
    access_token: &str,
    connection_data: Option<&Value>,
    endpoints: Endpoints,
) -> ProbeResult {
    let user_agent = crate::lanes::antigravity::project_user_agent(
        connection_data
            .and_then(|data| data.get("providerSpecificData"))
            .and_then(|data| data.get("clientProfile"))
            .and_then(Value::as_str),
    );
    let metadata = json!({
        "ideType": 9,
        "platform": crate::lanes::antigravity::platform_enum(std::env::consts::OS, std::env::consts::ARCH),
        "pluginType": 2,
    });
    let response = match client
        .post(&endpoints.load_code_assist)
        .header(header::CONTENT_TYPE, "application/json")
        .bearer_auth(access_token)
        .header(header::USER_AGENT, user_agent)
        .json(&json!({"metadata": metadata}))
        .send()
        .await
    {
        Ok(response) if response.status() == StatusCode::OK => response,
        _ => {
            return onboard_user(
                client,
                access_token,
                "legacy-tier",
                user_agent,
                metadata,
                endpoints,
            )
            .await;
        }
    };
    let Ok(value) = response.json::<Value>().await else {
        return onboard_user(
            client,
            access_token,
            "legacy-tier",
            user_agent,
            metadata,
            endpoints,
        )
        .await;
    };
    if let Some(project_id) = extract_project_id(value.get("cloudaicompanionProject")) {
        return ProbeResult {
            project_id: Some(project_id),
            ..ProbeResult::default()
        };
    }
    let tier_id = value
        .get("allowedTiers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|tier| tier.get("isDefault").and_then(Value::as_bool) == Some(true))
        .and_then(|tier| tier.get("id").and_then(Value::as_str))
        .filter(|id| !id.is_empty())
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .unwrap_or("legacy-tier");
    let onboard = onboard_user(
        client,
        access_token,
        tier_id,
        user_agent,
        metadata,
        endpoints,
    )
    .await;
    if onboard.project_id.is_some() {
        onboard
    } else {
        ProbeResult {
            no_project: true,
            ..onboard
        }
    }
}

async fn onboard_user(
    client: &impl Dial,
    access_token: &str,
    tier_id: &str,
    user_agent: &str,
    metadata: Value,
    endpoints: Endpoints,
) -> ProbeResult {
    let attempts = std::env::var("ONBOARD_MAX_ATTEMPTS")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(DEFAULT_ATTEMPTS);
    let retry_delay = std::env::var("ONBOARD_RETRY_DELAY_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|value| *value > 0)
        .map(Duration::from_millis)
        .unwrap_or(DEFAULT_RETRY_DELAY);
    let attempt_timeout = std::env::var("ONBOARD_TIMEOUT_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|value| *value > 0)
        .map(Duration::from_millis)
        .unwrap_or(DEFAULT_ATTEMPT_TIMEOUT);
    for attempt in 0..attempts {
        let send = tokio::time::timeout(
            attempt_timeout,
            client
                .post(&endpoints.onboard_user)
                .header(header::CONTENT_TYPE, "application/json")
                .bearer_auth(access_token)
                .header(header::USER_AGENT, user_agent)
                .json(&json!({"tier_id": tier_id, "metadata": metadata}))
                .send(),
        )
        .await;
        let response = match send {
            Ok(Ok(response)) => response,
            _ => {
                if attempt + 1 < attempts {
                    tokio::time::sleep(retry_delay).await;
                }
                continue;
            }
        };
        let status = response.status();
        if status != StatusCode::OK {
            if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
                return ProbeResult {
                    auth_failed: true,
                    ..ProbeResult::default()
                };
            }
            // A refusal will not change on retry: settle it as the definitive no-project verdict.
            if status != StatusCode::TOO_MANY_REQUESTS && status.as_u16() < 500 {
                return ProbeResult {
                    no_project: true,
                    ..ProbeResult::default()
                };
            }
            if attempt + 1 < attempts {
                tokio::time::sleep(retry_delay).await;
            }
            continue;
        }
        let Ok(value) = response.json::<Value>().await else {
            if attempt + 1 < attempts {
                tokio::time::sleep(retry_delay).await;
            }
            continue;
        };
        if value.get("done").and_then(Value::as_bool) == Some(true) {
            let project_id = extract_project_id(value.pointer("/response/cloudaicompanionProject"));
            return ProbeResult {
                no_project: project_id.is_none(),
                project_id,
                auth_failed: false,
            };
        }
        if attempt + 1 < attempts {
            tokio::time::sleep(retry_delay).await;
        }
    }
    ProbeResult::default()
}

pub fn store_project_id(repo: &busbar_db::repo::Repo, connection_id: &str, project_id: &str) {
    if connection_id.is_empty() || project_id.is_empty() {
        return;
    }
    let Ok(Some(connection)) = repo.get_provider_connection_by_id(connection_id) else {
        return;
    };
    let mut data = serde_json::from_str::<Value>(&connection.data)
        .ok()
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default();
    data.insert("projectId".into(), Value::String(project_id.to_owned()));
    let Ok(raw) = serde_json::to_string(&Value::Object(data)) else {
        return;
    };
    let id = connection.id;
    let name = connection.name.unwrap_or_default();
    let _ = repo.replace_provider_connection_payload(&id, &name, &raw);
}

pub fn extract_project_id(value: Option<&Value>) -> Option<String> {
    let value = value?;
    // Go checks the raw (untrimmed) key for emptiness, then trims the winner.
    let raw = value.as_str().or_else(|| {
        ["id", "projectId", "project_id"]
            .into_iter()
            .find_map(|key| value.get(key).and_then(Value::as_str).filter(|id| !id.is_empty()))
    })?;
    let project_id = raw.trim();
    (!project_id.is_empty()).then(|| project_id.to_owned())
}
