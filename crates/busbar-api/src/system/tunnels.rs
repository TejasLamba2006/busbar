use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;

use super::tunnel::{disable_tunnel, enable_tunnel, repair_origin, tunnel_json};
use crate::ApiState;

pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route("/api/tunnel/status", get(tunnel_status))
        .route("/api/tunnel/enable", post(enable_tunnel))
        .route("/api/tunnel/disable", post(disable_tunnel))
        .route("/api/tunnel/repair-origin", post(repair_origin))
        .route("/api/tunnel/tailscale-check", get(tailscale_check))
        .route("/api/tunnel/tailscale-enable", post(enable_tailscale))
        .route("/api/tunnel/tailscale-disable", post(disable_tailscale))
}

/// `GET /api/tunnel/status`: the Cloudflare tunnel from the tunnel service, the Tailscale node
/// from its own CLI.
async fn tunnel_status(State(state): State<ApiState>) -> Response {
    let settings = state.repo.get_settings_raw().unwrap_or_default();
    let text = |key: &str| settings.get(key).and_then(Value::as_str).unwrap_or_default().to_owned();
    let tunnel = tunnel_json(&state, &settings).await;
    let tailscale_enabled = settings
        .get("tailscaleEnabled")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut tailscale_url = text("tailscaleUrl");
    let tailscale = tailscale_state(&state).await;
    let mut tailscale_running = false;
    if tailscale.installed {
        tailscale_running = tailscale.logged_in;
        if tailscale_url.is_empty() && tailscale.url != "https://" {
            tailscale_url.clone_from(&tailscale.url);
        }
    } else if tailscale_enabled && !tailscale_url.is_empty() {
        tailscale_running = true;
    }
    (StatusCode::OK, Json(json!({
        "tunnel": tunnel,
        "tailscale":{"enabled":tailscale_enabled,"settingsEnabled":tailscale_enabled,"tunnelUrl":tailscale_url,"running":tailscale_running && tailscale_enabled,"loggedIn":tailscale.logged_in,"authKey":text("tailscaleAuthKey")},
        "download":{"downloading":false,"progress":0}
    }))).into_response()
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TailscaleStatus {
    #[serde(rename = "BackendState")]
    backend_state: String,
    #[serde(rename = "AuthURL")]
    auth_url: String,
    #[serde(rename = "Self")]
    self_node: TailscaleSelf,
}
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TailscaleSelf {
    #[serde(rename = "DNSName")]
    dns_name: String,
}
struct TailscaleState {
    installed: bool,
    logged_in: bool,
    url: String,
    platform: &'static str,
}

async fn tailscale_state(state: &ApiState) -> TailscaleState {
    let platform = std::env::consts::OS;
    let Some(binary) = state.process_runner.find("tailscale") else {
        return TailscaleState {
            installed: false,
            logged_in: false,
            url: String::new(),
            platform,
        };
    };
    let result = state
        .process_runner
        .run(
            binary.to_string_lossy().as_ref(),
            &["status".into(), "--json".into()],
            Duration::from_secs(3),
        )
        .await;
    let status = result
        .ok()
        .and_then(|output| serde_json::from_slice::<TailscaleStatus>(&output.stdout).ok());
    let logged_in = status
        .as_ref()
        .is_some_and(|status| status.backend_state == "Running");
    let url = status
        .as_ref()
        .map(|status| {
            format!(
                "https://{}",
                status.self_node.dns_name.trim_end_matches('.')
            )
        })
        .unwrap_or_default();
    TailscaleState {
        installed: true,
        logged_in,
        url,
        platform,
    }
}

async fn tailscale_check(State(state): State<ApiState>) -> impl IntoResponse {
    let tailscale = tailscale_state(&state).await;
    Json(
        {
            let mut body = json!({"installed":tailscale.installed,"loggedIn":tailscale.logged_in,"platform":tailscale.platform,"brewAvailable":state.process_runner.find("brew").is_some(),"daemonRunning":tailscale.installed && !tailscale.url.is_empty()});
            if tailscale.installed {
                body["tunnelUrl"] = json!(if tailscale.logged_in { tailscale.url.clone() } else { String::new() });
            }
            body
        },
    )
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TailscaleEnableRequest {
    auth_key: String,
}

async fn enable_tailscale(
    State(state): State<ApiState>,
    request: axum::extract::Request,
) -> Response {
    let body = axum::body::to_bytes(request.into_body(), 16 * 1024)
        .await
        .unwrap_or_default();
    let request: TailscaleEnableRequest = serde_json::from_slice(&body).unwrap_or_default();
    let mut auth_key = request.auth_key.trim().to_owned();
    let settings = state.repo.get_settings_raw().unwrap_or_default();
    if auth_key.is_empty() {
        auth_key = settings
            .get("tailscaleAuthKey")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
    }
    let Some(binary) = state.process_runner.find("tailscale") else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"Tailscale CLI is not installed or detected on your system path"})),
        )
            .into_response();
    };
    if !auth_key.is_empty() {
        let repo = state.repo.clone();
        let saved = auth_key.clone();
        let _ = tokio::task::spawn_blocking(move || {
            let mut settings = repo.get_settings_raw()?;
            settings.insert("tailscaleAuthKey".into(), Value::String(saved));
            repo.update_settings_raw(&settings)
        })
        .await;
        if let Err(error) = state
            .process_runner
            .run(
                binary.to_string_lossy().as_ref(),
                &[
                    "up".into(),
                    format!("--authkey={auth_key}"),
                    "--accept-routes".into(),
                ],
                Duration::from_secs(30),
            )
            .await
        {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error":format!("Tailscale auth key rejected: {error}")})),
            )
                .into_response();
        }
    } else {
        let status = state
            .process_runner
            .run(
                binary.to_string_lossy().as_ref(),
                &["status".into(), "--json".into()],
                Duration::from_secs(3),
            )
            .await
            .ok()
            .and_then(|output| serde_json::from_slice::<TailscaleStatus>(&output.stdout).ok());
        if !status
            .as_ref()
            .is_some_and(|status| status.backend_state == "Running")
        {
            let auth_url = if let Some(status) =
                status.as_ref().filter(|status| !status.auth_url.is_empty())
            {
                status.auth_url.clone()
            } else {
                state
                    .process_runner
                    .run(
                        binary.to_string_lossy().as_ref(),
                        &["up".into(), "--reset".into()],
                        Duration::from_secs(10),
                    )
                    .await
                    .ok()
                    .and_then(|output| extract_login_url(&String::from_utf8_lossy(&output.stdout)))
                    .unwrap_or_default()
            };
            if !auth_url.is_empty() {
                return (
                    StatusCode::OK,
                    Json(json!({"success":false,"needsLogin":true,"authUrl":auth_url})),
                )
                    .into_response();
            }
            return (StatusCode::BAD_REQUEST, Json(json!({"error":"Tailscale daemon is not running or logged in. Run 'tailscale up' to log in."}))).into_response();
        }
    }
    let _ = state
        .process_runner
        .run(
            binary.to_string_lossy().as_ref(),
            &["funnel".into(), "--bg".into(), "reset".into()],
            Duration::from_secs(20),
        )
        .await;
    let port = state.config.port.max(1);
    let result = state
        .process_runner
        .run(
            binary.to_string_lossy().as_ref(),
            &["funnel".into(), "--bg".into(), port.to_string()],
            Duration::from_secs(20),
        )
        .await;
    if let Err(error) = result {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":format!("Failed to start Tailscale funnel: {error}")})),
        )
            .into_response();
    }
    let status = state
        .process_runner
        .run(
            binary.to_string_lossy().as_ref(),
            &["status".into(), "--json".into()],
            Duration::from_secs(3),
        )
        .await
        .ok()
        .and_then(|output| serde_json::from_slice::<TailscaleStatus>(&output.stdout).ok());
    let Some(status) = status.filter(|status| !status.self_node.dns_name.is_empty()) else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":"Tailscale funnel started but failed to retrieve DNS name"})),
        )
            .into_response();
    };
    let url = format!(
        "https://{}",
        status.self_node.dns_name.trim_end_matches('.')
    );
    let repo = state.repo.clone();
    let saved = url.clone();
    let _ = tokio::task::spawn_blocking(move || {
        let mut settings = repo.get_settings_raw()?;
        settings.insert("tailscaleEnabled".into(), Value::Bool(true));
        settings.insert("tailscaleUrl".into(), Value::String(saved));
        repo.update_settings_raw(&settings)
    })
    .await;
    (
        StatusCode::OK,
        Json(json!({"success":true,"tunnelUrl":url})),
    )
        .into_response()
}

