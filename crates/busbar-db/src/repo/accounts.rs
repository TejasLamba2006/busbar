use super::{Repo, data_map, fmt_ts, now_utc, parse_ts};
use crate::{CachedSql, Result, SqlExt};
use chrono::{Duration, Utc};
use rusqlite::OptionalExtension;
use serde_json::Value;

// Busbar `claudeExtraUsage.js`: a Claude account parked because its next request would bill as
// paid extra usage. The field values are what a Busbar database holds.
const EXTRA_USAGE_SOURCE: &str = "extra_usage";
const EXTRA_USAGE_MESSAGE: &str =
    "Claude extra usage was detected and blocked by this connection policy.";

fn is_extra_usage_state(data: &serde_json::Map<String, Value>) -> bool {
    // The message too: a later error rewrites `lastError` but leaves the source behind.
    data.get("lastErrorSource").and_then(Value::as_str) == Some(EXTRA_USAGE_SOURCE)
        && data.get("lastError").and_then(Value::as_str) == Some(EXTRA_USAGE_MESSAGE)
}

/// Whether the connection refuses paid extra usage: `blockExtraUsage` is on unless set `false`.
pub fn claude_extra_usage_blocked(raw: &str) -> bool {
    data_map(raw)
        .get("providerSpecificData")
        .and_then(|psd| psd.get("blockExtraUsage"))
        != Some(&Value::Bool(false))
}

/// `None` when the row carries no extra-usage park; otherwise until when it holds, `Some(None)`
/// when the owner has since allowed extra usage. `ignoreRateLimit` does not lift it: that flag
/// is about rate limits, not about billing.
pub fn claude_extra_usage_park(raw: &str) -> Option<Option<chrono::DateTime<Utc>>> {
    if !is_extra_usage_state(&data_map(raw)) {
        return None;
    }
    Some(connection_cooldown_until(raw).filter(|_| claude_extra_usage_blocked(raw)))
}

/// OAuth rejection backoff: five minutes doubled, capped at one day.
pub fn oauth_lock_delay(failures: u32) -> Duration {
    let n = failures.clamp(1, 16) - 1;
    let secs = 300_i64.saturating_mul(1_i64 << n);
    Duration::seconds(secs.min(86_400))
}
/// Connection OAuth lock timestamp; malformed or missing values fail open.
pub fn connection_oauth_lock_until(raw: &str) -> Option<chrono::DateTime<Utc>> {
    data_map(raw)
        .get("oauthLockedUntil")
        .and_then(Value::as_str)
        .and_then(parse_ts)
}
/// Connection account quota cooldown timestamp.
pub fn connection_cooldown_until(raw: &str) -> Option<chrono::DateTime<Utc>> {
    data_map(raw)
        .get("rateLimitedUntil")
        .and_then(Value::as_str)
        .and_then(parse_ts)
}

pub fn connection_account_lock_until(raw: &str) -> Option<chrono::DateTime<Utc>> {
    data_map(raw)
        .get("accountLockedUntil")
        .and_then(Value::as_str)
        .and_then(parse_ts)
}

pub fn connection_oauth_failures(raw: &str) -> u32 {
    data_map(raw)
        .get("oauthFailureCount")
        .and_then(Value::as_u64)
        .filter(|count| *count <= u32::MAX as u64)
        .unwrap_or(0) as u32
}

pub fn connection_requires_reauth(raw: &str) -> bool {
    data_map(raw).get("testStatus").and_then(Value::as_str) == Some("reauth_required")
}

pub fn connection_ignores_rate_limit(raw: &str) -> bool {
    data_map(raw)
        .get("ignoreRateLimit")
        .and_then(Value::as_bool)
        == Some(true)
}

pub fn connection_blocked_until(raw: &str) -> Option<chrono::DateTime<Utc>> {
    [
        connection_oauth_lock_until(raw),
        connection_cooldown_until(raw),
        connection_account_lock_until(raw),
    ]
    .into_iter()
    .flatten()
    .min()
}
impl Repo {
    pub fn connection_oauth_failures(&self, id: &str) -> i64 {
        self.connection_failure_count(id, "oauthFailureCount")
    }
    pub fn connection_account_ban_failures(&self, id: &str) -> i64 {
        self.connection_failure_count(id, "accountBanFailureCount")
    }

