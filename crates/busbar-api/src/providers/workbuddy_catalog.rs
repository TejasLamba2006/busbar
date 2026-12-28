use std::time::Duration;

use serde_json::{Value, json};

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
    let response = state
        .http
        .get("https://workbuddy.tencent.com/v3/config")
        .bearer_auth(token)
        .header("Accept", "application/json")
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(|_| {
            (
                axum::http::StatusCode::BAD_GATEWAY,
                "failed to fetch WorkBuddy models: request failed".into(),
            )
        })?;
    if !response.status().is_success() {
        return Err((
            axum::http::StatusCode::BAD_GATEWAY,
            format!(
                "failed to fetch WorkBuddy models: WorkBuddy config returned HTTP {}",
                response.status().as_u16()
            ),
        ));
    }
    let payload = response.bytes().await.map_err(|_| {
        (
            axum::http::StatusCode::BAD_GATEWAY,
            "failed to fetch WorkBuddy models: malformed response".into(),
        )
    })?;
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
    let models = payload.pointer("/data/models").or_else(|| payload.get("models"));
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
    Some(json!({"id":id,"name":name}))
}


