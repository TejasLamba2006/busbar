use std::time::{Duration, Instant};

use rusqlite::{OptionalExtension, params};

use crate::{Error, Result, SqlExt, repo::Repo};

const NODE_SPEND_CACHE_TTL: Duration = Duration::from_secs(5);
const MAX_NODE_SPEND_ENTRIES: usize = 1024;

impl Repo {
    pub fn reset_provider_quota(&self, node_id: &str) -> Result<i64> {
        if node_id.is_empty() {
            return Err(Error::BadRequest("empty node id".into()));
        }
        self.db().with(|conn| {
            let tx = conn.unchecked_transaction().db()?;
            let mark: i64 = tx
                .query_row("SELECT COALESCE(MAX(id),0) FROM usageHistory", [], |row| {
                    row.get(0)
                })
                .db()?;
            let changed = tx
                .execute(
                    "UPDATE providerNodes SET quotaResetId=? WHERE id=?",
                    params![mark, node_id],
                )
                .db()?;
            if changed == 0 {
                return Err(Error::NotFound("no such provider node".into()));
            }
            tx.execute(
                "DELETE FROM providerLedgerCarryover WHERE providerId=?",
                [node_id],
            )
            .db()?;
            tx.commit().db()?;
            Ok(mark)
        })
    }

    pub fn provider_quota_reset_id(&self, node_id: &str) -> Result<i64> {
        self.db().with(|conn| {
            Ok(conn
                .query_row(
                    "SELECT COALESCE(quotaResetId,0) FROM providerNodes WHERE id=? LIMIT 1",
                    [node_id],
                    |row| row.get(0),
                )
                .optional()
                .db()?
                .unwrap_or(0))
        })
    }

    fn provider_spend_base(&self, node_id: &str) -> Result<(i64, i64)> {
        let mark = self.provider_quota_reset_id(node_id)?;
        self.db().with(|conn| {
            let carry = conn
                .query_row(
                    "SELECT COALESCE(tokens,0) FROM providerLedgerCarryover WHERE providerId=?",
                    [node_id],
                    |row| row.get::<_, i64>(0),
                )
                .optional()
                .db()?
                .unwrap_or(0);
            Ok((mark, carry))
        })
    }

    fn sum_provider_usage_after(&self, node_id: &str, after: i64) -> Result<(i64, i64)> {
        self.db().with(|conn| {
            let (total, high): (i64, i64) = conn.query_row(
                "SELECT COALESCE(SUM(COALESCE(promptTokens,0)+COALESCE(completionTokens,0)),0),COALESCE(MAX(id),0) FROM usageHistory WHERE provider=? AND id>?",
                params![node_id, after],
                |row| Ok((row.get(0)?, row.get(1)?)),
            ).db()?;
            Ok((total, high.max(after)))
        })
    }

    pub fn provider_token_usage(&self, node_id: &str) -> Result<i64> {
        if node_id.is_empty() {
            return Ok(0);
        }
        let (mark, carryover) = self.provider_spend_base(node_id)?;
        let mut cache = self
            .provider_usage
            .lock()
            .map_err(|_| Error::Internal("provider spend cache poisoned".into()))?;
        let entry = cache.get(node_id).copied();
        if let Some(mut entry) = entry.filter(|entry| {
            entry.mark == mark
                && entry.carryover == carryover
                && entry.built_at.elapsed() <= NODE_SPEND_CACHE_TTL
        }) && let Ok((delta, upto)) = self.sum_provider_usage_after(node_id, entry.upto_id)
        {
            entry.total += delta;
            entry.upto_id = upto;
            cache.insert(node_id.to_owned(), entry);
            return Ok(entry.total + carryover);
        }
        let (total, upto) = self.sum_provider_usage_after(node_id, mark)?;
        if cache.len() >= MAX_NODE_SPEND_ENTRIES {
            cache.clear();
        }
        cache.insert(
            node_id.to_owned(),
            crate::repo::ProviderSpendEntry {
                mark,
                carryover,
                upto_id: upto,
                total,
                built_at: Instant::now(),
            },
        );
        Ok(total + carryover)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repo::fixtures;

    #[test]
    fn incremental_quota_tracks_new_rows_and_reset_clears_carryover() {
        let (_file, repo) = fixtures::repo().expect("schema");
        repo.create_provider_node(
            "node",
            Some("custom"),
            Some("Node"),
            &crate::repo::Obj::new(),
        )
        .expect("node");
        assert_eq!(repo.provider_token_usage("node").expect("empty"), 0);
        repo.db().with(|conn| {
            conn.execute("INSERT INTO usageHistory(provider,promptTokens,completionTokens,timestamp) VALUES('node',10,5,'2026-01-01T00:00:00Z')", []).map_err(|error| Error::Db(error.to_string()))?;
            Ok(())
        }).expect("usage");
        assert_eq!(repo.provider_token_usage("node").expect("spend"), 15);
        repo.db().with(|conn| {
            conn.execute("INSERT INTO providerLedgerCarryover(providerId,tokens,updatedAt) VALUES('node',7,'2026-01-01T00:00:00Z')", []).map_err(|error| Error::Db(error.to_string()))?;
            Ok(())
        }).expect("carry");
        assert_eq!(
            repo.provider_token_usage("node")
                .expect("carryover key change"),
            22
        );
        let mark = repo.reset_provider_quota("node").expect("reset");
        assert!(mark > 0);
        assert_eq!(repo.provider_token_usage("node").expect("post reset"), 0);
    }
}
