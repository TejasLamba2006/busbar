use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::{Repo, now_utc, parse_ts};
use crate::{Result, SqlExt};

pub const EXPIRY_TYPE_OAUTH_TOKEN: &str = "oauth_token";
pub const EXPIRY_TYPE_SUBSCRIPTION: &str = "subscription";
pub const EXPIRY_TYPE_API_CREDITS: &str = "api_credits";
pub const EXPIRY_TYPE_FREE_TIER_RESET: &str = "free_tier_reset";
pub const EXPIRY_STATUS_ACTIVE: &str = "active";
pub const EXPIRY_STATUS_EXPIRING_SOON: &str = "expiring_soon";
pub const EXPIRY_STATUS_EXPIRED: &str = "expired";
pub const EXPIRY_STATUS_UNKNOWN: &str = "unknown";
pub const DEFAULT_CONNECTION_ALERT_DAYS: i64 = 7;

pub fn is_valid_connection_expiry_type(value: &str) -> bool {
    matches!(
        value,
        EXPIRY_TYPE_OAUTH_TOKEN
            | EXPIRY_TYPE_SUBSCRIPTION
            | EXPIRY_TYPE_API_CREDITS
            | EXPIRY_TYPE_FREE_TIER_RESET
    )
}

pub fn connection_expiry_status(
    expires_at: Option<&str>,
    alert_days: Option<i64>,
    now: DateTime<Utc>,
) -> &'static str {
    let Some(expiry) = expires_at.and_then(parse_ts) else {
        return EXPIRY_STATUS_UNKNOWN;
    };
    if expiry <= now {
        return EXPIRY_STATUS_EXPIRED;
    }
    let days = alert_days.unwrap_or(DEFAULT_CONNECTION_ALERT_DAYS);
    if expiry.signed_duration_since(now) <= chrono::Duration::days(days) {
        EXPIRY_STATUS_EXPIRING_SOON
    } else {
        EXPIRY_STATUS_ACTIVE
    }
}

