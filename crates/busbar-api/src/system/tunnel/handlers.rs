//! Dashboard routes for the Cloudflare tunnel (Go `internal/handlers/dashboard/tunnel.go`).

use axum::{
    Json,
    body::Bytes,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use chrono::SecondsFormat;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::cloudflare::CloudflareOptions;
use super::manager::{Error, Options};
use super::state::{MODE_AUTO, MODE_NAMED, MODE_QUICK};
use crate::ApiState;

const ENABLE_BODY_LIMIT: usize = 64 << 10;

fn text(settings: &Map<String, Value>, key: &str) -> String {
    settings
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn flag(settings: &Map<String, Value>, key: &str) -> Option<bool> {
    settings.get(key).and_then(Value::as_bool)
}

/// Next's flat `{ error: "message" }` shape, which the dashboard UI reads as text.
fn plain_error(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({"error": message.into()}))).into_response()
}

fn update_settings(state: &ApiState, updates: Value) -> Result<(), String> {
    let Value::Object(updates) = updates else {
        return Ok(());
    };
    state
        .repo
        .update_settings_raw(&updates)
        .map_err(|e| e.to_string())
}

/// The `tunnel` object of `GET /api/tunnel/status`. The status comes from the tunnel service,
/// which probes the recorded PID rather than trusting the stored URL: a settings flag with no
/// live process is a dead tunnel, and the dashboard must show that.
///
/// The stored credentials are returned so the form can be repopulated after a restore; they
/// travel over the dashboard session, which is already authenticated.
pub(in crate::system) async fn tunnel_json(
    state: &ApiState,
    settings: &Map<String, Value>,
) -> Value {
    let service = super::service_for(&state.config);
    // Fallback only: the state file is the authority for the live hostname, this value just
    // gives a gateway restored from a database backup an address to show.
    let status = service
        .status(
            flag(settings, "tunnelEnabled").unwrap_or(false),
            &text(settings, "tunnelUrl"),
            &text(settings, "tunnelCustomDomain"),
        )
        .await;
    json!({
        "enabled": status.enabled,
        "settingsEnabled": status.settings_enabled,
        "tunnelUrl": status.tunnel_url,
        "shortId": status.short_id,
        "publicUrl": status.public_url,
        "running": status.running,
        "mode": status.mode,
        "customDomain": status.custom_domain,
        "workerUrl": service.worker_url(),
        "previousUrl": status.previous_url,
        "rotatedAt": status.rotated_at.to_rfc3339_opts(SecondsFormat::AutoSi, true),
        "state": status.state,
        "reconnecting": service.is_reconnecting(),
        "token": text(settings, "tunnelToken"),
        "cfApiToken": text(settings, "tunnelCfApiToken"),
    })
}

/// Every field is optional so a caller that posts nothing still gets a quick tunnel.
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct EnableRequest {
    short_id: String,
    token: String,
    custom_domain: String,
    protocol: String,
    /// Switches the enable into auto-provisioning.
    cf_api_token: String,
    /// Optional: the first account the token reaches is used when empty.
    cf_account_id: String,
    /// The domain hosting the hostname, e.g. `example.com`.
    cf_zone: String,
}

fn mode_of(req: &EnableRequest) -> &'static str {
    if !req.cf_api_token.trim().is_empty() {
        MODE_AUTO
    } else if !req.token.trim().is_empty() {
        MODE_NAMED
    } else {
        MODE_QUICK
    }
}

/// Refuses to expose the gateway while login or the API key is unconfigured: an
/// internet-reachable dashboard on its default password must never happen by accident.
pub(super) fn safety_gate(settings: &Map<String, Value>) -> Option<&'static str> {
    if !flag(settings, "requireLogin").unwrap_or(true) {
        return Some(
            "security required: enable \"Require login\" and set a custom password before activating the tunnel",
        );
    }
    if busbar_auth::api_key_optional(settings) {
        return Some("security required: enable \"Require API key\" before activating the tunnel");
    }
    None
}

