use super::*;
use crate::{CachedSql, SqlExt};
use crate::repo::{AgentSessionUpsert, Repo, upsert_agent_session_on};
use busbar_core::{Error, Result};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::time::Duration;

pub const DEFAULT_REQUEST_DETAIL_RETENTION: Duration = Duration::from_secs(30 * 24 * 60 * 60);
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UsageWindow {
    pub period: String,
    pub cutoff: Option<String>,
}
impl UsageWindow {
    pub fn new(period: impl Into<String>, cutoff: Option<String>) -> Self {
        Self {
            period: period.into(),
            cutoff,
        }
    }
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageHistoryRow {
    pub id: i64,
    pub timestamp: String,
    pub provider: String,
    pub model: String,
    pub connection_id: String,
    pub api_key: String,
    pub endpoint: String,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub cost: f64,
    pub status: String,
    pub tokens: String,
    pub meta: String,
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageDailyRow {
    pub date_key: String,
    pub data: String,
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageChartRow {
    pub timestamp: String,
    pub model: String,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub cost: f64,
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestDetailListRow {
    pub id: String,
    pub timestamp: String,
    pub provider: String,
    pub model: String,
    pub connection_id: String,
    pub status: String,
    pub latency_ttft: i64,
    pub latency_total: i64,
    pub tokens_json: String,
    pub account: String,
    pub cost: f64,
    pub combo: String,
    pub protocol: String,
    pub loop_warning: String,
}

/// Busbar keeps the lifetime request count in `_meta` and shows it on its dashboard.
fn count_lifetime_requests(conn: &rusqlite::Connection, requests: usize) -> Result<()> {
    conn.execute_cached(
        "INSERT INTO _meta(key,value) VALUES('totalRequestsLifetime',CAST(?1 AS TEXT)) ON CONFLICT(key) DO UPDATE SET value=CAST(COALESCE(CAST(value AS INTEGER),0)+?1 AS TEXT)",
        [requests as i64],
    )
    .db()?;
    Ok(())
}

pub(super) fn read_day(conn: &rusqlite::Connection, date_key: &str) -> Result<Option<String>> {
    conn.query_row_cached("SELECT data FROM usageDaily WHERE dateKey=?", [date_key], |r| r.get(0))
        .optional()
        .db()
}

pub(super) fn write_day(conn: &rusqlite::Connection, date_key: &str, data: &str) -> Result<()> {
    conn.execute_cached("INSERT INTO usageDaily(dateKey,data) VALUES(?,?) ON CONFLICT(dateKey) DO UPDATE SET data=excluded.data", params![date_key, data])
        .db()?;
    Ok(())
}

impl Repo {
    pub fn insert_usage_history(&self, row: &UsageHistoryWrite) -> Result<i64> {
        self.db().with(|c|{let tx=c.unchecked_transaction().db()?;tx.execute_cached("INSERT INTO usageHistory(timestamp,provider,model,connectionId,apiKey,clientKey,endpoint,promptTokens,completionTokens,cost,status,tokens,meta,sessionTag,tags,apiKeyId) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",params![now_rfc3339(),row.provider,row.model,row.connection_id,row.api_key,row.client_key,row.endpoint,row.prompt_tokens,row.completion_tokens,row.cost,row.status,row.tokens,row.meta,row.session_tag,row.tags,row.api_key_id]).db()?;let id=tx.last_insert_rowid();count_lifetime_requests(&tx,1)?;tx.commit().db()?;Ok(id)})
    }
    pub fn write_usage_bundle(&self, bundle: &UsageBundleWrite) -> Result<i64> {
        self.write_usage_bundle_with_session(bundle, None)
    }

    pub fn write_usage_bundle_with_session(
        &self,
        bundle: &UsageBundleWrite,
        session: Option<&AgentSessionUpsert>,
    ) -> Result<i64> {
        self.db().with(|c| {
            let tx = c.unchecked_transaction().db()?;
            let id = Self::insert_usage_bundle(&tx, bundle)?;
            count_lifetime_requests(&tx, 1)?;
            if let Some(session) = session {
                upsert_agent_session_on(&tx, session)?;
            }
            tx.commit().db()?;
            Ok(id)
        })
    }
    /// Writes many bundles in one transaction (one WAL commit), with their session and daily
    /// totals; all land or none do.
    pub fn write_usage_bundles(&self, bundles: &[UsageBundleWrite]) -> Result<()> {
        let mut memo = super::daily::lock_memo();
        let day = self.db().with(|c| {
            let tx = c.unchecked_transaction().db()?;
            for bundle in bundles {
                Self::insert_usage_bundle(&tx, bundle)?;
            }
            count_lifetime_requests(&tx, bundles.len())?;
            for session in bundles.iter().filter_map(|bundle| bundle.session.as_ref()) {
                upsert_agent_session_on(&tx, session)?;
            }
            let day = memo.add_served(&tx, self.db().path(), bundles)?;
            tx.commit().db()?;
            Ok(day)
        })?;
        memo.landed(self.db().path(), day);
        Ok(())
    }
    fn insert_usage_bundle(tx: &rusqlite::Connection, bundle: &UsageBundleWrite) -> Result<i64> {
        let row = &bundle.history;
        tx.execute_cached("INSERT INTO usageHistory(timestamp,provider,model,connectionId,apiKey,clientKey,endpoint,promptTokens,completionTokens,cost,status,tokens,meta,sessionTag,tags,apiKeyId) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",params![now_rfc3339(),row.provider,row.model,row.connection_id,row.api_key,row.client_key,row.endpoint,row.prompt_tokens,row.completion_tokens,row.cost,row.status,row.tokens,row.meta,row.session_tag,row.tags,row.api_key_id]).db()?;
        let id = tx.last_insert_rowid();
        if let Some(d) = &bundle.detail {
            tx.execute_cached("INSERT INTO requestDetails(id,timestamp,provider,model,connectionId,status,data) VALUES(?,?,?,?,?,?,CAST(? AS TEXT)) ON CONFLICT(id) DO NOTHING",params![d.id,now_millis(),row.provider,row.model,row.connection_id,row.status,&d.data]).db()?;
        }
        if let Some(d) = &bundle.daily {
            write_day(tx, &d.date_key, &d.data)?;
        }
        if let Some(a) = &bundle.compression {
            super::compression::insert_compression_row(tx, a, &super::compression::table_input_price)?;
        }
        Ok(id)
    }
    pub fn get_usage_daily(&self, date_key: &str) -> Result<Option<String>> {
        self.db().with(|c| read_day(c, date_key))
    }
    pub fn upsert_usage_daily(&self, date_key: &str, data: &str) -> Result<()> {
        self.db().with(|c| write_day(c, date_key, data))
    }
    pub fn insert_request_detail(
        &self,
        id: &str,
        provider: &str,
        model: &str,
        connection_id: &str,
        status: &str,
        data: &str,
    ) -> Result<()> {
        self.db().with(|c|c.execute("INSERT INTO requestDetails(id,timestamp,provider,model,connectionId,status,data) VALUES(?,?,?,?,?,?,?) ON CONFLICT(id) DO NOTHING",params![id,now_millis(),provider,model,connection_id,status,data]).db().map(|_|()))
    }
    pub fn get_request_detail_by_id(&self, id: &str) -> Result<Option<String>> {
        self.db().with(|c| {
            c.query_row("SELECT data FROM requestDetails WHERE id=?", [id], |r| {
                r.get(0)
            })
            .optional()
            .db()
        })
    }
    pub fn get_request_details_paged(
        &self,
        limit: i64,
        offset: i64,
        since: Option<&str>,
    ) -> Result<(Vec<RequestDetailListRow>, i64)> {
        self.get_request_details_of(limit, offset, since, None)
    }

    /// The page of rows served by `connections` (`None`: every connection); the total counts only
    /// those, so a client's paging says nothing about other rows.
    pub fn get_request_details_of(
        &self,
        limit: i64,
        offset: i64,
        since: Option<&str>,
        connections: Option<&[String]>,
    ) -> Result<(Vec<RequestDetailListRow>, i64)> {
        if connections.is_some_and(<[String]>::is_empty) {
            return Ok((Vec::new(), 0));
        }
        self.db().with(|c|{use rusqlite::types::Value as Sql;let mut args:Vec<Sql>=Vec::new();let mut conditions=Vec::new();if let Some(s)=since{conditions.push("timestamp >= ?".to_owned());args.push(Sql::from(s.to_owned()));}
if let Some(ids)=connections{conditions.push(format!("connectionId IN ({})",vec!["?";ids.len()].join(",")));args.extend(ids.iter().cloned().map(Sql::from));}let pred=if conditions.is_empty(){String::new()}else{format!("WHERE {}",conditions.join(" AND "))};let count_sql=format!("SELECT COUNT(*) FROM requestDetails {pred}");let total=c.query_row(&count_sql,rusqlite::params_from_iter(&args),|r|r.get(0)).db()?;let sql=format!("SELECT id,timestamp,COALESCE(provider,''),COALESCE(model,''),COALESCE(connectionId,''),COALESCE(status,''),CASE WHEN json_valid(data) THEN COALESCE(CAST(json_extract(data,'$.latency.ttft') AS INTEGER),0) ELSE 0 END,CASE WHEN json_valid(data) THEN COALESCE(CAST(json_extract(data,'$.latency.total') AS INTEGER),0) ELSE 0 END,CASE WHEN json_valid(data) THEN COALESCE(json_extract(data,'$.tokens'),'{{}}') ELSE '{{}}' END,CASE WHEN json_valid(data) THEN COALESCE(json_extract(data,'$.account'),'') ELSE '' END,CASE WHEN json_valid(data) THEN COALESCE(CAST(json_extract(data,'$.cost') AS REAL),0) ELSE 0 END,CASE WHEN json_valid(data) THEN COALESCE(json_extract(data,'$.combo'),'') ELSE '' END,CASE WHEN json_valid(data) THEN COALESCE(json_extract(data,'$.protocol'),'') ELSE '' END,CASE WHEN json_valid(data) THEN COALESCE(json_extract(data,'$.loopWarning'),json_extract(data,'$.anomalies[0].message'),'') ELSE '' END,json_valid(data) FROM requestDetails {pred} ORDER BY timestamp DESC LIMIT ? OFFSET ?");let mut stmt=c.prepare(&sql).db()?;args.push(Sql::from(limit));args.push(Sql::from(offset));let mut rows=stmt.query(rusqlite::params_from_iter(&args)).db()?;let mut out=Vec::new();while let Some(r)=rows.next().db()?{if r.get::<_,i64>(14).db()?==0{return Err(Error::Db(format!("requestDetails {} has unreadable data",r.get::<_,String>(0).db()?)));}out.push(RequestDetailListRow{id:r.get(0).db()?,timestamp:r.get(1).db()?,provider:r.get(2).db()?,model:r.get(3).db()?,connection_id:r.get(4).db()?,status:r.get(5).db()?,latency_ttft:r.get(6).db()?,latency_total:r.get(7).db()?,tokens_json:r.get(8).db()?,account:r.get(9).db()?,cost:r.get(10).db()?,combo:r.get(11).db()?,protocol:r.get(12).db()?,loop_warning:r.get(13).db()?});}Ok((out,total))})
    }
    pub fn get_request_details_error_count_since(&self, since: &str) -> Result<i64> {
        self.db().with(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM requestDetails WHERE status='error' AND timestamp >= ?",
                [since],
                |r| r.get(0),
            )
            .db()
        })
    }
}

#[derive(Clone, Debug, Default)]
pub struct UsageBundleWrite {
    pub history: UsageHistoryWrite,
    pub daily: Option<DailyUsageWrite>,
    pub detail: Option<RequestDetailWrite>,
    pub compression: Option<CompressionAnalyticsRecord>,
    /// Set for a served chat request: the usage writer adds it to this agent session and to the
    /// day's totals in the transaction of the row itself.
    pub session: Option<AgentSessionUpsert>,
}
#[derive(Clone, Debug, Default)]
pub struct DailyUsageWrite {
    pub date_key: String,
    pub data: String,
}
#[derive(Clone, Debug, Default)]
pub struct RequestDetailWrite {
    pub id: String,
    pub data: Vec<u8>,
}
#[derive(Clone, Debug, Default)]
pub struct UsageHistoryWrite {
    pub provider: String,
    pub model: String,
    pub connection_id: String,
    pub api_key: String,
    pub client_key: String,
    pub endpoint: String,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub cost: f64,
    pub status: String,
    pub tokens: String,
    pub meta: String,
    pub session_tag: String,
    /// Comma-joined effective routing tags the request was booked under (tag budgets read it).
    pub tags: String,
    /// The id of the API key that made the request; a client's usage pages filter on it.
    pub api_key_id: String,
}
