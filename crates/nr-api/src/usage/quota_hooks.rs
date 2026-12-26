//! Side effects a healthy usage read has on the connection row: releasing 429
//! cooldowns and 402 hold-outs the reading proves stale, recovering Claude
//! locks, and syncing the Codex plan tier.

use chrono::{DateTime, Utc};
use nr_db::repo::ProviderConnection;
use serde_json::{Map, Value};

use super::live::{UsageResult, claude_usage_available, usage_finite_num};
use crate::ApiState;

/// True when a read measured at least one quota window and none is exhausted:
/// the only shape that proves the limit behind a lock is gone. A payload of
/// unlimited-only windows measured nothing.
pub(super) fn usage_shows_capacity(quotas: &Map<String, Value>) -> bool {
    let mut measured = 0;
    for window in quotas.values().filter_map(Value::as_object) {
        if window.get("unlimited").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let pct = match usage_finite_num(window.get("remainingPercentage")) {
            Some(pct) => pct,
            None => {
                let (total, used) = (
                    usage_finite_num(window.get("total")),
                    usage_finite_num(window.get("used")),
                );
                match (total, used) {
                    (Some(total), Some(used)) if total > 0.0 => (total - used) / total * 100.0,
                    _ => continue,
                }
            }
        };
        measured += 1;
        if pct <= 0.0 {
            return false;
        }
    }
    measured > 0
}

/// HTTP status and timestamp of the error last recorded on a connection.
pub(super) fn connection_error_status(raw: &str) -> (i64, Option<DateTime<Utc>>) {
    let Ok(Value::Object(data)) = serde_json::from_str::<Value>(raw) else {
        return (0, None);
    };
    let Some(last) = data.get("lastError").and_then(Value::as_object) else {
        return (0, None);
    };
    let Some(status) = last.get("status").and_then(Value::as_f64) else {
        return (0, None);
    };
    let at = last
        .get("timestamp")
        .and_then(Value::as_str)
        .and_then(|ts| DateTime::parse_from_rfc3339(ts).ok())
        .map(|ts| ts.with_timezone(&Utc));
    (status as i64, at)
}

fn clear_model_locks(state: &ApiState, id: &str) -> Result<(), String> {
    let Some(conn) = state
        .repo
        .get_provider_connection_by_id(id)
        .map_err(|e| e.to_string())?
    else {
        return Ok(());
    };
    let Ok(Value::Object(mut data)) = serde_json::from_str::<Value>(&conn.data) else {
        return Ok(());
    };
    let locked: Vec<String> = data
        .iter()
        .filter(|(key, value)| key.starts_with("modelLock_") && !value.is_null())
        .map(|(key, _)| key.clone())
        .collect();
    if locked.is_empty() {
        return Ok(());
    }
    for key in locked {
        data.insert(key, Value::Null);
    }
    state
        .repo
        .update_connection_data(id, &data)
        .map_err(|e| e.to_string())
}

/// Drops a connection's lock when the payload shows its quota available again.
/// Only the named error status releases anything; an OAuth park is not touched,
/// and a newer error than the read start cancels the release.
fn release_on_usage(
    state: &ApiState,
    id: &str,
    res: &UsageResult,
    read_started: DateTime<Utc>,
    status: i64,
    label: &str,
) {
    if id.is_empty() || !res.message.is_empty() || res.quotas.is_empty() {
        return;
    }
    // Re-read the row: a fresh error may have landed while the usage call was in flight.
    let Ok(Some(conn)) = state.repo.get_provider_connection_by_id(id) else {
        return;
    };
    let (recorded, at) = connection_error_status(&conn.data);
    if recorded != status || at.is_some_and(|at| at > read_started) {
        return;
    }
    if !usage_shows_capacity(&res.quotas) {
        return;
    }
    if let Err(error) = clear_model_locks(state, id) {
        tracing::warn!(conn = %id, error = %error, "release {label} model locks failed");
        return;
    }
    if let Err(error) = state.repo.clear_connection_rate_limit(id) {
        tracing::warn!(conn = %id, error = %error, "release {label} cooldown failed");
        return;
    }
    tracing::info!(provider = %conn.provider, conn = %id, "quota available again, released {label} lock");
}

