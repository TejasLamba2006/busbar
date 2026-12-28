use std::time::{SystemTime, UNIX_EPOCH};

use busbar_api::ApiState;
use serde_json::{Map, Value, json};

use super::{
    DeviceTokens,
    device_start::{endpoint, post_json},
};

const CLI_INIT: &str = "https://zcode.z.ai/api/v1/oauth/cli/init";
const CLI_POLL: &str = "https://zcode.z.ai/api/v1/oauth/cli/poll";
const BUSINESS_LOGIN: &str = "https://api.z.ai/api/auth/z/login";
const BUSINESS_API: &str = "https://api.z.ai";
const KEY_NAME: &str = "zcode-api-key";

pub(super) async fn start(state: &ApiState) -> Result<Map<String, Value>, String> {
    let poll_token = hex::encode(rand::random::<[u8; 32]>());
    let (data, status) = post_json(
        state,
        CLI_INIT,
        json!({"provider":"zai"}),
        std::collections::HashMap::from([("Authorization".into(), format!("Bearer {poll_token}"))]),
    )
    .await?;
    if status != 200 || !success_code(&data) {
        return Err(format!(
            "ZCode OAuth init failed (HTTP {status}): {}",
            text(&data, &["msg", "error"])
        ));
    }
    let inner = data
        .get("data")
        .and_then(Value::as_object)
        .ok_or("ZCode OAuth init response missing data")?;
    let flow_id = text(inner, &["flow_id"]);
    let authorize_url = text(inner, &["authorize_url"]);
    if flow_id.is_empty() || authorize_url.is_empty() {
        return Err("ZCode OAuth init response missing flow_id/authorize_url".into());
    }
    let expires_at = number(inner, "expires_at");
    let expires = if expires_at > 0.0 {
        (expires_at as i64)
            .saturating_sub(
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs() as i64,
            )
            .max(1)
    } else {
        300
    };
    let interval = number(inner, "poll_interval_sec").max(2.0) as i64;
    Ok(Map::from_iter([
        ("device_code".into(), json!(flow_id)),
        ("user_code".into(), json!("")),
        ("verification_uri".into(), json!(authorize_url)),
        ("verification_uri_complete".into(), json!(authorize_url)),
        ("expires_in".into(), json!(expires)),
        ("interval".into(), json!(interval)),
        (
            "session".into(),
            json!({"zcodePollToken":poll_token,"expiresIn":number(inner,"expires_in")}),
        ),
    ]))
}

pub(super) async fn poll(
    state: &ApiState,
    session: &Map<String, Value>,
    flow_id: &str,
) -> Result<DeviceTokens, String> {
    let poll_token = session
        .get("zcodePollToken")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or("access_denied: missing ZCode poll token — restart the login flow")?;
    let url = format!("{CLI_POLL}/{}", urlencoding::encode(flow_id));
    let response = state
        .http
        .get(endpoint(&url).as_ref())
        .header("Accept", "application/json")
        .header("Authorization", format!("Bearer {poll_token}"))
        .send()
        .await
        .map_err(|e| format!("poll_failed: {e}"))?;
    if response.status().as_u16() == 404 {
        return Err("authorization_pending".into());
    }
    let status = response.status().as_u16();
    if status != 200 {
        return Err(format!("poll_failed (HTTP {status})"));
    }
    let data = response
        .json::<Map<String, Value>>()
        .await
        .map_err(|_| "poll_failed: invalid JSON".to_owned())?;
    if !success_code(&data) {
        return Err(format!("access_denied: {}", text(&data, &["msg", "error"])));
    }
    let Some(inner) = data.get("data").and_then(Value::as_object) else {
        return Err("authorization_pending".into());
    };
    match text(inner, &["status"]).as_str() {
        "pending" => return Err("authorization_pending".into()),
        "failed" => return Err("access_denied: ZCode authorization failed or was cancelled".into()),
        "ready" => {}
        _ => return Err("authorization_pending".into()),
    }
    let zai = inner.get("zai").and_then(Value::as_object);
    let zai_access = text(zai.unwrap_or(inner), &["access_token", "accessToken"]);
    if zai_access.is_empty() {
        return Err("access_denied: ZCode poll response missing access token".into());
    }
    let (key, business_token) = resolve_plan_key(state, &zai_access).await?;
    let user = inner.get("user").and_then(Value::as_object);
    let mut extra = Map::from_iter([
        ("apiKey".into(), json!(key)),
        ("authMethod".into(), json!("cli_poll")),
        ("zcodeJwtToken".into(), json!(text(inner, &["token"]))),
        ("zaiBusinessToken".into(), json!(business_token)),
        ("deviceId".into(), json!(uuid::Uuid::new_v4().to_string())),
        (
            "sessionSeed".into(),
            json!(uuid::Uuid::new_v4().to_string()),
        ),
    ]);
    if let Some(user) = user {
        for (key, field) in [("userId", "user_id"), ("email", "email"), ("name", "name")] {
            let value = text(user, &[field]);
            if !value.is_empty() {
                extra.insert(key.into(), json!(value));
            }
        }
    }
    if let Some(refresh) = zai
        .map(|m| text(m, &["refresh_token"]))
        .filter(|s| !s.is_empty())
    {
        extra.insert("zaiRefreshToken".into(), json!(refresh));
    }
    Ok(DeviceTokens {
        access: key,
        email: text(user.unwrap_or(inner), &["email"]),
        name: text(user.unwrap_or(inner), &["name"]),
        extra,
        ..Default::default()
    })
}