fn extract_login_url(text: &str) -> Option<String> {
    text.split_whitespace()
        .find(|part| part.starts_with("https://login.tailscale.com/"))
        .map(|part| part.trim_end_matches(['.', ',']).to_owned())
}

#[cfg(test)]
#[path = "tunnels_go_tests.rs"]
mod go_tests;

async fn disable_tailscale(State(state): State<ApiState>) -> Response {
    if let Some(binary) = state.process_runner.find("tailscale") {
        let _ = state
            .process_runner
            .run(
                binary.to_string_lossy().as_ref(),
                &["funnel".into(), "--bg".into(), "reset".into()],
                Duration::from_secs(10),
            )
            .await;
    }
    disable_setting(state, "tailscaleEnabled", "tailscaleUrl").await
}

async fn disable_setting(state: ApiState, enabled: &str, url: &str) -> Response {
    let repo = state.repo.clone();
    let enabled = enabled.to_owned();
    let url = url.to_owned();
    let result = tokio::task::spawn_blocking(move || {
        let mut settings = repo.get_settings_raw()?;
        settings.insert(enabled, serde_json::Value::Bool(false));
        settings.insert(url, serde_json::Value::String(String::new()));
        repo.update_settings_raw(&settings)
    })
    .await;
    match result {
        Ok(Ok(())) => (StatusCode::OK, Json(json!({"success":true}))).into_response(),
        _ => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":"failed to update tunnel settings"})),
        )
            .into_response(),
    }
}
