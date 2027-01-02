use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
};
use chrono::Utc;
use busbar_resilience::fetchgate::Gate;
use serde_json::{Map, Value, json};
use std::{sync::LazyLock, time::Duration};

use super::{
    credentials::{self, Credentials},
    live::{self, Endpoints, UsageResult},
    quota_hooks,
};
use crate::{ApiState, media::error_json::json_error};

/// Process-wide pacing and upstream URLs for live quota reads.
///
/// The quota tracker refreshes every visible connection in one tick, so ten
/// accounts behind one office IP fired ten quota reads within milliseconds;
/// Google answered 429, which the chat path reads as real exhaustion. The floor
/// is 250ms plus up to 120ms of jitter, applied only to the start of a request.
pub(super) struct UsageRuntime {
    pub endpoints: Endpoints,
    pub gate: Gate,
}

impl Default for UsageRuntime {
    fn default() -> Self {
        Self {
            endpoints: Endpoints::default(),
            gate: Gate::new(Duration::from_millis(250), Duration::from_millis(120)),
        }
    }
}

pub(super) static RUNTIME: LazyLock<UsageRuntime> = LazyLock::new(UsageRuntime::default);

pub(super) fn dashboard_routes() -> Router<ApiState> {
    Router::new().route("/api/usage/{connection_id}", get(connection_usage))
}

async fn connection_usage(State(state): State<ApiState>, Path(id): Path<String>) -> Response {
    usage_response(&state, &RUNTIME, &id).await
}

fn plain_error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({"error": message}))).into_response()
}

/// Attaches burn-rate fields to the quota rows the estimator tracks: a row keyed
/// like a tracked window gains burnFractionPerHour plus the reset and observation
/// times the rate was measured against. Rows without a tracked rate are untouched.
fn attach_burn_rates(id: &str, response: &mut Value) {
    let rates = busbar_chat::quota::rates_for(id);
    if rates.is_empty() {
        return;
    }
    let Some(quotas) = response.get_mut("quotas").and_then(Value::as_object_mut) else {
        return;
    };
    for (key, row) in quotas.iter_mut() {
        let (Some(rate), Some(row)) = (rates.get(key), row.as_object_mut()) else {
            continue;
        };
        let stamp =
            |time: chrono::DateTime<Utc>| json!(time.format("%Y-%m-%dT%H:%M:%SZ").to_string());
        row.insert("burnFractionPerHour".into(), json!(rate.fraction_per_hour));
        row.insert("burnResetAt".into(), stamp(rate.reset_at));
        row.insert("burnObservedAt".into(), stamp(rate.observed_at));
    }
}

fn write_usage(id: &str, mut response: Value) -> Response {
    attach_burn_rates(id, &mut response);
    Json(response).into_response()
}

/// A captured header quota rendered in the shape the per-provider fetchers return.
fn header_quota_response(provider: &str, snap: &busbar_resilience::headerquota::Snapshot) -> Value {
    let mut row = json!({
        "used": live::jn(snap.used), "total": live::jn(snap.total),
        "resetAt": null, "unlimited": false, "remainingPercentage": 0,
    });
    if snap.total > 0.0 {
        row["remainingPercentage"] = live::jn((100.0 * (1.0 - snap.used / snap.total)).max(0.0));
    }
    if !snap.reset_at.is_empty() {
        row["resetAt"] = json!(snap.reset_at);
    }
    json!({"plan": provider, "quotas": {"daily": row}, "source": "response-headers"})
}

/// A client's connection has the client's own switch; its row switch is not the one it uses.
pub(super) fn switched_on(conn: &busbar_db::repo::ProviderConnection) -> bool {
    if busbar_auth::client_routes::connection_owner(&conn.data).is_some() {
        crate::providers::client_active(&conn.data)
    } else {
        conn.is_active == 1
    }
}

