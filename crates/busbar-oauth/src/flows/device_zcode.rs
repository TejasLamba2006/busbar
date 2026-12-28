use busbar_api::ApiState;
use serde_json::{Map, Value, json};

use super::DeviceTokens;

const APP_VERSION: &str = "4.2.1";

pub(super) async fn start(state: &ApiState) -> Result<Map<String, Value>, String> {
    let origin = origin();
    let poll_token = hex::encode(rand::random::<[u8; 32]>());
    let response = state
        .http
        .post(format!("{origin}/api/v1/oauth/cli/init"))
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .header("Authorization", format!("Bearer {poll_token}"))
        .headers(login_headers(&origin))
        .json(&json!({"provider":"zai"}))
        .send()
        .await
        .map_err(|e| format!("ZCode device init failed: {e}"))?;
    let status = response.status().as_u16();
    let raw = response
        .bytes()
        .await
        .map_err(|e| format!("ZCode device init failed: {e}"))?;
    let data = serde_json::from_slice::<Map<String, Value>>(&raw).map_err(|_| {
        format!(
            "ZCode device init failed (HTTP {status}): {}",
            first_line(&raw)
        )
    })?;
    if status != 200 {
        return Err(format!(
            "ZCode device init failed (HTTP {status}): {}",
            first_line(&raw)
        ));
    }
    let inner = data.get("data").and_then(Value::as_object).ok_or_else(|| {
        format!(
            "ZCode device init failed (HTTP {status}): {}",
            first_line(&raw)
        )
    })?;
    let flow = text(inner, "flow_id");
    let authorize = text(inner, "authorize_url");
    if flow.is_empty() || authorize.is_empty() {
        return Err("ZCode device init: missing flow_id or authorize_url in response".into());
    }
    let returned = text(inner, "poll_token");
    let expiry = number(inner, "expires_at");
    let expires = if expiry > 0.0 {
        ((expiry as i64) - chrono::Utc::now().timestamp()).max(1)
    } else {
        300
    };
    let interval = (number(inner, "poll_interval_sec") as i64).max(2);
    Ok(Map::from_iter([
        ("device_code".into(), json!(flow)),
        ("user_code".into(), json!("")),
        ("verification_uri".into(), json!(authorize)),
        ("verification_uri_complete".into(), json!(authorize)),
        ("expires_in".into(), json!(expires)),
        ("interval".into(), json!(interval)),
        (
            "session".into(),
            json!({"pollToken":if returned.is_empty(){poll_token}else{returned}}),
        ),
    ]))
}

pub(super) async fn poll(
    state: &ApiState,
    session: &Map<String, Value>,
    flow: &str,
) -> Result<DeviceTokens, String> {
    let token = session
        .get("pollToken")
        .and_then(Value::as_str)
        .filter(|v| !v.is_empty())
        .ok_or("missing pollToken in session")?;
    let url = format!(
        "{}/api/v1/oauth/cli/poll/{}",
        origin(),
        urlencoding::encode(flow)
    );
    let response = state
        .http
        .get(url)
        .header("Accept", "application/json")
        .header("Authorization", format!("Bearer {token}"))
        .headers(login_headers(&origin()))
        .send()
        .await
        .map_err(|e| format!("poll request failed: {e}"))?;
    let status = response.status().as_u16();
    if status == 404 {
        return Err("authorization_pending".into());
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|e| format!("poll request failed: {e}"))?;
    let data = serde_json::from_slice::<Map<String, Value>>(&bytes)
        .map_err(|_| format!("poll response parse failed: {}", first_line(&bytes)))?;
    let inner = data
        .get("data")
        .and_then(Value::as_object)
        .ok_or_else(|| format!("poll response parse failed: {}", first_line(&bytes)))?;
    if status != 200 {
        return Err(format!("poll_failed (HTTP {status})"));
    }
    match text(inner, "status").as_str() {
        "failed" | "expired" => return Err(format!("zcode flow {}", text(inner, "status"))),
        "ready" => {}
        _ => return Err("authorization_pending".into()),
    }
    let jwt = text(inner, "token");
    if jwt.is_empty() {
        return Err("zcode: ready but no plan JWT in response".into());
    }
    let zai = inner
        .get("zai")
        .or_else(|| inner.get("bigmodel"))
        .and_then(Value::as_object);
    let user = inner.get("user").and_then(Value::as_object);
    let mut extra = Map::from_iter([
        ("deviceId".into(), json!(uuid::Uuid::new_v4().to_string())),
        (
            "sessionSeed".into(),
            json!(uuid::Uuid::new_v4().to_string()),
        ),
    ]);
    let account = text(user.unwrap_or(inner), "user_id");
    if !account.is_empty() {
        extra.insert("accountUUID".into(), json!(account));
    }
    let refresh = text(zai.unwrap_or(inner), "refresh_token");
    Ok(DeviceTokens {
        access: jwt,
        refresh,
        email: text(user.unwrap_or(inner), "email"),
        name: text(user.unwrap_or(inner), "name"),
        extra,
        ..Default::default()
    })
}

pub(super) fn origin() -> String {
    std::env::var("ZCODE_OAUTH_ORIGIN")
        .ok()
        .map(|s| s.trim().trim_end_matches('/').to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "https://zcode.z.ai".into())
}
pub(super) fn login_headers(origin: &str) -> reqwest::header::HeaderMap {
    let platform = match std::env::consts::OS {
        "windows" => "win32",
        "macos" => "darwin",
        other => other,
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "x86" => "ia32",
        other => other,
    };
    let os = match std::env::consts::OS {
        "macos" => "macos",
        "windows" => "windows",
        _ => "linux",
    };
    let platform = format!("{platform}-{arch}");
    let mut headers = reqwest::header::HeaderMap::new();
    for (key, value) in [
        ("X-ZCode-App-Version", APP_VERSION),
        ("X-Title", "Z Code@electron"),
        ("HTTP-Referer", origin),
        ("X-Release-Channel", "production"),
        ("X-Platform", platform.as_str()),
        ("X-Os-Category", os),
        ("User-Agent", "ZCode/4.2.1"),
    ] {
        if let (Ok(key), Ok(value)) = (
            reqwest::header::HeaderName::from_bytes(key.as_bytes()),
            reqwest::header::HeaderValue::from_str(value),
        ) {
            headers.insert(key, value);
        }
    }
    headers
}
fn text(map: &Map<String, Value>, key: &str) -> String {
    map.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_owned()
}
fn number(map: &Map<String, Value>, key: &str) -> f64 {
    map.get(key)
        .and_then(Value::as_f64)
        .or_else(|| {
            map.get(key)
                .and_then(Value::as_str)
                .and_then(|v| v.parse().ok())
        })
        .unwrap_or_default()
}
fn first_line(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(200)
        .collect()
}