#[derive(Clone, Debug, Default)]
pub struct ConnectionExpiryUpdate {
    pub expiry_type: Option<String>,
    pub expires_at: Option<String>,
    pub alert_days: Option<i64>,
    pub note: Option<String>,
    pub stamp_check: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionExpiryRow {
    pub id: String,
    pub provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    #[serde(default)]
    pub expiry_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alert_days: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_checked: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl Repo {
    pub fn update_connection_expiry(
        &self,
        id: &str,
        update: &ConnectionExpiryUpdate,
    ) -> Result<()> {
        let mut sets = Vec::with_capacity(5);
        let mut args = Vec::<rusqlite::types::Value>::with_capacity(6);
        if let Some(value) = &update.expiry_type {
            sets.push("expiryType = ?");
            args.push(value.clone().into());
        }
        if let Some(value) = &update.expires_at {
            sets.push("expiresAt = ?");
            args.push(value.clone().into());
        }
        if let Some(value) = update.alert_days {
            sets.push("alertDays = ?");
            args.push(value.into());
        }
        if let Some(value) = &update.note {
            sets.push("note = ?");
            args.push(value.clone().into());
        }
        if update.stamp_check {
            sets.push("lastChecked = ?");
            args.push(now_utc().into());
        }
        if sets.is_empty() {
            return Ok(());
        }
        args.push(id.to_owned().into());
        self.db().with(|conn| {
            let changed = conn
                .execute(
                    &format!(
                        "UPDATE providerConnections SET {} WHERE id = ?",
                        sets.join(", ")
                    ),
                    rusqlite::params_from_iter(args),
                )
                .db()?;
            if changed == 0 {
                return Err(crate::Error::NotFound(format!("connection {id} not found")));
            }
            Ok(())
        })
    }

    pub fn list_connection_expirations(&self) -> Result<Vec<ConnectionExpiryRow>> {
        self.db().with(|conn| {
            let mut stmt = conn.prepare("SELECT id, provider, name, expiresAt, expiryType, alertDays, lastChecked, note FROM providerConnections").db()?;
            let rows = stmt.query_map([], |row| Ok(ConnectionExpiryRow {
                id: row.get(0)?, provider: row.get(1)?, name: row.get(2)?,
                expires_at: row.get::<_, Option<String>>(3)?.filter(|s| !s.is_empty()),
                expiry_type: row.get::<_, Option<String>>(4)?.unwrap_or_default(),
                alert_days: row.get(5)?,
                last_checked: row.get::<_, Option<String>>(6)?.filter(|s| !s.is_empty()),
                note: row.get::<_, Option<String>>(7)?.filter(|s| !s.is_empty()),
            })).db()?;
            let mut out = rows.collect::<rusqlite::Result<Vec<_>>>().db()?;
            let now = Utc::now();
            out.sort_by(|a,b| {
                let rank = |row: &ConnectionExpiryRow| match connection_expiry_status(row.expires_at.as_deref(), row.alert_days, now) { EXPIRY_STATUS_EXPIRED => 0, EXPIRY_STATUS_EXPIRING_SOON => 1, EXPIRY_STATUS_ACTIVE => 2, _ => 3 };
                rank(a).cmp(&rank(b)).then_with(|| parse_ts(a.expires_at.as_deref().unwrap_or("")).cmp(&parse_ts(b.expires_at.as_deref().unwrap_or("")))).then_with(|| a.id.cmp(&b.id))
            });
            Ok(out)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repo::fixtures;

    #[test]
    fn expiry_contract_and_status_boundaries() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-12-17T12:00:00Z")
            .expect("time")
            .with_timezone(&Utc);
        assert_eq!(
            connection_expiry_status(None, None, now),
            EXPIRY_STATUS_UNKNOWN
        );
        assert_eq!(
            connection_expiry_status(Some("bad"), None, now),
            EXPIRY_STATUS_UNKNOWN
        );
        assert_eq!(
            connection_expiry_status(Some("2026-12-17T12:00:00Z"), None, now),
            EXPIRY_STATUS_EXPIRED
        );
        assert_eq!(
            connection_expiry_status(Some("2026-12-24T12:00:00Z"), None, now),
            EXPIRY_STATUS_EXPIRING_SOON
        );
        assert_eq!(
            connection_expiry_status(Some("2026-12-24T12:00:01Z"), None, now),
            EXPIRY_STATUS_ACTIVE
        );
        assert!(is_valid_connection_expiry_type(EXPIRY_TYPE_FREE_TIER_RESET));
        assert!(!is_valid_connection_expiry_type(""));
    }

    #[test]
    fn expiry_update_preserves_omitted_fields_and_does_not_reorder_connection() {
        let (_file, repo) = fixtures::repo().expect("schema fixture");
        repo.create_provider_connection(
            "one",
            "p",
            "apikey",
            "One",
            Some(1),
            &super::super::Obj::new(),
        )
        .expect("connection");
        let kind = EXPIRY_TYPE_SUBSCRIPTION.to_owned();
        let future = "2027-01-01T00:00:00Z".to_owned();
        repo.update_connection_expiry(
            "one",
            &ConnectionExpiryUpdate {
                expiry_type: Some(kind.clone()),
                expires_at: Some(future.clone()),
                stamp_check: true,
                ..Default::default()
            },
        )
        .expect("update");
        let before = repo
            .get_provider_connection_by_id("one")
            .expect("read")
            .expect("row")
            .updated_at;
        repo.update_connection_expiry(
            "one",
            &ConnectionExpiryUpdate {
                note: Some("watch renewal".into()),
                ..Default::default()
            },
        )
        .expect("note");
        let row = repo
            .get_provider_connection_by_id("one")
            .expect("read")
            .expect("row");
        assert_eq!(row.expiry_type.as_deref(), Some(kind.as_str()));
        assert_eq!(row.expires_at.as_deref(), Some(future.as_str()));
        assert_eq!(row.updated_at, before);
        assert!(
            repo.update_connection_expiry(
                "missing",
                &ConnectionExpiryUpdate {
                    stamp_check: true,
                    ..Default::default()
                }
            )
            .is_err()
        );
    }
}
