use super::*;
use std::sync::LazyLock;

use crate::{CachedSql, SqlExt};
use crate::repo::Repo;
use busbar_core::Result;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestDetailPerfRow {
    pub provider: String,
    pub model: String,
    pub ttft_ms: i64,
    pub total_ms: i64,
    pub completion_tokens: i64,
    pub output_tokens: i64,
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelLatencyAgg {
    pub provider: String,
    pub model: String,
    pub ttft_ms: i64,
    pub total_ms: i64,
    pub samples: i64,
}
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct UsageRank {
    pub tokens: i64,
    pub cost: f64,
}

/// Which ledger rows one client key made.
#[derive(Clone, Debug, Default)]
pub struct UsageOwner {
    pub key_id: String,
    /// Stored `apiKey` values of rows older than `apiKeyId` (Busbar wrote the key itself there).
    legacy: Vec<String>,
}

/// Whose stored requests to read: those `key_id` made. A row older than `apiKeyId` names no key;
/// there the connection decides, because only its owner could use it then.
#[derive(Clone, Debug, Default)]
pub struct DetailOwner {
    pub key_id: String,
    pub connections: Vec<String>,
}

impl DetailOwner {
    pub(super) fn predicate(&self) -> String {
        let ids = vec!["?"; self.connections.len()].join(",");
        format!("(apiKeyId = ? OR (apiKeyId IS NULL AND connectionId IN ({ids})))")
    }

    pub(super) fn args(&self) -> impl Iterator<Item = &String> {
        std::iter::once(&self.key_id).chain(&self.connections)
    }
}

/// Rows one [`Repo::fill_request_perf_step`] reads.
const PERF_BATCH: usize = 25;
/// Reads the `requestPerf` numbers out of stored requests; the caller adds the `WHERE` and closes
/// the parenthesis. One json_extract with four paths parses a row once instead of four times.
const PERF_PICK: &str = "WITH picked AS MATERIALIZED (SELECT id,CASE WHEN json_valid(data) THEN json_extract(data,'$.latency.ttft','$.latency.total','$.tokens.completion_tokens','$.tokens.output_tokens') ELSE '[]' END AS n FROM requestDetails";
const PERF_NUMBERS: &str = "SELECT id,COALESCE(CAST(n->>0 AS INTEGER),0),COALESCE(CAST(n->>1 AS INTEGER),0),COALESCE(CAST(n->>2 AS INTEGER),0),COALESCE(CAST(n->>3 AS INTEGER),0) FROM picked";

static STORE_PERF: LazyLock<String> = LazyLock::new(|| {
    format!("INSERT OR IGNORE INTO requestPerf(id,ttftMs,totalMs,completionTokens,outputTokens) {PERF_PICK} WHERE id=?) {PERF_NUMBERS}")
});

/// Stores the speed numbers of a request detail just written, in its transaction.
pub(super) fn store_request_perf(conn: &rusqlite::Connection, id: &str) -> Result<()> {
    conn.execute_cached(&STORE_PERF, [id]).db()?;
    Ok(())
}

impl Repo {
    pub fn usage_by_model_since(&self, since: &str) -> Result<HashMap<String, UsageRank>> {
        self.db().with(|conn| {
            let mut stmt = conn.prepare("SELECT COALESCE(provider,''), COALESCE(model,''), COALESCE(SUM(COALESCE(promptTokens,0)+COALESCE(completionTokens,0)),0), COALESCE(SUM(COALESCE(cost,0)),0) FROM usageHistory WHERE timestamp >= ? GROUP BY provider, model").db()?;
            let rows = stmt.query_map([since], |row| {
                let provider: String = row.get(0)?;
                let model: String = row.get(1)?;
                let tokens: i64 = row.get(2)?;
                let cost: f64 = row.get(3)?;
                Ok((format!("{provider}\0{model}"), UsageRank { tokens, cost }))
            }).db()?;
            rows.collect::<rusqlite::Result<HashMap<_,_>>>().db()
        })
    }

    pub fn usage_owner(&self, key: &crate::repo::ApiKey) -> Result<UsageOwner> {
        let stored: Vec<String> = self.db().with(|c| {
            let mut stmt = c.prepare("SELECT DISTINCT apiKey FROM usageHistory WHERE COALESCE(apiKeyId,'')='' AND apiKey<>'' AND apiKey NOT LIKE '%*%'").db()?;
            let rows = stmt.query_map([], |row| row.get(0)).db()?;
            rows.collect::<rusqlite::Result<Vec<_>>>().db()
        })?;
        let lookup = key.lookup_hash.as_deref().filter(|hash| !hash.is_empty());
        let legacy = stored
            .into_iter()
            .filter(|value| match lookup {
                Some(hash) => crate::repo::api_key_lookup_hash(value) == hash,
                None => *value == key.key,
            })
            .collect();
        Ok(UsageOwner { key_id: key.id.clone(), legacy })
    }

    /// The rows `owner`'s key made at or after `since` (`""`: all of them), oldest first. The
    /// filter is in the query, so nothing of another key is ever loaded.
    pub fn get_usage_history_of(&self, owner: &UsageOwner, since: &str) -> Result<Vec<UsageHistoryRow>> {
        let mut args: Vec<&dyn rusqlite::ToSql> = vec![&since, &owner.key_id];
        let mut mine = "apiKeyId = ?".to_owned();
        if !owner.legacy.is_empty() {
            mine = format!(
                "({mine} OR (COALESCE(apiKeyId,'')='' AND apiKey IN ({})))",
                vec!["?"; owner.legacy.len()].join(",")
            );
            args.extend(owner.legacy.iter().map(|value| value as &dyn rusqlite::ToSql));
        }
        self.history_read(
            &format!("WHERE timestamp >= ? AND {mine} ORDER BY timestamp ASC, id ASC"),
            &args,
        )
    }

    pub fn for_each_usage_chart_of(
        &self,
        owner: &UsageOwner,
        since: &str,
        mut visit: impl FnMut(UsageChartRow),
    ) -> Result<()> {
        let mut args: Vec<&dyn rusqlite::ToSql> = vec![&since, &owner.key_id];
        let mut mine = "apiKeyId = ?".to_owned();
        if !owner.legacy.is_empty() {
            mine = format!(
                "({mine} OR (COALESCE(apiKeyId,'')='' AND apiKey IN ({})))",
                vec!["?"; owner.legacy.len()].join(",")
            );
            args.extend(owner.legacy.iter().map(|value| value as &dyn rusqlite::ToSql));
        }
        self.db().with(|conn| {
            let sql = format!("SELECT timestamp,COALESCE(model,''),COALESCE(promptTokens,0),COALESCE(completionTokens,0),COALESCE(cost,0) FROM usageHistory WHERE timestamp >= ? AND {mine} ORDER BY timestamp ASC, id ASC");
            let mut statement = conn.prepare(&sql).db()?;
            let mut rows = statement.query(args.as_slice()).db()?;
            while let Some(row) = rows.next().db()? {
                visit(UsageChartRow {
                    timestamp: row.get(0).db()?,
                    model: row.get(1).db()?,
                    prompt_tokens: row.get(2).db()?,
                    completion_tokens: row.get(3).db()?,
                    cost: row.get(4).db()?,
                });
            }
            Ok(())
        })
    }

    /// Failed requests of `client` at or after `since` (`""`: ever).
    pub fn count_request_errors_of(&self, client: &DetailOwner, since: &str) -> Result<i64> {
        let sql = format!(
            "SELECT COUNT(*) FROM requestDetails WHERE status='error' AND timestamp >= ? AND {}",
            client.predicate()
        );
        let mut args: Vec<&dyn rusqlite::ToSql> = vec![&since];
        args.extend(client.args().map(|id| id as &dyn rusqlite::ToSql));
        self.db().with(|c| c.query_row(&sql, args.as_slice(), |row| row.get(0)).db())
    }

    pub fn get_recent_usage_history(&self, limit: i64) -> Result<Vec<UsageHistoryRow>> {
        self.history_read("ORDER BY timestamp DESC LIMIT ?", &[&limit])
    }

    pub fn get_usage_history_since(&self, cutoff: &str) -> Result<Vec<UsageHistoryRow>> {
        self.history_read("WHERE timestamp >= ? ORDER BY timestamp DESC", &[&cutoff])
    }

    /// The rows of [`Self::get_usage_history_since`] one at a time, oldest first: a busy day holds
    /// more of them than fit in memory comfortably.
    pub fn for_each_usage_history_since(
        &self,
        cutoff: &str,
        visit: impl FnMut(UsageHistoryRow),
    ) -> Result<()> {
        self.for_each_history_row("WHERE timestamp >= ? ORDER BY timestamp ASC", &[&cutoff], visit)
    }

    /// Timestamp of the newest usageHistory row, or `""` for an empty table. Rides
    /// `idx_uh_ts`, so it stays cheap at any table size.
    pub fn get_usage_history_watermark(&self) -> Result<String> {
        self.db().with(|conn| {
            conn.query_row(
                "SELECT COALESCE(MAX(timestamp), '') FROM usageHistory",
                [],
                |row| row.get(0),
            )
            .db()
        })
    }

    /// Rows in `(since, until]`, oldest first: the delta a cached window
    /// aggregate has yet to fold in. The low bound is exclusive so a row already
    /// folded in at the watermark is never counted twice.
    pub fn get_usage_history_between(
        &self,
        since: &str,
        until: &str,
    ) -> Result<Vec<UsageHistoryRow>> {
        self.history_read(
            "WHERE timestamp > ? AND timestamp <= ? ORDER BY timestamp ASC, id ASC",
            &[&since, &until],
        )
    }

    /// Fold chart rows while statement cursor remains active, avoiding an O(history) row vector.
    pub fn for_each_usage_history_chart_since(
        &self,
        since: &str,
        mut visit: impl FnMut(UsageChartRow),
    ) -> Result<()> {
        self.db().with(|conn| {
            let mut statement = conn
                .prepare("SELECT timestamp,COALESCE(model,''),COALESCE(promptTokens,0),COALESCE(completionTokens,0),COALESCE(cost,0) FROM usageHistory WHERE timestamp >= ?")
                .db()?;
            let mut rows = statement.query([since]).db()?;
            while let Some(row) = rows.next().db()? {
                visit(UsageChartRow {
                    timestamp: row.get(0).db()?,
                    model: row.get(1).db()?,
                    prompt_tokens: row.get(2).db()?,
                    completion_tokens: row.get(3).db()?,
                    cost: row.get(4).db()?,
                });
            }
            Ok(())
        })
    }

    pub fn get_usage_daily_recent(&self, limit: i64) -> Result<Vec<String>> {
        self.db().with(|c| {
            let mut stmt = c
                .prepare("SELECT data FROM usageDaily ORDER BY dateKey DESC LIMIT ?")
                .db()?;
            let rows = stmt.query_map([limit], |row| row.get(0)).db()?;
            rows.collect::<rusqlite::Result<Vec<_>>>().db()
        })
    }

    pub fn get_usage_daily_range(&self, limit: i64) -> Result<Vec<UsageDailyRow>> {
        self.db().with(|c| {
            let mut stmt = c
                .prepare("SELECT dateKey,data FROM usageDaily ORDER BY dateKey DESC LIMIT ?")
                .db()?;
            let rows = stmt
                .query_map([limit], |row| {
                    Ok(UsageDailyRow {
                        date_key: row.get(0)?,
                        data: row.get(1)?,
                    })
                })
                .db()?;
            rows.collect::<rusqlite::Result<Vec<_>>>().db()
        })
    }

    fn history_read(
        &self,
        predicate: &str,
        args: &[&dyn rusqlite::ToSql],
    ) -> Result<Vec<UsageHistoryRow>> {
        let mut rows = Vec::new();
        self.for_each_history_row(predicate, args, |row| rows.push(row))?;
        Ok(rows)
    }

    fn for_each_history_row(
        &self,
        predicate: &str,
        args: &[&dyn rusqlite::ToSql],
        mut visit: impl FnMut(UsageHistoryRow),
    ) -> Result<()> {
        self.db().with(|conn| {
            let sql = format!("SELECT id,timestamp,COALESCE(provider,''),COALESCE(model,''),COALESCE(connectionId,''),COALESCE(apiKey,''),COALESCE(endpoint,''),COALESCE(promptTokens,0),COALESCE(completionTokens,0),COALESCE(cost,0),COALESCE(status,'ok'),COALESCE(tokens,'{{}}'),COALESCE(meta,'{{}}') FROM usageHistory {predicate}");
            let mut statement = conn.prepare(&sql).db()?;
            let mut rows = statement.query(args).db()?;
            while let Some(row) = rows.next().db()? {
                visit(UsageHistoryRow {
                    id: row.get(0).db()?,
                    timestamp: row.get(1).db()?,
                    provider: row.get(2).db()?,
                    model: row.get(3).db()?,
                    connection_id: row.get(4).db()?,
                    api_key: row.get(5).db()?,
                    endpoint: row.get(6).db()?,
                    prompt_tokens: row.get(7).db()?,
                    completion_tokens: row.get(8).db()?,
                    cost: row.get(9).db()?,
                    status: row.get(10).db()?,
                    tokens: row.get(11).db()?,
                    meta: row.get(12).db()?,
                });
            }
            Ok(())
        })
    }

    /// Reads the speed numbers out of every stored request that has none in `requestPerf` yet:
    /// rows from before the table existed, and rows Node Busbar wrote to the shared database.
    pub fn fill_request_perf(&self) -> Result<()> {
        while self.fill_request_perf_step()? == PERF_BATCH {}
        Ok(())
    }

    /// One batch. The stored requests are read and parsed before the write lock is taken: a first
    /// run over gigabytes takes a minute, and usage rows must still be written meanwhile.
    fn fill_request_perf_step(&self) -> Result<usize> {
        self.db().with(|c| {
            const STALE: &str = "id NOT IN (SELECT id FROM requestDetails)";
            let rows = c
                .prepare(&format!(
                    "{PERF_PICK} WHERE id NOT IN (SELECT id FROM requestPerf) LIMIT {PERF_BATCH}) {PERF_NUMBERS}"
                ))
                .db()?
                .query_map([], |row| Ok((row.get(0)?, [row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?])))
                .db()?
                .collect::<rusqlite::Result<Vec<(String, [i64; 4])>>>()
                .db()?;
            let stale: bool = c
                .query_row(&format!("SELECT EXISTS(SELECT 1 FROM requestPerf WHERE {STALE})"), [], |row| row.get(0))
                .db()?;
            if rows.is_empty() && !stale {
                return Ok(0);
            }
            let tx = c.unchecked_transaction().db()?;
            if stale {
                tx.execute(&format!("DELETE FROM requestPerf WHERE {STALE}"), []).db()?;
            }
            for (id, [ttft, total, completion, output]) in &rows {
                tx.execute_cached(
                    "INSERT OR IGNORE INTO requestPerf(id,ttftMs,totalMs,completionTokens,outputTokens) VALUES(?,?,?,?,?)",
                    rusqlite::params![id, ttft, total, completion, output],
                )
                .db()?;
            }
            tx.commit().db()?;
            Ok(rows.len())
        })
    }

    pub fn get_request_detail_perf(&self) -> Result<Vec<RequestDetailPerfRow>> {
        self.fill_request_perf()?;
        self.db().with(|conn| {
            let mut stmt = conn.prepare("SELECT COALESCE(provider,''),COALESCE(model,''),p.ttftMs,p.totalMs,p.completionTokens,p.outputTokens FROM requestDetails JOIN requestPerf p USING(id)").db()?;
            let rows = stmt.query_map([], |row| Ok(RequestDetailPerfRow {
                provider:row.get(0)?,model:row.get(1)?,ttft_ms:row.get(2)?,total_ms:row.get(3)?,completion_tokens:row.get(4)?,output_tokens:row.get(5)?,
            })).db()?;
            rows.collect::<rusqlite::Result<Vec<_>>>().db()
        })
    }

    pub fn get_model_latency(&self) -> Result<Vec<ModelLatencyAgg>> {
        self.fill_request_perf()?;
        self.db().with(|conn| {
            let mut stmt = conn.prepare("SELECT COALESCE(provider,''),COALESCE(model,''),CAST(COALESCE(AVG(NULLIF(p.ttftMs,0)),0) AS INTEGER),CAST(COALESCE(AVG(p.totalMs),0) AS INTEGER),COUNT(*) FROM requestDetails JOIN requestPerf p USING(id) WHERE p.totalMs>0 GROUP BY provider,model").db()?;
            let rows = stmt.query_map([], |row| Ok(ModelLatencyAgg {
                provider:row.get(0)?,model:row.get(1)?,ttft_ms:row.get(2)?,total_ms:row.get(3)?,samples:row.get(4)?,
            })).db()?;
            rows.collect::<rusqlite::Result<Vec<_>>>().db()
        })
    }

    pub fn get_model_tps_since(&self, since: Option<&str>) -> Result<HashMap<String, f64>> {
        self.fill_request_perf()?;
        self.db().with(|conn| {
            let clause = if since.is_some() {" AND timestamp >= ?"} else {""};
            let sql = format!("SELECT COALESCE(provider,''),COALESCE(model,''),p.ttftMs,p.totalMs,p.completionTokens,p.outputTokens FROM requestDetails JOIN requestPerf p USING(id) WHERE status IN ('success','ok'){clause}");
            let mut stmt = conn.prepare(&sql).db()?;
            let mut rows = if let Some(since) = since { stmt.query([since]).db()? } else { stmt.query([]).db()? };
            let mut totals = HashMap::<String,(i64,i64)>::new();
            while let Some(row) = rows.next().db()? {
                let provider:String=row.get(0).db()?;let model:String=row.get(1).db()?;let ttft:i64=row.get(2).db()?;let total:i64=row.get(3).db()?;
                let completion:i64=row.get(4).db()?;let output:i64=row.get(5).db()?;let tokens=if completion>0 { completion } else { output };
                if total<=0 || tokens<=0 {continue;}
                let mut duration=if ttft>0 && total>ttft && total-ttft>=50 {total-ttft} else {total};
                if tokens as f64/duration as f64*1000.0>300.0 && total>=50 {duration=total;}
                let key=if provider.is_empty(){model.clone()}else{format!("{model} ({provider})")};
                let value=totals.entry(key).or_default();value.0+=tokens;value.1+=duration;
            }
            Ok(totals.into_iter().map(|(key,(tokens,millis))|(key,(tokens as f64/(millis as f64/1000.0)*10.0).round()/10.0)).collect())
        })
    }
}
