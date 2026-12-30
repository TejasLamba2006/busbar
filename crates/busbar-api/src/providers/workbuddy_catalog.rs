use base64::Engine as _;
use serde_json::{Map, Value, json};

use crate::ApiState;

pub(super) async fn fetch(
    state: &ApiState,
    connection: &busbar_db::repo::ProviderConnection,
) -> Result<Value, (axum::http::StatusCode, String)> {
    let data: Value = serde_json::from_str(&connection.data).unwrap_or(Value::Null);
    let token = data
        .get("accessToken")
        .or_else(|| data.get("apiKey"))
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .ok_or((
            axum::http::StatusCode::BAD_GATEWAY,
            "failed to fetch WorkBuddy models: no WorkBuddy credential on this connection".into(),
        ))?;
    let mut headers = super::validate_probe::Headers::from([
        ("Authorization".into(), format!("Bearer {token}")),
        ("Accept".into(), "application/json, text/plain, */*".into()),
        ("User-Agent".into(), "WorkBuddy/5.5.6".into()),
        ("X-Product".into(), "SaaS".into()),
        ("X-IDE-Type".into(), "WorkBuddy".into()),
        ("X-IDE-Name".into(), "WorkBuddy".into()),
        ("X-IDE-Version".into(), "5.5.6".into()),
        ("X-Requested-With".into(), "XMLHttpRequest".into()),
        ("X-Domain".into(), "www.workbuddy.ai".into()),
    ]);
    if let Some(user_id) = workbuddy_user_id(&data).map(str::to_owned)
        .or_else(|| workbuddy_user_id_from_jwt(token))
    {
        headers.insert("X-User-Id".into(), user_id);
    }
    let (status, payload) = super::validate_probe::probe_do(
        &state.http,
        "GET",
        "https://www.workbuddy.ai/v3/config",
        headers,
        None,
    )
    .await
    .map_err(|_| (
        axum::http::StatusCode::BAD_GATEWAY,
        "failed to fetch WorkBuddy models: request failed".into(),
    ))?;
    if status != axum::http::StatusCode::OK.as_u16() {
        return Err((
            axum::http::StatusCode::BAD_GATEWAY,
            format!("failed to fetch WorkBuddy models: WorkBuddy config returned HTTP {status}"),
        ));
    }
    let Some(models) = parse_catalog(&payload) else {
        return Err((
            axum::http::StatusCode::BAD_GATEWAY,
            "failed to fetch WorkBuddy models: malformed response".into(),
        ));
    };
    Ok(json!({"provider":connection.provider,"connectionId":connection.id,"models":models}))
}

pub(super) fn parse_catalog(bytes: &[u8]) -> Option<Vec<Value>> {
    let payload: Value = serde_json::from_slice(bytes).ok()?;
    if payload.get("code").and_then(Value::as_i64).is_some_and(|code| code != 0) {
        return None;
    }
    let data = payload.get("data").unwrap_or(&payload);
    if let Some(agents) = data.get("agents").and_then(Value::as_array) {
        let roster = agents
            .iter()
            .find(|agent| agent.get("name").and_then(Value::as_str) == Some("cli"))?
            .get("models")?
            .as_array()?;
        let mut allowed = std::collections::HashSet::new();
        for roster_model in roster {
            let id = match roster_model {
                Value::String(id) => id.as_str(),
                Value::Object(row) => row
                    .get("id")
                    .or_else(|| row.get("model"))
                    .and_then(Value::as_str)?,
                _ => continue,
            };
            allowed.insert(id.to_owned());
        }
        let models = data.get("models")?;
        let mut output = Vec::new();
        match models {
            Value::Array(entries) => output.extend(entries.iter().filter_map(|entry| {
                if entry.get("disabled").and_then(Value::as_bool) == Some(true) {
                    return None;
                }
                let id = entry.get("id").and_then(Value::as_str)?;
                allowed.contains(id).then(|| model_item(entry, None)).flatten()
            })),
            Value::Object(entries) => output.extend(entries.iter().filter_map(|(id, entry)| {
                if entry.get("disabled").and_then(Value::as_bool) == Some(true) || !allowed.contains(id) {
                    return None;
                }
                model_item(entry, Some(id))
            })),
            _ => {}
        }
        if output.is_empty() {
            return None;
        }
        return Some(output);
    }
    let models = data.get("models");
    let mut output = Vec::new();
    match models {
        Some(Value::Array(entries)) => {
            output.extend(entries.iter().filter_map(|entry| model_item(entry, None)));
        }
        Some(Value::Object(entries)) => {
            output.extend(entries.iter().filter_map(|(id, entry)| model_item(entry, Some(id))));
        }
        _ => {}
    }
    Some(output)
}

fn workbuddy_user_id(data: &Value) -> Option<&str> {
    data.get("providerSpecificData")?
        .get("userId")
        .or_else(|| data.get("userId"))
        .and_then(Value::as_str)
        .filter(|id| !id.trim().is_empty())
}

fn workbuddy_user_id_from_jwt(token: &str) -> Option<String> {
    let payload = token.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(payload).ok()?;
    let claims: Map<String, Value> = serde_json::from_slice(&bytes).ok()?;
    ["sub", "userId", "user_id"]
        .into_iter()
        .find_map(|key| claims.get(key).and_then(Value::as_str))
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
}

fn model_item(value: &Value, fallback: Option<&String>) -> Option<Value> {
    let tags = value.get("tags").and_then(Value::as_array);
    if tags.is_some_and(|tags| {
        !tags.is_empty()
            && tags.iter().all(|tag| {
                matches!(
                    tag.as_str(),
                    Some("text-to-image" | "image-to-image" | "text-to-video" | "image-to-video")
                )
            })
    }) {
        return None;
    }
    let id = value
        .get("id")
        .or_else(|| value.get("model"))
        .and_then(Value::as_str)
        .or(fallback.map(String::as_str))?
        .trim();
    if id.is_empty() {
        return None;
    }
    let name = value
        .get("name")
        .or_else(|| value.get("displayName"))
        .and_then(Value::as_str)
        .filter(|name| !name.trim().is_empty())
        .unwrap_or(id);
    let mut model = json!({"id":id,"name":name});
    if let Some(context) = value
        .get("contextWindow")
        .and_then(Value::as_object)
        .and_then(|window| window.get("defaultLength"))
        .and_then(Value::as_i64)
        .or_else(|| value.get("maxInputTokens").and_then(Value::as_i64))
    {
        model["contextLength"] = json!(context);
    }
    if let Some(max_output) = value.get("maxOutputTokens") {
        model["maxOutputTokens"] = max_output.clone();
    }
    let mut capabilities = Map::new();
    for (source, target) in [
        ("supportsImages", "vision"),
        ("supportsReasoning", "reasoning"),
        ("supportsToolCall", "tools"),
    ] {
        if let Some(supported) = value.get(source).and_then(Value::as_bool) {
            capabilities.insert(target.into(), json!(supported));
        }
    }
    if !capabilities.is_empty() {
        model["capabilities"] = Value::Object(capabilities);
    }
    Some(model)
}