    fn connection_failure_count(&self, id: &str, field: &str) -> i64 {
        self.db()
            .with(|conn| {
                let raw: Option<String> = conn
                    .query_row(
                        "SELECT data FROM providerConnections WHERE id=?",
                        [id],
                        |row| row.get(0),
                    )
                    .optional()
                    .db()?;
                Ok(raw
                    .map(|raw| {
                        data_map(&raw)
                            .get(field)
                            .and_then(Value::as_i64)
                            .filter(|value| *value >= 0)
                            .unwrap_or(0)
                    })
                    .unwrap_or(0))
            })
            .unwrap_or(0)
    }

    pub fn record_connection_account_ban_failure(
        &self,
        id: &str,
    ) -> Result<(chrono::DateTime<Utc>, i64)> {
        if id.is_empty() {
            return Ok((chrono::DateTime::<Utc>::UNIX_EPOCH, 0));
        }
        let failures = self.connection_account_ban_failures(id).saturating_add(1);
        let ladder = busbar_providers::errors::escalating_lockout_cooldown_ms(
            failures.clamp(0, i64::from(u32::MAX)) as u32,
        );
        let until = Utc::now() + Duration::milliseconds(ladder as i64);
        self.mutate_connection_data(id, |data| {
            data.insert("accountLockedUntil".into(), Value::String(fmt_ts(until)));
            data.insert("accountBanFailureCount".into(), Value::from(failures));
        })?;
        Ok((until, failures))
    }

    pub fn clear_connection_account_ban_lock(&self, id: &str) -> Result<()> {
        self.mutate_connection_data(id, |data| {
            data.insert("accountLockedUntil".into(), Value::Null);
            data.insert("accountBanFailureCount".into(), Value::from(0));
        })
    }

    pub fn record_connection_oauth_failure(
        &self,
        id: &str,
        status: i64,
        message: &str,
        dead_grant: bool,
    ) -> Result<(chrono::DateTime<Utc>, u32)> {
        if id.is_empty() {
            return Ok((chrono::DateTime::<Utc>::UNIX_EPOCH, 0));
        }
        let now = Utc::now();
        let mut failures = 0;
        let mut until = now;
        self.mutate_connection_data(id, |data| {
            let previous_until = data
                .get("oauthLockedUntil")
                .and_then(Value::as_str)
                .and_then(parse_ts);
            failures = data
                .get("oauthFailureCount")
                .and_then(Value::as_u64)
                .unwrap_or(0)
                .min(u32::MAX as u64) as u32;
            if previous_until.is_none_or(|previous| previous <= now) {
                failures = failures.saturating_add(1);
            }
            until = now + oauth_lock_delay(failures);
            data.insert("oauthLockedUntil".into(), Value::String(fmt_ts(until)));
            data.insert("oauthFailureCount".into(), Value::from(failures));
            data.insert(
                "lastError".into(),
                serde_json::json!({"status":status,"message":message,"timestamp":fmt_ts(now)}),
            );
            if dead_grant {
                data.insert("testStatus".into(), Value::String("reauth_required".into()));
            }
        })?;
        Ok((until, failures))
    }

    pub fn clear_connection_oauth_lock(&self, id: &str) -> Result<()> {
        self.mutate_connection_data(id, |data| {
            data.insert("oauthLockedUntil".into(), Value::Null);
            data.insert("oauthFailureCount".into(), Value::from(0));
            if data.get("testStatus").and_then(Value::as_str) == Some("reauth_required") {
                data.insert("testStatus".into(), Value::Null);
            }
        })
    }
    pub fn is_provider_healthy(&self, provider: &str, model: &str) -> bool {
        self.is_provider_available(provider, model, None).unwrap_or(true)
    }

