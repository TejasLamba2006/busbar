use busbar_api::ApiState;
use serde_json::{Map, Value, json};
use std::collections::HashMap;

use super::{DeviceTokens, device_poll};

const API_BASE: &str = "https://amr-api.open-design.ai/api/v1";
const USER_AGENT: &str = "open-design-cli/1.0.0";

#[derive(Clone)]
pub(super) struct OpenDesignEndpoints {
    pub api_base: String,
    pub retry_delay: std::time::Duration,
}

impl Default for OpenDesignEndpoints {
    fn default() -> Self {
        Self {
            api_base: API_BASE.into(),
            retry_delay: std::time::Duration::from_millis(500),
        }
    }
}

pub(super) async fn start(
    state: &ApiState,
    endpoints: &OpenDesignEndpoints,
) -> Result<Map<String, Value>, String> {
    let (data, status) = device_poll::post_json(
        state,
        &format!("{}/cli/device-authorizations", endpoints.api_base),
        json!({"cliVersion":"9router","host":"9router","profile":"prod"}),
        HashMap::from([("User-Agent".into(), USER_AGENT.into())]),
    )
    .await?;
    if status != 200 {
        return Err(format!(
            "OpenDesign sign-in failed (HTTP {status}): {}",
            text(&data, &["message"])
        ));
    }
    let code = text(&data, &["deviceId"]);
    let secret = text(&data, &["deviceSecret"]);
    let uri = text(&data, &["activationUrl"]);
    if code.is_empty() || secret.is_empty() || uri.is_empty() {
        return Err("OpenDesign sign-in response is missing device credentials".into());
    }
    let expires = data
        .get("expiresAt")
        .and_then(Value::as_str)
        .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
        .map(|value| (value.timestamp() - chrono::Utc::now().timestamp()).max(1))
        .unwrap_or(600);
    let interval = data
        .get("pollIntervalSeconds")
        .and_then(Value::as_i64)
        .filter(|value| *value > 0)
        .unwrap_or(2);
    Ok(Map::from_iter([
        ("device_code".into(), json!(code)),
        ("user_code".into(), json!(text(&data, &["userCode"]))),
        ("verification_uri".into(), json!(uri)),
        ("verification_uri_complete".into(), json!(uri)),
        ("expires_in".into(), json!(expires)),
        ("interval".into(), json!(interval)),
        ("session".into(), json!({"deviceSecret":secret})),
    ]))
}

pub(super) async fn poll(
    state: &ApiState,
    session: &Map<String, Value>,
    code: &str,
    endpoints: &OpenDesignEndpoints,
) -> Result<DeviceTokens, String> {
    let secret = text(session, &["deviceSecret"]);
    if secret.is_empty() {
        return Err("missing_device_secret: the OpenDesign sign-in session has no device secret; start the sign-in again".into());
    }
    let endpoint = format!(
        "{}/cli/device-authorizations/{}/token",
        endpoints.api_base,
        urlencoding::encode(code)
    );
    let mut result = None;
    for attempt in 0..3 {
        match device_poll::post_json(
            state,
            &endpoint,
            json!({"deviceSecret":secret}),
            HashMap::from([("User-Agent".into(), USER_AGENT.into())]),
        )
        .await
        {
            Ok((_data, status)) if transient_status(status) && attempt < 2 => {
                tokio::time::sleep(endpoints.retry_delay * (attempt + 1)).await;
            }
            Ok((data, status)) => {
                result = Some((data, status));
                break;
            }
            Err(_) if attempt < 2 => {
                tokio::time::sleep(endpoints.retry_delay * (attempt + 1)).await;
            }
            Err(_) => return Err("authorization_pending".into()),
        }
    }
    let (data, status) = result.expect("three attempts always yield or return");
    let status_state = text(&data, &["status"]).to_lowercase();
    let control_key = text(&data, &["controlKey"]);
    let access = text(
        &data,
        &[
            "runtimeKey",
            "apiKey",
            "api_key",
            "access_token",
            "accessToken",
        ],
    );
    if status == 200 && !access.is_empty() {
        let mut extra = Map::from_iter([("authMethod".into(), json!("device"))]);
        if !control_key.is_empty() {
            extra.insert("controlKey".into(), json!(&control_key));
            if let Some(workspace) = resolve_workspace(state, &control_key, endpoints).await {
                extra.insert("opendesignWorkspaceId".into(), json!(workspace));
            }
        }
        let email = data
            .get("user")
            .and_then(Value::as_object)
            .map(|user| text(user, &["email"]))
            .unwrap_or_default();
        return Ok(DeviceTokens {
            access,
            email,
            extra,
            ..Default::default()
        });
    }
    if status == 200 && !control_key.is_empty() {
        return Err(
            "no_runtime_key: OpenDesign returned a control key but no runtime key; sign in again"
                .into(),
        );
    }
    if let Some(error) = terminal_error(status, &status_state, &text(&data, &["message"])) {
        return Err(error);
    }
    Err("authorization_pending".into())
}