pub(super) fn release_rate_limit_locks(
    state: &ApiState,
    id: &str,
    res: &UsageResult,
    read_started: DateTime<Utc>,
) {
    release_on_usage(state, id, res, read_started, 429, "429");
}

pub(super) fn release_billing_holdout(
    state: &ApiState,
    id: &str,
    res: &UsageResult,
    read_started: DateTime<Utc>,
) {
    release_on_usage(state, id, res, read_started, 402, "402");
}

/// Releases the locks a live Claude reading proves stale. Windows the payload
/// still reports spent keep their lock; the account cooldown is lifted only when
/// the account-wide windows are the ones that reopened.
pub(super) fn recover_claude_locks(state: &ApiState, conn: &ProviderConnection, res: &UsageResult) {
    if res.plan != "Claude Code" {
        return;
    }
    let Ok(Value::Object(data)) = serde_json::from_str::<Value>(&conn.data) else {
        return;
    };
    let now = Utc::now();
    let live = |value: &Value| {
        value
            .as_str()
            .and_then(|stamp| DateTime::parse_from_rfc3339(stamp).ok())
            .is_some_and(|until| until.with_timezone(&Utc) > now)
    };
    let locks: Vec<&str> = data
        .iter()
        .filter_map(|(key, value)| key.strip_prefix("modelLock_").map(|model| (model, value)))
        .filter(|(model, value)| !model.is_empty() && live(value))
        .map(|(model, _)| model)
        .collect();
    let cooling = data.get("rateLimitedUntil").is_some_and(live);
    if locks.is_empty() && !cooling {
        return;
    }
    for model in locks {
        if !claude_usage_available(res, model) {
            continue;
        }
        match state.repo.unlock_connection_model(&conn.id, model) {
            Ok(()) => {
                tracing::info!(conn = %conn.id, model, "claude upstream reset detected, cleared model lock")
            }
            Err(error) => {
                tracing::warn!(conn = %conn.id, model, error = %error, "claude lock recovery failed")
            }
        }
    }
    if cooling && claude_usage_available(res, "") {
        match state.repo.clear_connection_rate_limit(&conn.id) {
            Ok(()) => {
                tracing::info!(conn = %conn.id, "claude upstream reset detected, cleared account cooldown")
            }
            Err(error) => {
                tracing::warn!(conn = %conn.id, error = %error, "claude cooldown recovery failed")
            }
        }
    }
}

const VALID_CODEX_PLANS: [&str; 6] = ["free", "plus", "pro", "team", "enterprise", "edu"];

/// Writes the live plan Codex usage reported onto the connection row when it
/// differs from what is stored. A plan outside the valid set never clobbers a
/// stored tier.
pub(super) fn sync_codex_plan(
    state: &ApiState,
    conn: &ProviderConnection,
    data: &mut Value,
    plan: &str,
) {
    if conn.provider != "codex" {
        return;
    }
    let plan = plan.trim().to_lowercase();
    if !VALID_CODEX_PLANS.contains(&plan.as_str()) {
        return;
    }
    let Some(root) = data.as_object_mut() else {
        return;
    };
    let mut psd = root
        .get("providerSpecificData")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    // A non-string stored value counts as different: overwriting it is the repair.
    if psd.get("chatgptPlanType").and_then(Value::as_str) == Some(plan.as_str()) {
        return;
    }
    psd.insert("chatgptPlanType".into(), Value::String(plan.clone()));
    root.insert("providerSpecificData".into(), Value::Object(psd));
    if let Err(error) = state.repo.update_connection_data(&conn.id, root) {
        tracing::warn!(conn = %conn.id, plan, error = %error, "sync codex plan type failed");
    }
}
