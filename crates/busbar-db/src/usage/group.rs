use crate::SqlExt;
use crate::repo::Repo;
use busbar_core::Result;
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageGroupRow {
    pub provider: String,
    pub model: String,
    pub requests: i64,
    pub errors: i64,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub cost: f64,
    pub last_used: String,
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageClientKeyRow {
    pub client_key: String,
    pub requests: i64,
    pub errors: i64,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub cached_tokens: i64,
    pub cost: f64,
    pub last_used: String,
}
/// What one caller key spent on one provider's model.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UsageClientKeyModelRow {
    pub api_key_id: String,
    /// The caller's key. `legacy` marks the rows without a client key column, where this is the
    /// other key column: the caller's full key in rows the Node version wrote, and the provider's
    /// masked key otherwise.
    pub caller_key: String,
    pub legacy: bool,
    pub provider: String,
    pub model: String,
    pub requests: i64,
    pub errors: i64,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub cached_tokens: i64,
    pub cost: f64,
    pub last_used: String,
}
const CACHED_TOKENS_SQL: &str = "CASE WHEN json_valid(tokens) THEN COALESCE(CAST(json_extract(tokens,'$.cached_tokens') AS INTEGER),CAST(json_extract(tokens,'$.cache_read_input_tokens') AS INTEGER),CAST(json_extract(tokens,'$.prompt_tokens_details.cached_tokens') AS INTEGER),CAST(json_extract(tokens,'$.input_tokens_details.cached_tokens') AS INTEGER),CAST(json_extract(tokens,'$.prompt_eval_cached_count') AS INTEGER),0) ELSE 0 END";
/// What identifies a row of `usageKeyHourly`.
const KEY_HOUR_SQL: &str = "hour,apiKeyId,callerKey,legacy,provider,model";
/// Most usage rows one [`Repo::fold_usage_key_hours`] adds: it holds the write lock while it reads them.
const KEY_HOUR_BATCH: i64 = 2_000;

/// One usage row as a `usageKeyHourly` row, in that table's column order.
///
/// Sums of rounded sums can differ from the plain sum in the last digit, so the cost is split into
/// whole 2^-20 dollars, which add up exactly, and a tiny rest.
fn key_hour_row_sql() -> String {
    format!(
        "SELECT substr(timestamp,1,13) AS hour,COALESCE(apiKeyId,'') AS apiKeyId,COALESCE(NULLIF(clientKey,''),apiKey,'') AS callerKey,CASE WHEN COALESCE(clientKey,'')='' THEN 1 ELSE 0 END AS legacy,COALESCE(provider,'') AS provider,COALESCE(model,'') AS model,\
         1 AS requests,CASE WHEN status NOT IN ('ok','success') AND status <> 'canceled' THEN 1 ELSE 0 END AS errors,COALESCE(promptTokens,0) AS promptTokens,COALESCE(completionTokens,0) AS completionTokens,{CACHED_TOKENS_SQL} AS cachedTokens,\
         CAST(COALESCE(cost,0)*1048576 AS INTEGER) AS costUnits,COALESCE(cost,0)*1048576-CAST(COALESCE(cost,0)*1048576 AS INTEGER) AS costRest,timestamp AS lastUsed,id AS lastId FROM usageHistory"
    )
}