    /// Store model-specific lock and backoff fields in connection JSON data.
    pub fn lock_connection_model(
        &self,
        id: &str,
        model: &str,
        duration_seconds: i64,
        backoff: i64,
    ) -> Result<()> {
        let key = format!("modelLock_{model}");
        let until = fmt_ts(Utc::now() + Duration::seconds(duration_seconds));
        self.db().with(|c| {
            let tx = c.unchecked_transaction().db()?;
            let raw: String = tx
                .query_row(
                    "SELECT data FROM providerConnections WHERE id=?",
                    [id],
                    |r| r.get(0),
                )
                .db()?;
            let mut data = data_map(&raw);
            data.insert(key, Value::String(until));
            data.insert("backoffLevel".into(), Value::from(backoff));
            tx.execute(
                "UPDATE providerConnections SET data=?,updatedAt=? WHERE id=?",
                rusqlite::params![serde_json::to_string(&data)?, now_utc(), id],
            )
            .db()?;
            tx.commit().db()
        })
    }
    /// Check if model lock timestamp is in future.
    pub fn is_connection_model_locked(&self, id: &str, model: &str) -> Result<bool> {
        self.db().with(|c| {
            let raw: Option<String> = c
                .query_row(
                    "SELECT data FROM providerConnections WHERE id=?",
                    [id],
                    |r| r.get(0),
                )
                .optional()
                .db()?;
            let Some(raw) = raw else { return Ok(false) };
            let key = format!("modelLock_{model}");
            let data = data_map(&raw);
            let until = data.get(&key).and_then(Value::as_str).and_then(parse_ts);
            Ok(until.is_some_and(|t| t > Utc::now()))
        })
    }
    /// Remove lock field and reset backoff, leaving other payload fields intact.
    pub fn unlock_connection_model(&self, id: &str, model: &str) -> Result<()> {
        let mut key = String::from("modelLock_");
        key.push_str(model);
        self.db().with(|c| {
            let tx = c.unchecked_transaction().db()?;
            let raw: String = tx
                .query_row(
                    "SELECT data FROM providerConnections WHERE id=?",
                    [id],
                    |r| r.get(0),
                )
                .db()?;
            let mut data = data_map(&raw);
            data.insert(key, Value::Null);
            data.insert("backoffLevel".into(), Value::from(0));
            tx.execute(
                "UPDATE providerConnections SET data=?,updatedAt=? WHERE id=?",
                rusqlite::params![serde_json::to_string(&data)?, now_utc(), id],
            )
            .db()?;
            tx.commit().db()
        })
    }
    /// Clear account cooldown and error status fields.
    pub fn clear_connection_rate_limit(&self, id: &str) -> Result<()> {
        self.db().with(|c| {
            let tx = c.unchecked_transaction().db()?;
            let raw: String = tx
                .query_row(
                    "SELECT data FROM providerConnections WHERE id=?",
                    [id],
                    |r| r.get(0),
                )
                .db()?;
            let mut data = data_map(&raw);
            data.insert("rateLimitedUntil".into(), Value::Null);
            data.insert("lastError".into(), Value::Null);
            data.insert("status".into(), Value::String("active".into()));
            data.insert("backoffLevel".into(), Value::from(0));
            tx.execute(
                "UPDATE providerConnections SET data=?,updatedAt=? WHERE id=?",
                rusqlite::params![serde_json::to_string(&data)?, now_utc(), id],
            )
            .db()?;
            tx.commit().db()
        })
    }

    /// A served request proves the account works: its cooldown, recorded error, ban streak and the
    /// locks of the served models are cleared. A healthy row is left untouched.
    pub fn connection_served(&self, id: &str, models: &[&str]) -> Result<()> {
        self.db().with(|c| {
            let raw: Option<String> = c
                .query_row_cached("SELECT data FROM providerConnections WHERE id=?", [id], |r| r.get(0))
                .optional()
                .db()?;
            let Some(raw) = raw else { return Ok(()) };
            let mut data = data_map(&raw);
            // A request already in flight when the account was parked must not unpark it.
            if is_extra_usage_state(&data) {
                return Ok(());
            }
            let mut stale = false;
            let mut reset = |key: &str, healthy: Value| {
                if let Some(value) = data.get_mut(key)
                    && !value.is_null()
                    && *value != healthy
                {
                    *value = healthy;
                    stale = true;
                }
            };
            for key in ["rateLimitedUntil", "lastError", "accountLockedUntil"] {
                reset(key, Value::Null);
            }
            for key in ["backoffLevel", "accountBanFailureCount"] {
                reset(key, 0.into());
            }
            reset("status", "active".into());
            for model in models {
                reset(&format!("modelLock_{model}"), Value::Null);
            }
            if stale {
                // Only over what was read: a token stored since then must not be put back.
                c.execute(
                    "UPDATE providerConnections SET data=?,updatedAt=? WHERE id=? AND data=?",
                    rusqlite::params![serde_json::to_string(&data)?, now_utc(), id, raw],
                )
                .db()?;
            }
            Ok(())
        })
    }

