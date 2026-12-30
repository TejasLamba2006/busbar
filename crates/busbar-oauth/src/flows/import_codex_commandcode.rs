use axum::{
    Json, Router,
    body::Bytes,
    extract::{Query, State},
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post},
};
use busbar_api::ApiState;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::{collections::HashMap, fs};
use url::Url;

use super::{connection_id, save_connection, success_response};

#[cfg(test)]
#[path = "oauth1_commandcode_go.rs"]
mod go_tests;
#[cfg(test)]
#[path = "oauth1_commandcode_import.rs"]
mod import_tests;

pub(super) fn routes(state: ApiState) -> Router {
    Router::new()
        .route("/api/oauth/commandcode-go/authorize", get(authorize))
        .route("/api/oauth/commandcode-go/exchange", post(exchange))
        .route("/api/oauth/commandcode/auto-import", get(auto_import))
        .with_state(state)
}

#[derive(Debug, PartialEq, Eq)]
struct CommandCodeGoCallback {
    api_key: String,
    state: String,
    user_id: String,
    user_name: String,
    key_name: String,
}

fn parse_callback_url(raw: &str) -> Result<CommandCodeGoCallback, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("callback link is required".into());
    }
    let query = if !raw.contains("://")
        && !raw.contains('/')
        && !raw.contains('#')
        && raw
            .split('&')
            .all(|part| part.split_once('=').is_some_and(|(key, _)| !key.is_empty()))
    {
        raw.trim_start_matches('?').to_owned()
    } else {
        let url = Url::parse(raw).map_err(|error| format!("parse callback link: {error}"))?;
        url.query().unwrap_or_default().to_owned()
    };
    let params = url::form_urlencoded::parse(query.as_bytes())
        .into_owned()
        .collect::<HashMap<_, _>>();
    if params.contains_key("callback") && !params.contains_key("apiKey") {
        return Err("that is the authorization link, not the callback link: finish authorizing in the browser, then copy the link from the address bar".into());
    }
    if let Some(error) = params.get("error") {
        let description = params
            .get("error_description")
            .filter(|value| !value.is_empty())
            .unwrap_or(error);
        return Err(format!("authorization denied: {description}"));
    }
    let callback = CommandCodeGoCallback {
        api_key: params.get("apiKey").cloned().unwrap_or_default(),
        state: params.get("state").cloned().unwrap_or_default(),
        user_id: params.get("userId").cloned().unwrap_or_default(),
        user_name: params.get("userName").cloned().unwrap_or_default(),
        key_name: params.get("keyName").cloned().unwrap_or_default(),
    };
    if callback.api_key.is_empty() || callback.state.is_empty() {
        return Err("the link is missing apiKey / state: copy the full link from the address bar after the redirect".into());
    }
    Ok(callback)
}

async fn authorize(Query(query): Query<HashMap<String, String>>) -> axum::response::Response {
    let redirect_uri = query
        .get("redirect_uri")
        .cloned()
        .unwrap_or_else(|| "http://localhost:20130/callback".into());
    let state = query
        .get("state")
        .cloned()
        .unwrap_or_else(|| uuid::Uuid::new_v4().simple().to_string());
    let mut url = Url::parse("https://commandcode.ai/studio/auth/cli").expect("static URL");
    url.query_pairs_mut()
        .append_pair("callback", &redirect_uri)
        .append_pair("state", &state)
        .append_pair("mode", "redirect");
    Json(json!({"url":url.as_str(),"authUrl":url.as_str(),"state":state,"redirectUri":redirect_uri,"flowType":"callback_paste","provider":"commandcode-go"})).into_response()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExchangeRequest {
    #[serde(default)]
    code: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    name: String,
}

async fn exchange(State(state): State<ApiState>, body: Bytes) -> axum::response::Response {
    let Ok(request) = serde_json::from_slice::<ExchangeRequest>(&body) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"invalid JSON body"})),
        )
            .into_response();
    };
    let raw = request.code.trim();
    if raw.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"missing callback link"})),
        )
            .into_response();
    }
    let callback = match parse_callback_url(raw) {
        Ok(callback) => callback,
        Err(message) => {
            return (StatusCode::BAD_REQUEST, Json(json!({"error":message}))).into_response();
        }
    };
    if !request.state.trim().is_empty()
        && (request.state.trim().len() != callback.state.len()
            || request
                .state
                .trim()
                .bytes()
                .zip(callback.state.bytes())
                .fold(0u8, |acc, (a, b)| acc | (a ^ b))
                != 0)
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"state mismatch: restart the login from the dashboard"})),
        )
            .into_response();
    }
    let api_key = callback.api_key.as_str();
    let name = [
        request.name.trim(),
        callback.user_name.trim(),
        callback.key_name.trim(),
    ]
    .into_iter()
    .find(|value| !value.is_empty())
    .unwrap_or("Command Code Go")
    .to_owned();
    let id = connection_id("commandcode-go", api_key);
    let mut data = Map::from_iter([("apiKey".into(), json!(api_key))]);
    for (key, value) in [
        ("userId", callback.user_id),
        ("userName", callback.user_name),
        ("keyName", callback.key_name),
    ] {
        if !value.is_empty() {
            data.insert(key.into(), json!(value));
        }
    }
    if let Err(error) = save_connection(&state, "commandcode-go", &id, &name, &data).await {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":format!("failed to save connection: {error}")})),
        )
            .into_response();
    }
    Json(success_response("commandcode-go", &id, &name, "")).into_response()
}

async fn auto_import() -> axum::response::Response {
    auto_import_from(
        std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(std::path::PathBuf::from)
            .as_deref(),
    )
}

fn auto_import_from(home: Option<&std::path::Path>) -> axum::response::Response {
    let candidates = home
        .map(|home| home.join(".commandcode").join("auth.json"))
        .into_iter()
        .collect::<Vec<_>>();
    let Some((auth, path)) = candidates.iter().find_map(|path| {
        fs::read(path).ok().and_then(|bytes| {
            serde_json::from_slice::<Value>(&bytes)
                .ok()
                .filter(Value::is_object)
                .map(|value| (value, path))
        })
    }) else {
        let checked = candidates
            .iter()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>()
            .join("\n");
        return Json(json!({"found":false,"error":format!("Command Code auth file not found. Checked:\n{checked}\n\nRun 'commandcode login' in your terminal first.")})).into_response();
    };
    let api_key = auth
        .get("apiKey")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    if api_key.is_empty() {
        return Json(json!({"found":false,"error":"No apiKey found in ~/.commandcode/auth.json. Please run 'commandcode login'."})).into_response();
    }
    Json(json!({"found":true,"apiKey":api_key,"userId":auth.get("userId").and_then(Value::as_str).map(str::trim).filter(|v| !v.is_empty()),"userName":auth.get("userName").and_then(Value::as_str).map(str::trim).filter(|v| !v.is_empty()),"keyName":auth.get("keyName").and_then(Value::as_str).map(str::trim).filter(|v| !v.is_empty()),"authenticatedAt":auth.get("authenticatedAt").and_then(Value::as_str).map(str::trim).filter(|v| !v.is_empty()),"source":path})).into_response()
}

