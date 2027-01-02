//! Side effects a healthy usage read has on the connection row: releasing 429
//! cooldowns and 402 hold-outs the reading proves stale, recovering Claude
//! locks, and syncing the Codex plan tier.

use std::sync::Arc;

use chrono::{DateTime, Utc};
use busbar_db::repo::{ProviderConnection, Repo};
use serde_json::{Map, Value};

use super::live::{
    ClaudeUrls, UsageResult, claude_usage_available, fetch_claude_usage, usage_finite_num,
};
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

/// True when a read shows money in a wallet. One funded balance pays for requests, whatever the
/// other currencies or the spent plan windows say.
fn usage_shows_credit(quotas: &Map<String, Value>) -> bool {
    quotas
        .values()
        .filter(|row| row.get("isCreditBalance").and_then(Value::as_bool) == Some(true))
        .any(|row| {
            let amount = |key: &str| usage_finite_num(row.get(key));
            amount("remaining")
                .or_else(|| Some(amount("total")? - amount("used").unwrap_or(0.0)))
                .is_some_and(|left| left > 0.0)
        })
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
    state
        .repo
        .edit_connection_data(id, |data| {
            let mut changed = false;
            for (key, value) in data.iter_mut() {
                if key.starts_with("modelLock_") && !value.is_null() {
                    *value = Value::Null;
                    changed = true;
                }
            }
            changed
        })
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
    if !(usage_shows_capacity(&res.quotas) || status == 402 && usage_shows_credit(&res.quotas)) {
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
    // An extra-usage park is not a rate limit: open windows do not end it.
    let cooling = data.get("rateLimitedUntil").is_some_and(live)
        && busbar_db::repo::claude_extra_usage_park(&conn.data).is_none();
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

/// Busbar `buildClaudeExtraUsageConnectionUpdate`: parks the account while usage says extra usage
/// is queued and lifts the park once it says otherwise. A read without `extraUsage` (failed or
/// unreadable) is no evidence: the row stays as it is, so an unparked account keeps serving.
pub(super) fn sync_claude_extra_usage(repo: &Repo, id: &str, res: &UsageResult) {
    let Some(extra) = res.extra.get("extraUsage") else {
        return;
    };
    let queued_until = (extra.get("queued") == Some(&Value::Bool(true))).then(|| {
        let now = Utc::now();
        let reset = |row: &Value| {
            let at = DateTime::parse_from_rfc3339(row.get("resetAt")?.as_str()?).ok()?;
            Some(at.with_timezone(&Utc)).filter(|at| *at > now)
        };
        res.quotas
            .get("session (5h)")
            .and_then(reset)
            .or_else(|| res.quotas.values().filter_map(reset).min())
            .unwrap_or_else(|| now + chrono::Duration::minutes(5))
    });
    if let Err(error) = repo.sync_claude_extra_usage(id, queued_until) {
        tracing::warn!(conn = %id, error = %error, "claude extra usage sync failed");
    }
}

/// The check the server runs after a `claude` account served a request (Busbar
/// `syncClaudeExtraUsageStateAfterRequest`), in the background and on the account's own egress.
/// The usage read is cached for a minute per token.
pub fn claude_extra_usage_sync(urls: ClaudeUrls) -> busbar_chat::AfterServed {
    let urls = Arc::new(urls);
    Arc::new(move |state, connection| {
        if !busbar_db::repo::claude_extra_usage_blocked(&connection.data) {
            return;
        }
        let (state, urls, id) = (state.clone(), urls.clone(), connection.id.clone());
        tokio::spawn(async move {
            // Re-read: the request may have refreshed the token.
            let Ok(Some(conn)) = state.repo.get_provider_connection_by_id(&id) else {
                return;
            };
            let data = busbar_chat::conn_data::parse_connection_data(&conn.data).unwrap_or_default();
            let memo = busbar_db::repo::RequestMemo::new();
            let Ok(egress) =
                busbar_chat::service::resolve_connection_egress(&state, &conn, "claude", None, &memo)
            else {
                return;
            };
            let Ok(client) = state
                .egress_client(&egress.route, &urls.usage, data.allow_private_networking)
                .await
            else {
                return;
            };
            let res = fetch_claude_usage(&client, &urls, &data.access_token).await;
            sync_claude_extra_usage(&state.repo, &id, &res);
        });
    })
}

const VALID_CODEX_PLANS: [&str; 6] = ["free", "plus", "pro", "team", "enterprise", "edu"];

/// Writes the live plan Codex usage reported onto the connection row when it
/// differs from what is stored. A plan outside the valid set never clobbers a
/// stored tier.
pub(super) async fn sync_codex_plan(
    state: &ApiState,
    conn: &ProviderConnection,
    data: &Value,
    plan: &str,
) {
    if conn.provider != "codex" {
        return;
    }
    let plan = plan.trim().to_lowercase();
    if !VALID_CODEX_PLANS.contains(&plan.as_str()) {
        return;
    }
    // A non-string stored value counts as different: overwriting it is the repair.
    let stored = |data: Option<&Value>| {
        data.and_then(|psd| psd.get("chatgptPlanType"))
            .and_then(Value::as_str)
            == Some(plan.as_str())
    };
    if stored(data.get("providerSpecificData")) {
        return;
    }
    // `data` was read before the usage call: write the one field onto the row as it is now.
    let _lock = busbar_chat::service::lock_oauth_connection(&conn.id).await;
    if let Err(error) = state.repo.edit_connection_data(&conn.id, |row| {
        if stored(row.get("providerSpecificData")) {
            return false;
        }
        let psd = row
            .entry("providerSpecificData")
            .or_insert(Value::Null);
        if !psd.is_object() {
            *psd = Value::Object(Map::new());
        }
        psd["chatgptPlanType"] = Value::String(plan.clone());
        true
    }) {
        tracing::warn!(conn = %conn.id, plan, error = %error, "sync codex plan type failed");
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use axum::{Router, routing::get};
    use busbar_chat::{ChatState, connections::SelectCtx};
    use busbar_db::{Db, repo::Repo, schema::ensure_core_schema};

    use super::*;

    /// The usage endpoint: answers what `reply` holds, and counts reads.
    async fn usage_server(reply: Arc<Mutex<(u16, String)>>) -> ClaudeUrls {
        let app = Router::new().route(
            "/usage",
            get(move || {
                let (status, body) = reply.lock().unwrap().clone();
                async move { (axum::http::StatusCode::from_u16(status).unwrap(), body) }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        ClaudeUrls {
            usage: format!("{base}/usage"),
            profile: format!("{base}/profile"),
        }
    }

    fn state(token: &str, psd: Value) -> (tempfile::TempDir, ChatState) {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(dir.path().join("usage.sqlite")).unwrap();
        ensure_core_schema(&db).unwrap();
        let repo = Arc::new(Repo::new(db.clone()));
        let data = serde_json::json!({
            "accessToken": token, "allowPrivateNetworking": true, "providerSpecificData": psd,
        });
        repo.create_provider_connection("c1", "claude", "oauth", "Claude", None, data.as_object().unwrap())
            .unwrap();
        (dir, ChatState::new(db, repo))
    }

    fn row(state: &ChatState) -> ProviderConnection {
        state.repo.get_provider_connection_by_id("c1").unwrap().unwrap()
    }

    fn served(state: &ChatState) -> bool {
        state
            .get_best_connection("claude", "", &[], "claude-sonnet-5-5", &SelectCtx::default())
            .is_ok()
    }

    const QUEUED: &str = r#"{"extra_usage":{"queued":true},"five_hour":{"utilization":100,"resets_at":"2099-01-01T00:00:00Z"}}"#;

    async fn until(state: &ChatState, want: impl Fn(&str) -> bool) -> bool {
        for _ in 0..200 {
            if want(&row(state).data) {
                return true;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        false
    }

    #[tokio::test]
    async fn queued_extra_usage_parks_the_account_until_the_owner_allows_it() {
        let reply = Arc::new(Mutex::new((200, QUEUED.to_owned())));
        let urls = usage_server(reply).await;
        let (_dir, state) = state("tok-park", serde_json::json!({}));
        assert!(served(&state));
        claude_extra_usage_sync(urls)(&state, &row(&state));
        assert!(until(&state, |data| data.contains("2099-01-01T00:00:00")).await);
        assert!(!served(&state), "a parked account was picked");
        // A request already in flight must not unpark it.
        state.repo.connection_served("c1", &["claude-sonnet-5-5"]).unwrap();
        assert!(!served(&state));
        let mut data: Value = serde_json::from_str(&row(&state).data).unwrap();
        data["providerSpecificData"]["blockExtraUsage"] = false.into();
        state.repo.update_connection_data("c1", data.as_object().unwrap()).unwrap();
        assert!(served(&state), "the opt-in did not lift the park");
    }

    #[tokio::test]
    async fn only_a_readable_reading_changes_the_park() {
        let reply = Arc::new(Mutex::new((500, "down".to_owned())));
        let urls = usage_server(reply.clone()).await;
        let (_dir, state) = state("tok-unknown", serde_json::json!({}));
        let client = reqwest::Client::new();
        // Unknown state: an unparked account keeps serving, as in Busbar.
        let res = fetch_claude_usage(&client, &urls, "tok-unknown").await;
        sync_claude_extra_usage(&state.repo, "c1", &res);
        assert!(served(&state));
        state.repo.sync_claude_extra_usage("c1", Some(Utc::now() + chrono::Duration::hours(1))).unwrap();
        sync_claude_extra_usage(&state.repo, "c1", &res);
        assert!(!served(&state), "a failed read lifted the park");
        *reply.lock().unwrap() =
            (200, r#"{"extra_usage":null,"five_hour":{"utilization":10}}"#.to_owned());
        let res = fetch_claude_usage(&client, &urls, "tok-unknown").await;
        sync_claude_extra_usage(&state.repo, "c1", &res);
        assert!(served(&state), "billing stopped but the park stayed");
    }
}