/// The usage read for one connection: header-captured quota when fresh,
/// otherwise a paced live fetch with a pre-read refresh and one forced retry.
pub(super) async fn usage_response(state: &ApiState, runtime: &UsageRuntime, id: &str) -> Response {
    let conn = match state.repo.get_provider_connection_by_id(id) {
        Ok(Some(conn)) => conn,
        Ok(None) => return json_error(StatusCode::NOT_FOUND, "connection not found"),
        Err(error) => return json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
    };
    // A turned-off connection is never read against upstream: the empty-quota
    // answer it used to fall through to read as real exhaustion.
    if !switched_on(&conn) {
        return plain_error(StatusCode::BAD_REQUEST, "Connection is turned off.");
    }
    let mut data = serde_json::from_str::<Value>(&conn.data).unwrap_or(Value::Null);
    // A quota captured from response headers is preferred over a live call: the
    // numbers arrived on traffic the gateway already served.
    if let Some(snap) = busbar_resilience::headerquota::snapshot_for(id)
        && snap.fresh(std::time::SystemTime::now())
    {
        return write_usage(id, header_quota_response(&conn.provider, &snap));
    }
    // A client that gave up while queued drops this future, so no upstream
    // request is spent on a response nobody reads.
    if runtime.gate.acquire(None).await.is_err() {
        return json_error(StatusCode::INTERNAL_SERVER_ERROR, "quota fetch gate closed");
    }
    let mut creds = Credentials::new(
        &conn.provider,
        data.as_object().cloned().unwrap_or_default(),
    );
    // A pre-read refresh only makes sense inside the expiry window; otherwise the
    // single retry below is the one attempt.
    let mut pre_read = credentials::RefreshOutcome::default();
    if creds.needs_refresh() {
        pre_read = credentials::run_usage_refresh(state, &conn, &mut creds).await;
        if let Some(error) = &pre_read.error {
            tracing::warn!(provider = %conn.provider, conn = %id, error = %error, "usage credential refresh failed");
        }
        data = Value::Object(creds.raw.clone());
    }
    let read_started = Utc::now();
    // A MiniMax Code desktop-lease connection stores no token of its own.
    live::apply_minimax_lease(&conn.provider, &conn.auth_type, &mut data).await;

    let client = &state.http;
    let fetched =
        live::fetch_provider_usage(client, &runtime.endpoints, &conn.provider, &data).await;
    if let Some(res) = &fetched
        && !pre_read.attempted
        && credentials::is_auth_expired_message(&res.message)
    {
        // A stored access token can age out while the refresh token is still good:
        // force-refresh and retry exactly once.
        let retry = credentials::run_usage_refresh(state, &conn, &mut creds).await;
        if let Some(error) = &retry.error {
            tracing::warn!(provider = %conn.provider, conn = %id, error = %error, "forced usage credential refresh failed");
        } else if retry.refreshed {
            data = Value::Object(creds.raw.clone());
            if let Some(retried) =
                live::fetch_provider_usage(client, &runtime.endpoints, &conn.provider, &data).await
            {
                quota_hooks::recover_claude_locks(state, &conn, &retried);
                quota_hooks::release_rate_limit_locks(state, id, &retried, read_started);
                quota_hooks::release_billing_holdout(state, id, &retried, read_started);
                quota_hooks::sync_claude_extra_usage(&state.repo, id, &retried);
                return write_usage(id, shown(&conn.provider, id, retried).to_response());
            }
        }
    }
    if let Some(res) = fetched {
        quota_hooks::sync_codex_plan(state, &conn, &data, &res.plan).await;
        quota_hooks::recover_claude_locks(state, &conn, &res);
        quota_hooks::release_rate_limit_locks(state, id, &res, read_started);
        quota_hooks::release_billing_holdout(state, id, &res, read_started);
        quota_hooks::sync_claude_extra_usage(&state.repo, id, &res);
        return write_usage(id, shown(&conn.provider, id, res).to_response());
    }

    // Antigravity quota resolution (dashboard presentation with tier check and
    // weekly overlay). agy-acp reads the same Google quota RPCs.
    if (conn.provider == "antigravity" || conn.provider == "agy-acp") && data.is_object() {
        let (token, project) = antigravity_usage_token(state, &conn.provider, &data).await;
        if !token.is_empty() {
            // The gate slot above is already held; a second one would queue every
            // account behind two consecutive gaps for one burst of upstream reads.
            let res = match tokio::time::timeout(
                Duration::from_secs(30),
                live::fetch_antigravity_usage(client, &runtime.endpoints, &token, &project),
            )
            .await
            {
                Ok(res) => res,
                Err(_) => UsageResult::message("Antigravity error: request timed out"),
            };
            quota_hooks::release_rate_limit_locks(state, id, &res, read_started);
            quota_hooks::release_billing_holdout(state, id, &res, read_started);
            return write_usage(id, res.to_response());
        }
    }
    write_usage(id, lock_fallback(&conn.provider, &data))
}

/// What the page shows for a reading. The hooks get the reading itself: windows remembered from
/// earlier answers are no evidence that a lock may be released.
fn shown(provider: &str, id: &str, res: UsageResult) -> UsageResult {
    if provider == "claude" { live::with_seen_windows(id, res) } else { res }
}

/// Connections with a rate limit or model locks in their data: each lock is a
/// zero-remaining row until it expires.
fn lock_fallback(provider: &str, data: &Value) -> Value {
    let mut quotas = Map::new();
    if let Some(reset) = data
        .get("rateLimitedUntil")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
    {
        quotas.insert(
            "default".into(),
            json!({"remainingPercentage":0,"resetAt":reset,"displayName":provider}),
        );
    }
    for (key, value) in data.as_object().into_iter().flatten() {
        let Some(model) = key
            .strip_prefix("modelLock_")
            .filter(|model| !model.is_empty())
        else {
            continue;
        };
        let Some(reset) = value.as_str().filter(|value| !value.is_empty()) else {
            continue;
        };
        quotas.insert(
            model.to_owned(),
            json!({"remainingPercentage":0,"resetAt":reset,"displayName":model}),
        );
    }
    json!({"plan": provider, "quotas": quotas})
}

/// Google token and project for the quota RPCs. agy-acp connections either carry
/// their own token or reference an antigravity source connection.
pub(super) async fn antigravity_usage_token(
    state: &ApiState,
    provider: &str,
    data: &Value,
) -> (String, String) {
    let text = |value: &Value, key: &str| {
        value
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    let (token, project) = (text(data, "accessToken"), text(data, "projectId"));
    if provider != "agy-acp" || !token.is_empty() {
        return (token, project);
    }
    let source = [
        data.pointer("/providerSpecificData/sourceConnection"),
        data.get("sourceConnection"),
    ]
    .into_iter()
    .flatten()
    .filter_map(Value::as_str)
    .find(|source| !source.is_empty())
    .unwrap_or_default();
    if source.is_empty() {
        return (token, project);
    }
    let Ok(Some(src)) = state.repo.get_provider_connection_by_id(source) else {
        return (token, project);
    };
    if src.provider != "antigravity" {
        return (token, project);
    }
    let Ok(Value::Object(raw)) = serde_json::from_str::<Value>(&src.data) else {
        return (token, project);
    };
    let mut creds = Credentials::new("antigravity", raw);
    if creds.needs_refresh() {
        credentials::run_usage_refresh(state, &src, &mut creds).await;
    }
    (
        text(&Value::Object(creds.raw.clone()), "accessToken"),
        text(&Value::Object(creds.raw), "projectId"),
    )
}

#[cfg(test)]
mod tests;