    /// Lock connection until quota cooldown timestamp with dashboard error state.
    pub fn lock_connection_rate_limit(
        &self,
        id: &str,
        until: &str,
        status: i64,
        message: &str,
        backoff: i64,
    ) -> Result<()> {
        self.mutate_connection_data(id, |data| {
            data.insert("rateLimitedUntil".into(), Value::String(until.into()));
            data.insert(
                "lastError".into(),
                serde_json::json!({"status":status,"message":message,"timestamp":now_utc()}),
            );
            data.insert("backoffLevel".into(), Value::from(backoff));
            data.insert("status".into(), Value::String("error".into()));
        })
    }

    /// Parks a Claude account until `queued_until` because usage shows extra usage queued, or
    /// lifts such a park when `queued_until` is `None` or the owner allows extra usage. No other
    /// cooldown is touched.
    pub fn sync_claude_extra_usage(
        &self,
        id: &str,
        queued_until: Option<chrono::DateTime<Utc>>,
    ) -> Result<()> {
        self.db().with(|c| {
            let tx = c.unchecked_transaction().db()?;
            let raw: Option<String> = tx
                .query_row("SELECT data FROM providerConnections WHERE id=?", [id], |r| r.get(0))
                .optional()
                .db()?;
            let Some(raw) = raw else { return Ok(()) };
            let mut data = data_map(&raw);
            let fields: [(&str, Value); 8] = match queued_until
                .filter(|_| claude_extra_usage_blocked(&raw))
            {
                Some(until) => {
                    let until = Value::from(fmt_ts(until));
                    if is_extra_usage_state(&data) && data.get("rateLimitedUntil") == Some(&until) {
                        return Ok(());
                    }
                    let backoff = data.get("backoffLevel").and_then(Value::as_i64).unwrap_or(0);
                    [
                        ("testStatus", "unavailable".into()),
                        ("lastError", EXTRA_USAGE_MESSAGE.into()),
                        ("lastErrorAt", now_utc().into()),
                        ("lastErrorType", "quota_exhausted".into()),
                        ("lastErrorSource", EXTRA_USAGE_SOURCE.into()),
                        ("errorCode", 429.into()),
                        ("rateLimitedUntil", until),
                        ("backoffLevel", backoff.max(1).into()),
                    ]
                }
                None if is_extra_usage_state(&data) => [
                    ("testStatus", "active".into()),
                    ("lastError", Value::Null),
                    ("lastErrorAt", Value::Null),
                    ("lastErrorType", Value::Null),
                    ("lastErrorSource", Value::Null),
                    ("errorCode", Value::Null),
                    ("rateLimitedUntil", Value::Null),
                    ("backoffLevel", 0.into()),
                ],
                None => return Ok(()),
            };
            data.extend(fields.map(|(key, value)| (key.to_owned(), value)));
            tx.execute(
                "UPDATE providerConnections SET data=?,updatedAt=? WHERE id=?",
                rusqlite::params![serde_json::to_string(&data)?, now_utc(), id],
            )
            .db()?;
            tx.commit().db()
        })
    }

    /// Record error with model and source attribution.
    pub fn record_connection_scoped_error(
        &self,
        id: &str,
        model: &str,
        source: &str,
        status: i64,
        message: &str,
        backoff: i64,
    ) -> Result<()> {
        self.mutate_connection_data(id, |data| {
            let mut last_error = serde_json::Map::from_iter([
                ("status".into(), Value::from(status)),
                ("message".into(), Value::String(message.into())),
                ("timestamp".into(), Value::String(now_utc())),
            ]);
            if !model.is_empty() {
                last_error.insert("model".into(), Value::String(model.into()));
            }
            if !source.is_empty() {
                last_error.insert("source".into(), Value::String(source.into()));
            }
            data.insert("lastError".into(), Value::Object(last_error));
            data.insert("lastErrorStatus".into(), Value::from(status));
            data.insert("backoffLevel".into(), Value::from(backoff));
            data.insert("status".into(), Value::String("error".into()));
            if !model.is_empty() {
                data.insert("lastErrorModel".into(), Value::String(model.into()));
            }

            if !source.is_empty() {
                data.insert("lastErrorSource".into(), Value::String(source.into()));
            }
        })
    }

