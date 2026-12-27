use super::*;
use crate::SqlExt;
use crate::repo::Repo;
use nr_core::Result;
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

    /// Failed requests served by `connections` at or after `since` (`""`: ever).
    pub fn count_request_errors_of(&self, connections: &[String], since: &str) -> Result<i64> {
        if connections.is_empty() {
            return Ok(0);
        }
        let sql = format!(
            "SELECT COUNT(*) FROM requestDetails WHERE status='error' AND timestamp >= ? AND connectionId IN ({})",
            vec!["?"; connections.len()].join(",")
        );
        let mut args: Vec<&dyn rusqlite::ToSql> = vec![&since];
        args.extend(connections.iter().map(|id| id as &dyn rusqlite::ToSql));
        self.db().with(|c| c.query_row(&sql, args.as_slice(), |row| row.get(0)).db())
    }

    pub fn get_recent_usage_history(&self, limit: i64) -> Result<Vec<UsageHistoryRow>> {
        self.history_read("ORDER BY timestamp DESC LIMIT ?", &[&limit])
    }

    pub fn get_usage_history_since(&self, cutoff: &str) -> Result<Vec<UsageHistoryRow>> {
        self.history_read("WHERE timestamp >= ? ORDER BY timestamp DESC", &[&cutoff])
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

    pub fn get_usage_history_chart_since(&self, since: &str) -> Result<Vec<UsageChartRow>> {
        self.db().with(|c| {
            let mut stmt = c.prepare("SELECT timestamp,COALESCE(model,''),COALESCE(promptTokens,0),COALESCE(completionTokens,0),COALESCE(cost,0) FROM usageHistory WHERE timestamp >= ?").db()?;
            let rows = stmt.query_map([since], |row| Ok(UsageChartRow {
                timestamp: row.get(0)?, model: row.get(1)?, prompt_tokens: row.get(2)?,
                completion_tokens: row.get(3)?, cost: row.get(4)?,
            })).db()?;
            rows.collect::<rusqlite::Result<Vec<_>>>().db()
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
        self.db().with(|conn| {
            let sql = format!("SELECT id,timestamp,COALESCE(provider,''),COALESCE(model,''),COALESCE(connectionId,''),COALESCE(apiKey,''),COALESCE(endpoint,''),COALESCE(promptTokens,0),COALESCE(completionTokens,0),COALESCE(cost,0),COALESCE(status,'ok'),COALESCE(tokens,'{{}}'),COALESCE(meta,'{{}}') FROM usageHistory {predicate}");
            let mut stmt = conn.prepare(&sql).db()?;
            let rows = stmt.query_map(args, |row| Ok(UsageHistoryRow {
                id:row.get(0)?,timestamp:row.get(1)?,provider:row.get(2)?,model:row.get(3)?,
                connection_id:row.get(4)?,api_key:row.get(5)?,endpoint:row.get(6)?,prompt_tokens:row.get(7)?,
                completion_tokens:row.get(8)?,cost:row.get(9)?,status:row.get(10)?,tokens:row.get(11)?,meta:row.get(12)?,
            })).db()?;
            rows.collect::<rusqlite::Result<Vec<_>>>().db()
        })
    }

    pub fn get_request_detail_perf(&self) -> Result<Vec<RequestDetailPerfRow>> {
        self.db().with(|conn| {
            let mut stmt = conn.prepare("SELECT COALESCE(provider,''),COALESCE(model,''),CASE WHEN json_valid(data) THEN COALESCE(CAST(json_extract(data,'$.latency.ttft') AS INTEGER),0) ELSE 0 END,CASE WHEN json_valid(data) THEN COALESCE(CAST(json_extract(data,'$.latency.total') AS INTEGER),0) ELSE 0 END,CASE WHEN json_valid(data) THEN COALESCE(CAST(json_extract(data,'$.tokens.completion_tokens') AS INTEGER),0) ELSE 0 END,CASE WHEN json_valid(data) THEN COALESCE(CAST(json_extract(data,'$.tokens.output_tokens') AS INTEGER),0) ELSE 0 END FROM requestDetails").db()?;
            let rows = stmt.query_map([], |row| Ok(RequestDetailPerfRow {
                provider:row.get(0)?,model:row.get(1)?,ttft_ms:row.get(2)?,total_ms:row.get(3)?,completion_tokens:row.get(4)?,output_tokens:row.get(5)?,
            })).db()?;
            rows.collect::<rusqlite::Result<Vec<_>>>().db()
        })
    }

    pub fn get_model_latency(&self) -> Result<Vec<ModelLatencyAgg>> {
        self.db().with(|conn| {
            let mut stmt = conn.prepare("SELECT COALESCE(provider,''),COALESCE(model,''),CAST(COALESCE(AVG(NULLIF(CAST(json_extract(data,'$.latency.ttft') AS INTEGER),0)),0) AS INTEGER),CAST(COALESCE(AVG(CAST(json_extract(data,'$.latency.total') AS INTEGER)),0) AS INTEGER),COUNT(*) FROM requestDetails WHERE json_valid(data) AND CAST(COALESCE(json_extract(data,'$.latency.total'),0) AS INTEGER)>0 GROUP BY provider,model").db()?;
            let rows = stmt.query_map([], |row| Ok(ModelLatencyAgg {
                provider:row.get(0)?,model:row.get(1)?,ttft_ms:row.get(2)?,total_ms:row.get(3)?,samples:row.get(4)?,
            })).db()?;
            rows.collect::<rusqlite::Result<Vec<_>>>().db()
        })
    }

    pub fn get_model_tps_since(&self, since: Option<&str>) -> Result<HashMap<String, f64>> {
        self.db().with(|conn| {
            let clause = if since.is_some() {" AND timestamp >= ?"} else {""};
            let sql = format!("SELECT COALESCE(provider,''),COALESCE(model,''),CASE WHEN json_valid(data) THEN COALESCE(CAST(json_extract(data,'$.latency.ttft') AS INTEGER),0) ELSE 0 END,CASE WHEN json_valid(data) THEN COALESCE(CAST(json_extract(data,'$.latency.total') AS INTEGER),0) ELSE 0 END,CASE WHEN json_valid(data) THEN COALESCE(CAST(json_extract(data,'$.tokens.completion_tokens') AS INTEGER),0) ELSE 0 END,CASE WHEN json_valid(data) THEN COALESCE(CAST(json_extract(data,'$.tokens.output_tokens') AS INTEGER),0) ELSE 0 END FROM requestDetails WHERE status IN ('success','ok'){clause}");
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