async fn resolve_workspace(
    state: &ApiState,
    control_key: &str,
    endpoints: &OpenDesignEndpoints,
) -> Option<String> {
    let headers = HashMap::from([
        ("Authorization".into(), format!("Bearer {control_key}")),
        ("User-Agent".into(), USER_AGENT.into()),
    ]);
    let current = device_poll::get_json(
        state,
        &format!("{}/workspaces/current", endpoints.api_base),
        headers.clone(),
    )
    .await
    .ok()?;
    let current_id = current
        .pointer("/activeWorkspaceId")
        .or_else(|| current.pointer("/workspaceId"))
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty());
    if let Some(id) = current_id {
        return Some(id.to_owned());
    }
    let workspaces = device_poll::get_json(
        state,
        &format!("{}/workspaces", endpoints.api_base),
        headers,
    )
    .await
    .ok()?;
    let items = workspaces.get("items").and_then(Value::as_array)?;
    let mut ids = items
        .iter()
        .filter_map(|item| item.get("workspaceId").and_then(Value::as_str))
        .filter(|id| !id.is_empty());
    let id = ids.next()?;
    ids.next().is_none().then(|| id.to_owned())
}

fn transient_status(status: u16) -> bool {
    matches!(status, 502 | 503 | 504 | 520..=524)
}

fn terminal_error(status: u16, state: &str, message: &str) -> Option<String> {
    if matches!(status, 401 | 404 | 410)
        || ["expired", "canceled", "cancelled", "denied", "rejected"].contains(&state)
    {
        let kind = if matches!(state, "denied" | "rejected") {
            "access_denied"
        } else {
            "expired_token"
        };
        return Some(format!("{kind}: {message}"));
    }
    None
}

fn text(data: &Map<String, Value>, keys: &[&str]) -> String {
    keys.iter()
        .find_map(|key| {
            data.get(*key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_open_design_runtime_key_fallbacks() {
        for key in [
            "runtimeKey",
            "apiKey",
            "api_key",
            "access_token",
            "accessToken",
        ] {
            let data = Map::from_iter([(key.into(), json!("runtime"))]);
            assert_eq!(
                text(
                    &data,
                    &[
                        "runtimeKey",
                        "apiKey",
                        "api_key",
                        "access_token",
                        "accessToken"
                    ]
                ),
                "runtime"
            );
        }
    }

    // go: internal/handlers/oauth/device_opendesign_test.go::TestOpenDesignPoll_terminalStates
    #[test]
    fn test_open_design_terminal_state_mapping() {
        for (status, want) in [
            ("denied", "access_denied"),
            ("rejected", "access_denied"),
            ("expired", "expired_token"),
            ("canceled", "expired_token"),
            ("cancelled", "expired_token"),
        ] {
            assert_eq!(
                terminal_error(200, status, "vendor detail").as_deref(),
                Some(if want == "access_denied" {
                    "access_denied: vendor detail"
                } else {
                    "expired_token: vendor detail"
                })
            );
        }
        for status in [401, 404, 410] {
            assert_eq!(
                terminal_error(status, "", ""),
                Some("expired_token: ".into())
            );
        }
        assert_eq!(terminal_error(500, "pending", ""), None);
    }
}