async fn resolve_plan_key(state: &ApiState, oauth_token: &str) -> Result<(String, String), String> {
    let (login, status) = post_json(
        state,
        BUSINESS_LOGIN,
        json!({"token":oauth_token}),
        std::collections::HashMap::new(),
    )
    .await?;
    if status != 200 || !success_code(&login) {
        return Err(format!(
            "business login for Z.ai failed (HTTP {status}): {}",
            text(&login, &["msg", "error"])
        ));
    }
    let business = login
        .get("data")
        .and_then(Value::as_object)
        .map(|d| text(d, &["access_token", "accessToken"]))
        .unwrap_or_default();
    if business.is_empty() {
        return Err("business login response from Z.ai is missing access_token".into());
    }
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::AUTHORIZATION,
        reqwest::header::HeaderValue::from_str(&format!("Bearer {business}"))
            .map_err(|error| error.to_string())?,
    );
    let response = state
        .http
        .get(endpoint(&format!("{BUSINESS_API}/api/biz/customer/getCustomerInfo")).as_ref())
        .headers(headers.clone())
        .send()
        .await
        .map_err(|e| format!("getCustomerInfo for Z.ai failed: {e}"))?;
    let status = response.status().as_u16();
    let info = response
        .json::<Map<String, Value>>()
        .await
        .map_err(|e| e.to_string())?;
    if status != 200 || !success_code(&info) {
        return Err(format!("getCustomerInfo for Z.ai failed (HTTP {status})"));
    }
    let info = info.get("data").and_then(Value::as_object).unwrap_or(&info);
    let (org, project) = choose_org_project(info)
        .ok_or("unable to resolve Z.ai organization and project for the coding plan")?;
    let keys_url = endpoint(&format!(
        "{BUSINESS_API}/api/biz/v1/organization/{}/projects/{}/api_keys",
        urlencoding::encode(&org),
        urlencoding::encode(&project)
    ))
    .into_owned();
    let response = state
        .http
        .get(&keys_url)
        .headers(headers.clone())
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let status = response.status().as_u16();
    let keys = response
        .json::<Map<String, Value>>()
        .await
        .map_err(|e| e.to_string())?;
    if status != 200 {
        return Err(format!("listing api_keys for Z.ai failed (HTTP {status})"));
    }
    let existing = keys
        .get("data")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
        .find(|m| text(m, &["name"]) == KEY_NAME)
        .map(|m| text(m, &["apiKey"]))
        .unwrap_or_default();
    let api_key = if existing.is_empty() {
        let response = state
            .http
            .post(&keys_url)
            .headers(headers.clone())
            .json(&json!({"name":KEY_NAME}))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let status = response.status().as_u16();
        let created = response
            .json::<Map<String, Value>>()
            .await
            .map_err(|e| e.to_string())?;
        if status != 200 {
            return Err(format!("creating api_key for Z.ai failed (HTTP {status})"));
        }
        created
            .get("data")
            .and_then(Value::as_object)
            .map(|m| text(m, &["apiKey"]))
            .unwrap_or_default()
    } else {
        existing
    };
    if api_key.is_empty() {
        return Err("api_keys response from Z.ai is missing apiKey".into());
    }
    let copied = state
        .http
        .get(format!("{keys_url}/copy/{}", urlencoding::encode(&api_key)))
        .headers(headers)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let status = copied.status().as_u16();
    let copied = copied
        .json::<Map<String, Value>>()
        .await
        .map_err(|e| e.to_string())?;
    if status != 200 {
        return Err(format!("copying api key for Z.ai failed (HTTP {status})"));
    }
    let secret = copied
        .get("data")
        .and_then(Value::as_object)
        .map(|m| text(m, &["secretKey"]))
        .unwrap_or_else(|| text(&copied, &["secretKey"]));
    if secret.trim().is_empty() {
        return Err("api key copy response from Z.ai is missing secretKey".into());
    }
    Ok((format!("{api_key}.{secret}"), business))
}

fn choose_org_project(info: &Map<String, Value>) -> Option<(String, String)> {
    let orgs = info.get("organizations")?.as_array()?;
    let mut fallback = None;
    for org in orgs.iter().filter_map(Value::as_object) {
        let org_id = text(org, &["organizationId"]);
        if org_id.is_empty() {
            continue;
        }
        for project in org
            .get("projects")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_object)
        {
            if text(project, &["projectType"]) == "2" {
                continue;
            }
            let project_id = text(project, &["projectId"]);
            if project_id.is_empty() {
                continue;
            }
            let pair = (org_id.clone(), project_id);
            if fallback.is_none() {
                fallback = Some(pair.clone());
            }
            if default_name(&text(org, &["organizationName"]))
                && default_name(&text(project, &["projectName"]))
            {
                return Some(pair);
            }
        }
    }
    fallback
}
fn default_name(s: &str) -> bool {
    let s = s.trim().to_lowercase();
    s.contains("默认机构") || s.contains("默认项目") || s == "default"
}
fn success_code(data: &Map<String, Value>) -> bool {
    matches!(data.get("code"), None | Some(Value::Null))
        || matches!(data.get("code"),Some(Value::Number(n)) if n.as_i64().is_some_and(|v|v==0||v==200))
        || matches!(data.get("code"),Some(Value::String(s)) if s.is_empty()||s=="0"||s=="200")
}
fn number(data: &Map<String, Value>, key: &str) -> f64 {
    data.get(key)
        .and_then(Value::as_f64)
        .or_else(|| {
            data.get(key)
                .and_then(Value::as_str)
                .and_then(|s| s.parse().ok())
        })
        .unwrap_or_default()
}
fn text(data: &Map<String, Value>, keys: &[&str]) -> String {
    keys.iter()
        .find_map(|k| {
            data.get(*k)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        })
        .unwrap_or_default()
}