/// `POST /api/tunnel/enable`: reuse a healthy tunnel, otherwise download cloudflared if needed,
/// spawn it, register the short id, and wait until the public URL answers.
pub(in crate::system) async fn enable_tunnel(
    State(state): State<ApiState>,
    body: Bytes,
) -> Response {
    // An empty or unreadable body is valid: "quick tunnel, generated id".
    let body = &body[..body.len().min(ENABLE_BODY_LIMIT)];
    let req: EnableRequest = serde_json::from_slice(body).unwrap_or_default();

    let settings = state.repo.get_settings_raw().unwrap_or_default();
    if let Some(message) = safety_gate(&settings) {
        return plain_error(StatusCode::BAD_REQUEST, message);
    }
    let service = super::service_for(&state.config);
    // Read here because the settings row is this handler's, not the module's; applying it
    // before the enable means a rotation mid-tunnel registers with the service the initial
    // enable used.
    if let Some(url) = settings.get("tunnelWorkerUrl").and_then(Value::as_str) {
        service.set_worker_url(url);
    }

    // Both credentials are persisted so a restored configuration works without being set up
    // again; the status endpoint does not echo them back to the connector.
    if !req.token.trim().is_empty()
        && let Err(e) = update_settings(&state, json!({"tunnelToken": req.token}))
    {
        tracing::warn!(error = %e, "could not persist tunnel token; a restore will need it re-entered");
    }
    if !req.cf_api_token.trim().is_empty()
        && let Err(e) = update_settings(&state, json!({"tunnelCfApiToken": req.cf_api_token}))
    {
        tracing::warn!(error = %e, "could not persist Cloudflare API token; Auto Setup will need it re-entered");
    }

    let mode = mode_of(&req);
    let short_id = req.short_id.clone();
    let custom_domain = req.custom_domain.clone();
    let options = Options {
        custom_short_id: req.short_id,
        token: req.token,
        custom_domain: req.custom_domain.clone(),
        protocol: req.protocol,
        cloudflare: CloudflareOptions {
            api_token: req.cf_api_token,
            account_id: req.cf_account_id,
            zone: req.cf_zone,
            hostname: req.custom_domain,
        },
    };
    // Detached from the request on purpose: the enable waits out its own budgets (90s for the
    // URL, 60s for the health probe), and a browser that gave up waiting must not cancel it
    // mid-flight and leave a live connector behind. The operator's cancel is the disable route.
    let outcome = tokio::spawn(async move { service.enable(options).await }).await;
    let result = match outcome {
        Ok(result) => result,
        Err(e) => Err(Error::Other(format!("tunnel.Enable: {e}"))),
    };
    let res = match result {
        Ok(res) => res,
        // A start in flight is a retry hint, not a failure. Retrying here would spawn a second
        // cloudflared and earn a Cloudflare 429.
        Err(Error::SpawnInProgress) => {
            return plain_error(
                StatusCode::CONFLICT,
                "A tunnel start is already in progress. Wait for it to finish instead of starting another.",
            );
        }
        Err(e) => {
            // The dashboard toast disappears; the console log is where the cause survives.
            tracing::error!(error = %e, %short_id, mode, "tunnel enable failed");
            return plain_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
        }
    };
    tracing::info!(tunnel_url = %res.tunnel_url, public_url = %res.public_url, short_id = %res.short_id, "tunnel enable succeeded");

    // The URL is deliberately not stored: the state file is the only record of the live
    // hostname, and a copy in settings goes stale on the first rotation.
    let _ = update_settings(
        &state,
        json!({"tunnelEnabled": true, "tunnelCustomDomain": custom_domain}),
    );
    Json(json!({
        "success": true,
        "tunnelUrl": res.tunnel_url,
        "shortId": res.short_id,
        "publicUrl": res.public_url,
        "mode": res.mode,
        "alreadyRunning": res.already_running,
    }))
    .into_response()
}

/// `POST /api/tunnel/disable`.
pub(in crate::system) async fn disable_tunnel(State(state): State<ApiState>) -> Response {
    if let Err(e) = super::service_for(&state.config).disable().await {
        return plain_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    let _ = update_settings(&state, json!({"tunnelEnabled": false}));
    Json(json!({"success": true})).into_response()
}

/// `POST /api/tunnel/repair-origin`: rewrites the tunnel's ingress rule to point at this
/// gateway's own port, for a gateway whose port changed or whose configuration was restored
/// from another machine.
pub(in crate::system) async fn repair_origin(State(state): State<ApiState>) -> Response {
    let settings = state.repo.get_settings_raw().unwrap_or_default();
    let token = text(&settings, "tunnelCfApiToken");
    if token.trim().is_empty() {
        return plain_error(
            StatusCode::BAD_REQUEST,
            "repairing the origin needs the Cloudflare API token saved from Auto Setup — it is what authorises the change",
        );
    }
    let hostname = text(&settings, "tunnelCustomDomain");
    if hostname.trim().is_empty() {
        return plain_error(
            StatusCode::BAD_REQUEST,
            "no public hostname is configured, so there is no ingress rule to repair",
        );
    }
    let port = if state.config.port > 0 {
        state.config.port
    } else {
        20130
    };
    let opts = CloudflareOptions {
        api_token: token,
        account_id: text(&settings, "tunnelCfAccountId"),
        zone: text(&settings, "tunnelCfZone"),
        hostname: hostname.clone(),
    };
    let service = super::service_for(&state.config);
    let tunnel_id = match service.cloudflare.find_tunnel_id_by_name(&opts).await {
        Ok(id) => id,
        Err(e) => {
            return plain_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("could not find the tunnel on Cloudflare: {e}"),
            );
        }
    };
    if let Err(e) = service
        .cloudflare
        .repair_tunnel_ingress(&opts, &tunnel_id, port)
        .await
    {
        tracing::error!(%hostname, port, error = %e, "origin repair failed");
        return plain_error(StatusCode::INTERNAL_SERVER_ERROR, e);
    }
    tracing::info!(%hostname, port, %tunnel_id, "origin repaired");
    Json(json!({"success": true, "hostname": hostname, "port": port, "tunnelId": tunnel_id}))
        .into_response()
}