    /// Clear model locks and account cooldown while preserving unrelated data.
    pub fn reset_connection_health_state(&self, id: &str) -> Result<()> {
        self.mutate_connection_data(id, |data| {
            let keys = data
                .keys()
                .filter(|k| k.starts_with("modelLock_"))
                .cloned()
                .collect::<Vec<_>>();
            for key in keys {
                data.insert(key, Value::Null);
            }
            for key in [
                "rateLimitedUntil",
                "lastError",
                "lastErrorStatus",
                "lastErrorModel",
                "lastErrorSource",
                "oauthLockedUntil",
                "oauthFailureCount",
                "errorCode",
            ] {
                data.insert(key.into(), Value::Null);
            }
            data.insert("backoffLevel".into(), Value::from(0));
        })
    }

    /// Check whether any connection the key `client` may use (see
    /// [`super::ProviderConnection::in_scope`]) can serve a provider model.
    pub fn is_provider_available(
        &self,
        provider: &str,
        model: &str,
        client: Option<&super::ClientScope>,
    ) -> Result<bool> {
        if provider.is_empty() {
            return Ok(true);
        }
        self.db().note_read(crate::ReadKind::ProviderAvailability);
        self.db().with(|c| {
            let mut stmt = c
                .prepare("SELECT isActive, data FROM providerConnections WHERE provider IN (?,?)")
                .db()?;
            let rows = stmt
                .query_map(super::stored_provider_ids(provider), |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
                .db()?;
            let mut found = false;
            for row in rows {
                let (active, raw) = row.db()?;
                if (client.is_none() && active != 1)
                    || !super::connections::row_in_scope(provider, active == 1, &raw, client)
                {
                    continue;
                }
                found = true;
                let data = data_map(&raw);
                if data.get("ignoreRateLimit").and_then(Value::as_bool) == Some(true) {
                    return Ok(true);
                }
                let key = format!("modelLock_{model}");
                if !data
                    .get(&key)
                    .and_then(Value::as_str)
                    .and_then(parse_ts)
                    .is_some_and(|t| t > Utc::now())
                {
                    return Ok(true);
                }
            }
            if found { Ok(false) } else { Ok(true) }
        })
    }

    /// Clear model and account-wide health state for provider/model selector.
    pub fn reset_provider_health(&self, provider: &str, model: &str) -> Result<()> {
        self.db().with(|c| {
            let tx = c.unchecked_transaction().db()?;
            let sql = if provider.is_empty() {
                "SELECT id,data FROM providerConnections"
            } else {
                "SELECT id,data FROM providerConnections WHERE provider IN (?,?)"
            };
            let mut stmt = tx.prepare(sql).db()?;
            let mut targets: Vec<(String, String)> = Vec::new();
            if provider.is_empty() {
                let rows = stmt
                    .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
                    .db()?;
                for row in rows {
                    targets.push(row.db()?);
                }
            } else {
                let rows = stmt
                    .query_map(super::stored_provider_ids(provider), |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                    })
                    .db()?;
                for row in rows {
                    targets.push(row.db()?);
                }
            }
            drop(stmt);
            for (id, raw) in targets {
                let mut data = data_map(&raw);
                if model.is_empty() {
                    let keys = data
                        .keys()
                        .filter(|k| k.starts_with("modelLock_"))
                        .cloned()
                        .collect::<Vec<_>>();
                    for key in keys {
                        data.insert(key, Value::Null);
                    }
                } else {
                    data.insert(format!("modelLock_{model}"), Value::Null);
                }
                data.insert("rateLimitedUntil".into(), Value::Null);
                data.insert("lastError".into(), Value::Null);
                data.insert("backoffLevel".into(), Value::from(0));
                tx.execute(
                    "UPDATE providerConnections SET data=?,updatedAt=? WHERE id=?",
                    rusqlite::params![serde_json::to_string(&data)?, now_utc(), id],
                )
                .db()?;
            }
            tx.commit().db()
        })
    }