/// Keeps `usageKeyHourly` right when stored usage rows go or change, whichever process does it.
///
/// Retention deletes the oldest rows first, so a deleted row leaves the sums and `lastUsed` stays.
/// A changed row (a renamed provider) empties the table, and the background fold fills it again.
/// An SQLite that cannot parse a trigger refuses the whole database, so these use no newer syntax
/// than `UPDATE FROM` (3.33): Node Busbar opens the same file with its own SQLite.
pub(crate) fn key_hour_triggers_sql() -> String {
    let row = key_hour_row_sql();
    let subtract = ["requests", "errors", "promptTokens", "completionTokens", "cachedTokens", "costUnits", "costRest"]
        .map(|column| format!("{column}=usageKeyHourly.{column}-gone.{column}"))
        .join(",");
    let same = KEY_HOUR_SQL
        .split(',')
        .map(|column| format!("usageKeyHourly.{column}=gone.{column}"))
        .collect::<Vec<_>>()
        .join(" AND ");
    format!(
        "CREATE TRIGGER IF NOT EXISTS trg_ukh_delete BEFORE DELETE ON usageHistory BEGIN \
         UPDATE usageKeyHourly SET {subtract} FROM ({row} WHERE id=OLD.id) AS gone WHERE {same} AND usageKeyHourly.lastId>=OLD.id; \
         DELETE FROM usageKeyHourly WHERE requests=0 AND ({KEY_HOUR_SQL})=(SELECT {KEY_HOUR_SQL} FROM ({row} WHERE id=OLD.id)); END; \
         CREATE TRIGGER IF NOT EXISTS trg_ukh_update AFTER UPDATE ON usageHistory WHEN OLD.id<=(SELECT MAX(lastId) FROM usageKeyHourly) BEGIN \
         DELETE FROM usageKeyHourly; END;"
    )
}
impl Repo {
    pub fn fold_usage_group_by_provider(rows: &[UsageGroupRow]) -> Vec<UsageGroupRow> {
        let mut out = BTreeMap::<String, UsageGroupRow>::new();
        for row in rows {
            let a = out
                .entry(row.provider.clone())
                .or_insert_with(|| UsageGroupRow {
                    provider: row.provider.clone(),
                    ..Default::default()
                });
            a.requests += row.requests;
            a.errors += row.errors;
            a.prompt_tokens += row.prompt_tokens;
            a.completion_tokens += row.completion_tokens;
            a.cost += row.cost;
            if row.last_used > a.last_used {
                a.last_used = row.last_used.clone();
            }
        }
        out.into_values().collect()
    }
    pub fn top_usage_group_by_tokens(rows: &[UsageGroupRow]) -> Option<(String, String, i64)> {
        rows.iter()
            .map(|r| {
                (
                    r.provider.clone(),
                    r.model.clone(),
                    r.prompt_tokens + r.completion_tokens,
                )
            })
            .max_by(|a, b| {
                a.2.cmp(&b.2)
                    .then_with(|| b.0.cmp(&a.0))
                    .then_with(|| b.1.cmp(&a.1))
            })
    }
    pub fn get_usage_group_by_provider_since(&self, since: &str) -> Result<Vec<UsageGroupRow>> {
        self.usage_group_since(since, false)
    }
    pub fn get_usage_group_by_model_since(&self, since: &str) -> Result<Vec<UsageGroupRow>> {
        self.usage_group_since(since, true)
    }
    fn usage_group_since(&self, since: &str, by_model: bool) -> Result<Vec<UsageGroupRow>> {
        self.db().with(|c|{let group=if by_model{"COALESCE(provider,''),COALESCE(model,'')"}else{"COALESCE(provider,''),''"};let sql=format!("SELECT {group},COUNT(*),SUM(CASE WHEN status NOT IN ('ok','success') AND status <> 'canceled' THEN 1 ELSE 0 END),COALESCE(SUM(promptTokens),0),COALESCE(SUM(completionTokens),0),COALESCE(SUM(cost),0),MAX(timestamp) FROM usageHistory WHERE timestamp >= ? GROUP BY {group}");let mut s=c.prepare(&sql).db()?;let rows=s.query_map([since],|r|Ok(UsageGroupRow{provider:r.get(0)?,model:r.get(1)?,requests:r.get(2)?,errors:r.get(3)?,prompt_tokens:r.get(4)?,completion_tokens:r.get(5)?,cost:r.get(6)?,last_used:r.get(7)?})).db()?;rows.collect::<rusqlite::Result<Vec<_>>>().db()})
    }
    pub fn get_usage_group_by_client_key_since(
        &self,
        since: &str,
    ) -> Result<Vec<UsageClientKeyRow>> {
        self.db().with(|conn| {
            let sql = format!("SELECT COALESCE(clientKey,''),COUNT(*),SUM(CASE WHEN status NOT IN ('ok','success') AND status <> 'canceled' THEN 1 ELSE 0 END),COALESCE(SUM(promptTokens),0),COALESCE(SUM(completionTokens),0),COALESCE(SUM(cost),0),MAX(timestamp),COALESCE(SUM({CACHED_TOKENS_SQL}),0) FROM usageHistory WHERE timestamp >= ? GROUP BY COALESCE(clientKey,'')");
            let mut statement = conn.prepare(&sql).db()?;
            let rows = statement
                .query_map([since], |row| {
                    Ok(UsageClientKeyRow {
                        client_key: row.get(0)?,
                        requests: row.get(1)?,
                        errors: row.get(2)?,
                        prompt_tokens: row.get(3)?,
                        completion_tokens: row.get(4)?,
                        cost: row.get(5)?,
                        last_used: row.get(6)?,
                        cached_tokens: row.get(7)?,
                    })
                })
                .db()?;
            rows.collect::<rusqlite::Result<Vec<_>>>().db()
        })
    }
    /// Adds the next usage rows to `usageKeyHourly`, oldest first; true when a full batch is still
    /// waiting. `lastId` marks how far the table has got: it can only point at a row that was added.
    pub fn fold_usage_key_hours(&self) -> Result<bool> {
        self.db().with(|conn| {
            let row = key_hour_row_sql();
            conn.execute(
                &format!(
                    "INSERT INTO usageKeyHourly({KEY_HOUR_SQL},requests,errors,promptTokens,completionTokens,cachedTokens,costUnits,costRest,lastUsed,lastId) \
                     SELECT {KEY_HOUR_SQL},COUNT(*),SUM(errors),SUM(promptTokens),SUM(completionTokens),SUM(cachedTokens),SUM(costUnits),SUM(costRest),MAX(lastUsed),MAX(lastId) \
                     FROM ({row} WHERE id>COALESCE((SELECT MAX(lastId) FROM usageKeyHourly),0) ORDER BY id LIMIT {KEY_HOUR_BATCH}) GROUP BY 1,2,3,4,5,6 \
                     ON CONFLICT({KEY_HOUR_SQL}) DO UPDATE SET requests=requests+excluded.requests,errors=errors+excluded.errors,promptTokens=promptTokens+excluded.promptTokens,completionTokens=completionTokens+excluded.completionTokens,cachedTokens=cachedTokens+excluded.cachedTokens,costUnits=costUnits+excluded.costUnits,costRest=costRest+excluded.costRest,lastUsed=MAX(lastUsed,excluded.lastUsed),lastId=excluded.lastId"
                ),
                [],
            )
            .db()?;
            conn.query_row(
                &format!("SELECT COALESCE((SELECT MAX(id) FROM usageHistory)-(SELECT MAX(lastId) FROM usageKeyHourly)>={KEY_HOUR_BATCH},0)"),
                [],
                |row| row.get(0),
            )
            .db()
        })
    }
    /// [`Self::get_usage_group_by_client_key_since`] split by provider and model.
    ///
    /// Whole hours come from `usageKeyHourly`. Only the hour `since` falls in and the rows not
    /// folded yet are read from the ledger.
    pub fn get_usage_by_client_key_and_model_since(
        &self,
        since: &str,
    ) -> Result<Vec<UsageClientKeyModelRow>> {
        // `hour_end` sorts after every timestamp in the hour of `since`.
        let (hour, hour_end) = match since.get(..13) {
            Some(hour) => (hour, format!("{hour}\u{10ffff}")),
            None => (since, since.to_owned()),
        };
        self.db().with(|conn| {
            let row = key_hour_row_sql();
            let sql = format!(
                "SELECT apiKeyId,callerKey,legacy,provider,model,SUM(requests),SUM(errors),SUM(promptTokens),SUM(completionTokens),SUM(cachedTokens),(SUM(costUnits)+SUM(costRest))/1048576,MAX(lastUsed) FROM (\
                 SELECT * FROM usageKeyHourly WHERE hour>?2 \
                 UNION ALL {row} WHERE id>COALESCE((SELECT MAX(lastId) FROM usageKeyHourly),0) AND timestamp>?3 \
                 UNION ALL {row} WHERE timestamp BETWEEN ?1 AND ?3) GROUP BY 1,2,3,4,5 ORDER BY 1,2,3,4,5"
            );
            let mut statement = conn.prepare(&sql).db()?;
            let rows = statement
                .query_map([since, hour, &hour_end], |row| {
                    Ok(UsageClientKeyModelRow {
                        api_key_id: row.get(0)?,
                        caller_key: row.get(1)?,
                        legacy: row.get::<_, i64>(2)? == 1,
                        provider: row.get(3)?,
                        model: row.get(4)?,
                        requests: row.get(5)?,
                        errors: row.get(6)?,
                        prompt_tokens: row.get(7)?,
                        completion_tokens: row.get(8)?,
                        cached_tokens: row.get(9)?,
                        cost: row.get(10)?,
                        last_used: row.get(11)?,
                    })
                })
                .db()?;
            rows.collect::<rusqlite::Result<Vec<_>>>().db()
        })
    }
    pub fn get_usage_top_model_since(&self, since: &str) -> Result<Option<(String, String, i64)>> {
        self.db().with(|c|c.query_row("SELECT COALESCE(provider,''),COALESCE(model,''),SUM(COALESCE(promptTokens,0)+COALESCE(completionTokens,0)) FROM usageHistory WHERE timestamp >= ? GROUP BY COALESCE(provider,''),COALESCE(model,'') ORDER BY 3 DESC,1,2 LIMIT 1",[since],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional().db())
    }
}
