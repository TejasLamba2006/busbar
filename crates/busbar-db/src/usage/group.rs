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
            let cached = "CASE WHEN json_valid(tokens) THEN COALESCE(CAST(json_extract(tokens,'$.cached_tokens') AS INTEGER),CAST(json_extract(tokens,'$.cache_read_input_tokens') AS INTEGER),CAST(json_extract(tokens,'$.prompt_tokens_details.cached_tokens') AS INTEGER),CAST(json_extract(tokens,'$.input_tokens_details.cached_tokens') AS INTEGER),CAST(json_extract(tokens,'$.prompt_eval_cached_count') AS INTEGER),0) ELSE 0 END";
            let sql = format!("SELECT COALESCE(clientKey,''),COUNT(*),SUM(CASE WHEN status NOT IN ('ok','success') AND status <> 'canceled' THEN 1 ELSE 0 END),COALESCE(SUM(promptTokens),0),COALESCE(SUM(completionTokens),0),COALESCE(SUM(cost),0),MAX(timestamp),COALESCE(SUM({cached}),0) FROM usageHistory WHERE timestamp >= ? GROUP BY COALESCE(clientKey,'')");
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
    pub fn get_usage_top_model_since(&self, since: &str) -> Result<Option<(String, String, i64)>> {
        self.db().with(|c|c.query_row("SELECT COALESCE(provider,''),COALESCE(model,''),SUM(COALESCE(promptTokens,0)+COALESCE(completionTokens,0)) FROM usageHistory WHERE timestamp >= ? GROUP BY COALESCE(provider,''),COALESCE(model,'') ORDER BY 3 DESC,1,2 LIMIT 1",[since],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional().db())
    }
}