    fn mutate_connection_data(
        &self,
        id: &str,
        mutate: impl FnOnce(&mut serde_json::Map<String, Value>),
    ) -> Result<()> {
        self.db().with(|c| {
            let tx = c.unchecked_transaction().db()?;
            let raw: Option<String> = tx
                .query_row(
                    "SELECT data FROM providerConnections WHERE id=?",
                    [id],
                    |r| r.get(0),
                )
                .optional()
                .db()?;
            let Some(raw) = raw else {
                return Err(crate::Error::NotFound(format!("connection {id} not found")));
            };
            let mut data = data_map(&raw);
            mutate(&mut data);
            tx.execute(
                "UPDATE providerConnections SET data=?,updatedAt=? WHERE id=?",
                rusqlite::params![serde_json::to_string(&data)?, now_utc(), id],
            )
            .db()?;
            tx.commit().db()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repo::fixtures;

    #[test]
    fn oauth_failure_park_is_idempotent_until_expiry_and_terminal_grant_quarantines() {
        let (_file, repo) = fixtures::repo().expect("schema fixture");
        let data = serde_json::Map::new();
        repo.create_provider_connection("oauth", "p", "oauth", "account", None, &data)
            .expect("connection");
        let (until, failures) = repo
            .record_connection_oauth_failure("oauth", 401, "invalid_grant", true)
            .expect("record failure");
        assert_eq!(failures, 1);
        assert!(until > Utc::now());
        let connection = repo
            .get_provider_connection_by_id("oauth")
            .expect("read")
            .expect("row");
        assert!(connection_requires_reauth(&connection.data));
        assert_eq!(connection_oauth_failures(&connection.data), 1);
        assert!(
            connection_blocked_until(&connection.data)
                .is_some_and(|stored| stored.timestamp() == until.timestamp())
        );
        repo.clear_connection_oauth_lock("oauth").expect("clear");
        let connection = repo
            .get_provider_connection_by_id("oauth")
            .expect("read cleared")
            .expect("row");
        assert!(!connection_requires_reauth(&connection.data));
        assert_eq!(connection_oauth_failures(&connection.data), 0);
    }

    #[test]
    fn account_ban_backoff_escalates_clears_and_timestamps() {
        let (_file, repo) = fixtures::repo().expect("schema fixture");
        repo.create_provider_connection(
            "ban",
            "p",
            "oauth",
            "account",
            None,
            &serde_json::Map::new(),
        )
        .expect("connection");
        let (first, count) = repo
            .record_connection_account_ban_failure("ban")
            .expect("ban");
        assert_eq!(count, 1);
        assert!(first - Utc::now() > Duration::hours(23));
        let (_, count) = repo
            .record_connection_account_ban_failure("ban")
            .expect("repeat ban");
        assert_eq!(count, 2);
        repo.clear_connection_account_ban_lock("ban")
            .expect("clear");
        let row = repo
            .get_provider_connection_by_id("ban")
            .expect("read")
            .expect("row");
        assert_eq!(connection_account_lock_until(&row.data), None);
        assert_eq!(repo.connection_account_ban_failures("ban"), 0);
    }

    #[test]
    fn provider_health_lock_cooldown_reset_and_optimistic_empty_state() {
        let (_file, repo) = fixtures::repo().expect("schema fixture");
        assert!(
            repo.is_provider_available("provider", "model", None)
                .expect("provider without rows is healthy")
        );
        let mut data = serde_json::Map::new();
        data.insert("extra".into(), Value::Bool(true));
        repo.create_provider_connection("c", "provider", "oauth", "", None, &data)
            .expect("connection");
        repo.lock_connection_model("c", "model", 300, 2)
            .expect("lock model");
        assert!(
            !repo
                .is_provider_available("provider", "model", None)
                .expect("model lock unavailable")
        );
        repo.reset_provider_health("provider", "")
            .expect("reset provider");
        assert!(
            repo.is_provider_available("provider", "model", None)
                .expect("after reset")
        );
        let connection = repo
            .get_provider_connection_by_id("c")
            .expect("read connection")
            .expect("exists");
        let payload: serde_json::Map<String, Value> =
            serde_json::from_str(&connection.data).expect("payload");
        assert_eq!(payload.get("extra"), Some(&Value::Bool(true)));
    }
}
