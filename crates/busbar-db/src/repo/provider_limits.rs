use chrono::{DateTime, Utc};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::{Repo, parse_ts};
use crate::{CachedSql, Error, Result, SqlExt};

pub const ERR_NO_SUCH_PROVIDER_NODE: &str = "no such provider node";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderLimits {
    pub rpm: i64,
    pub tpm: i64,
    pub concurrency: i64,
    pub queue_timeout_ms: i64,
    pub upstream_timeout_ms: i64,
    pub token_quota: i64,
    pub quota_reset_id: i64,
    pub contract_expires_at: String,
    pub cost_limit_micros: i64,
    pub cost_period: String,
    pub cost_alert_pct: i64,
    pub cost_hard_cutoff: bool,
}

impl ProviderLimits {
    pub fn expired(&self, now: DateTime<Utc>) -> bool {
        !self.contract_expires_at.is_empty()
            && parse_ts(&self.contract_expires_at).is_some_and(|expiry| now > expiry)
    }
}

impl Repo {
    pub fn get_provider_limits(&self, node_id: &str) -> Result<ProviderLimits> {
        self.db().with(|conn| {
            let row = conn.query_row_cached("SELECT rpmLimit,tpmLimit,concurrencyLimit,tokenQuota,queueTimeoutMs,upstreamTimeoutMs,quotaResetId,COALESCE(contractExpiresAt,''),COALESCE(costLimitMicros,0),COALESCE(costPeriod,''),COALESCE(costAlertPct,0),COALESCE(costHardCutoff,0) FROM providerNodes WHERE id=? LIMIT 1", [node_id], |r| Ok(ProviderLimits {
                rpm:r.get(0)?, tpm:r.get(1)?, concurrency:r.get(2)?, token_quota:r.get(3)?, queue_timeout_ms:r.get(4)?, upstream_timeout_ms:r.get(5)?, quota_reset_id:r.get(6)?, contract_expires_at:r.get(7)?, cost_limit_micros:r.get(8)?, cost_period:r.get(9)?, cost_alert_pct:r.get(10)?, cost_hard_cutoff:r.get::<_,i64>(11)? != 0,
            })).optional().db()?;
            Ok(row.unwrap_or_default())
        })
    }

    pub fn list_provider_limits(
        &self,
    ) -> Result<std::collections::HashMap<String, ProviderLimits>> {
        self.db().with(|conn| {
            let mut stmt = conn.prepare("SELECT id,rpmLimit,tpmLimit,concurrencyLimit,tokenQuota,queueTimeoutMs,upstreamTimeoutMs,quotaResetId,COALESCE(contractExpiresAt,''),COALESCE(costLimitMicros,0),COALESCE(costPeriod,''),COALESCE(costAlertPct,0),COALESCE(costHardCutoff,0) FROM providerNodes").db()?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_,String>(0)?, ProviderLimits {
                rpm:r.get(1)?, tpm:r.get(2)?, concurrency:r.get(3)?, token_quota:r.get(4)?, queue_timeout_ms:r.get(5)?, upstream_timeout_ms:r.get(6)?, quota_reset_id:r.get(7)?, contract_expires_at:r.get(8)?, cost_limit_micros:r.get(9)?, cost_period:r.get(10)?, cost_alert_pct:r.get(11)?, cost_hard_cutoff:r.get::<_,i64>(12)? != 0,
            }))).db()?;
            rows.collect::<rusqlite::Result<std::collections::HashMap<_,_>>>().db()
        })
    }

    pub fn set_provider_limits(&self, node_id: &str, limits: &ProviderLimits) -> Result<()> {
        if node_id.is_empty() {
            return Err(Error::BadRequest("empty node id".into()));
        }
        if [
            limits.rpm,
            limits.tpm,
            limits.concurrency,
            limits.token_quota,
            limits.queue_timeout_ms,
            limits.upstream_timeout_ms,
            limits.cost_limit_micros,
            limits.cost_alert_pct,
        ]
        .iter()
        .any(|n| *n < 0)
            || limits.cost_alert_pct > 100
        {
            return Err(Error::BadRequest(
                "provider limits must be non-negative; costAlertPct must be 0-100".into(),
            ));
        }
        if !limits.cost_period.is_empty()
            && !matches!(
                limits.cost_period.as_str(),
                "daily" | "weekly" | "monthly" | "total"
            )
        {
            return Err(Error::BadRequest(
                "costPeriod must be daily, weekly, monthly or total".into(),
            ));
        }
        let expiry = limits.contract_expires_at.trim();
        let expiry = if expiry.is_empty() {
            String::new()
        } else {
            let parsed = parse_ts(expiry)
                .ok_or_else(|| Error::BadRequest("contractExpiresAt must be RFC3339".into()))?;
            parsed.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
        };
        self.db().with(|conn| {
            let tx = conn.unchecked_transaction().db()?;
            let exists: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM providerNodes WHERE id=?)", [node_id], |row| row.get(0)).db()?;
            if !exists { return Err(Error::NotFound(ERR_NO_SUCH_PROVIDER_NODE.into())); }
            tx.execute("UPDATE providerNodes SET rpmLimit=?,tpmLimit=?,concurrencyLimit=?,tokenQuota=?,queueTimeoutMs=?,upstreamTimeoutMs=?,contractExpiresAt=?,costLimitMicros=?,costPeriod=?,costAlertPct=?,costHardCutoff=? WHERE id=?", params![limits.rpm,limits.tpm,limits.concurrency,limits.token_quota,limits.queue_timeout_ms,limits.upstream_timeout_ms,expiry,limits.cost_limit_micros,limits.cost_period,limits.cost_alert_pct,i64::from(limits.cost_hard_cutoff),node_id]).db()?;
            tx.commit().db()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repo::fixtures;

    #[test]
    fn limits_round_trip_preserves_quota_mark_and_normalizes_expiry() {
        let (_file, repo) = fixtures::repo().expect("schema fixture");
        repo.create_provider_node(
            "node",
            Some("custom"),
            Some("Node"),
            &super::super::Obj::new(),
        )
        .expect("node");
        let limits = ProviderLimits {
            rpm: 60,
            tpm: 90_000,
            concurrency: 4,
            queue_timeout_ms: 15_000,
            upstream_timeout_ms: 30_000,
            token_quota: 500,
            contract_expires_at: "2027-01-31T07:00:00+07:00".into(),
            ..Default::default()
        };
        repo.set_provider_limits("node", &limits).expect("set");
        let got = repo.get_provider_limits("node").expect("read");
        assert_eq!(got.rpm, 60);
        assert_eq!(got.upstream_timeout_ms, 30_000);
        assert_eq!(got.contract_expires_at, "2027-01-31T00:00:00Z");
        assert!(repo.set_provider_limits("missing", &limits).is_err());
        assert!(
            repo.set_provider_limits(
                "node",
                &ProviderLimits {
                    rpm: -1,
                    ..Default::default()
                }
            )
            .is_err()
        );
    }
}
