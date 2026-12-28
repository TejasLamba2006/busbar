use super::{Repo, key_ledger::KeyRows};
use crate::{Result, SqlExt};
use rusqlite::types::Value;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageWindowTotals {
    pub requests: i64,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub total_tokens: i64,
    pub cost_usd: f64,
}

#[derive(Clone, Debug, Default)]
pub struct SelfServiceSessionQuery {
    pub from: String,
    pub to: String,
    pub sort: String,
    pub order: String,
    pub limit: i64,
    pub offset: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SelfServiceSessionRow {
    pub provider: String,
    pub model: String,
    pub endpoint: String,
    pub requests: i64,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    #[serde(rename = "tokens")]
    pub total_tokens: i64,
    pub cost_usd: f64,
    pub first_seen: String,
    pub last_seen: String,
}

impl Repo {
    pub fn get_api_key_usage_window(
        &self,
        plaintext_key: &str,
        since: &str,
    ) -> Result<UsageWindowTotals> {
        if plaintext_key.is_empty() {
            return Ok(UsageWindowTotals::default());
        }
        self.db().with(|conn| {
            let rows = KeyRows::of(conn, plaintext_key)?;
            let mut sql = format!(
                "SELECT COUNT(*),COALESCE(SUM(COALESCE(promptTokens,0)),0),COALESCE(SUM(COALESCE(completionTokens,0)),0),COALESCE(SUM(COALESCE(promptTokens,0)+COALESCE(completionTokens,0)),0),COALESCE(SUM(COALESCE(cost,0.0)),0.0) FROM usageHistory WHERE {}",
                rows.filter
            );
            if !since.is_empty() {
                sql.push_str(" AND +timestamp>=?");
            }
            let mut values = rows.params().to_vec();
            if !since.is_empty() {
                values.push(Value::Text(since.into()));
            }
            conn.query_row(&sql, rusqlite::params_from_iter(values), |row| {
                Ok(UsageWindowTotals {
                    requests: row.get(0)?,
                    prompt_tokens: row.get(1)?,
                    completion_tokens: row.get(2)?,
                    total_tokens: row.get(3)?,
                    cost_usd: row.get(4)?,
                })
            })
            .db()
        })
    }

    pub fn get_api_key_usage_windows(
        &self,
        plaintext_key: &str,
        day: &str,
        week: &str,
        month: &str,
    ) -> Result<[UsageWindowTotals; 4]> {
        if plaintext_key.is_empty() {
            return Ok([UsageWindowTotals::default(); 4]);
        }
        let mut sql = String::new();
        for start in ["?4", "?5", "?6"] {
            sql.push_str(&format!("COALESCE(SUM(CASE WHEN timestamp>={start} THEN 1 ELSE 0 END),0),COALESCE(SUM(CASE WHEN timestamp>={start} THEN COALESCE(promptTokens,0) ELSE 0 END),0),COALESCE(SUM(CASE WHEN timestamp>={start} THEN COALESCE(completionTokens,0) ELSE 0 END),0),COALESCE(SUM(CASE WHEN timestamp>={start} THEN COALESCE(promptTokens,0)+COALESCE(completionTokens,0) ELSE 0 END),0),COALESCE(SUM(CASE WHEN timestamp>={start} THEN COALESCE(cost,0.0) ELSE 0 END),0.0),"));
        }
        sql.push_str("COUNT(*),COALESCE(SUM(COALESCE(promptTokens,0)),0),COALESCE(SUM(COALESCE(completionTokens,0)),0),COALESCE(SUM(COALESCE(promptTokens,0)+COALESCE(completionTokens,0)),0),COALESCE(SUM(COALESCE(cost,0.0)),0.0) FROM usageHistory WHERE ");
        self.db().with(|conn| {
            let rows = KeyRows::of(conn, plaintext_key)?;
            sql.push_str(rows.filter);
            let mut values = rows.params().to_vec();
            values.extend([day, week, month].map(|start| Value::Text(start.to_owned())));
            let mut stmt = conn.prepare(&format!("SELECT {sql}")).db()?;
            stmt.query_row(rusqlite::params_from_iter(values), |row| {
                let read = |base| -> rusqlite::Result<UsageWindowTotals> {
                    Ok(UsageWindowTotals {
                        requests: row.get(base)?,
                        prompt_tokens: row.get(base + 1)?,
                        completion_tokens: row.get(base + 2)?,
                        total_tokens: row.get(base + 3)?,
                        cost_usd: row.get(base + 4)?,
                    })
                };
                Ok([read(0)?, read(5)?, read(10)?, read(15)?])
            })
            .db()
        })
    }

    pub fn get_api_key_sessions(
        &self,
        plaintext_key: &str,
        query: &SelfServiceSessionQuery,
    ) -> Result<(Vec<SelfServiceSessionRow>, i64)> {
        if plaintext_key.is_empty() {
            return Ok((Vec::new(), 0));
        }
        let mut bounded = String::new();
        let mut bounds = Vec::new();
        if !query.from.is_empty() {
            bounded.push_str(" AND +timestamp>=?");
            bounds.push(Value::Text(query.from.clone()));
        }
        if !query.to.is_empty() {
            bounded.push_str(" AND +timestamp<=?");
            bounds.push(Value::Text(query.to.clone()));
        }
        let order = if query.order.eq_ignore_ascii_case("asc") {
            "ASC"
        } else {
            "DESC"
        };
        let sort = match query.sort.as_str() {
            "firstSeen" => "MIN(timestamp)",
            "requests" => "COUNT(*)",
            "tokens" => "SUM(COALESCE(promptTokens,0)+COALESCE(completionTokens,0))",
            "cost" => "SUM(COALESCE(cost,0.0))",
            _ => "MAX(timestamp)",
        };
        let limit = if query.limit <= 0 { 50 } else { query.limit };
        let offset = query.offset.max(0);
        self.db().with(|conn| {
            let rows = KeyRows::of(conn, plaintext_key)?;
            let filter = format!("{}{bounded}", rows.filter);
            let mut args = rows.params().to_vec();
            args.extend(bounds);
            let total:i64=conn.query_row(&format!("SELECT COUNT(*) FROM (SELECT 1 FROM usageHistory WHERE {filter} GROUP BY COALESCE(provider,''),COALESCE(model,''),COALESCE(endpoint,''))"),rusqlite::params_from_iter(args.iter()),|row|row.get(0)).db()?;
            let sql=format!("SELECT COALESCE(provider,''),COALESCE(model,''),COALESCE(endpoint,''),COUNT(*),COALESCE(SUM(COALESCE(promptTokens,0)),0),COALESCE(SUM(COALESCE(completionTokens,0)),0),COALESCE(SUM(COALESCE(promptTokens,0)+COALESCE(completionTokens,0)),0),COALESCE(SUM(COALESCE(cost,0.0)),0.0),MIN(timestamp),MAX(timestamp) FROM usageHistory WHERE {filter} GROUP BY COALESCE(provider,''),COALESCE(model,''),COALESCE(endpoint,'') ORDER BY {sort} {order},1,2,3 LIMIT ? OFFSET ?");
            let mut values=args.clone(); values.extend([limit.into(),offset.into()]);
            let mut stmt=conn.prepare(&sql).db()?;
            let rows=stmt.query_map(rusqlite::params_from_iter(values),|row|Ok(SelfServiceSessionRow{provider:row.get(0)?,model:row.get(1)?,endpoint:row.get(2)?,requests:row.get(3)?,prompt_tokens:row.get(4)?,completion_tokens:row.get(5)?,total_tokens:row.get(6)?,cost_usd:row.get(7)?,first_seen:row.get(8)?,last_seen:row.get(9)?})).db()?;
            Ok((rows.collect::<rusqlite::Result<Vec<_>>>().db()?,total))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{repo::fixtures, usage::mask_api_key};
    use rusqlite::params;

    #[test]
    fn usage_window_attribution_floor_and_sessions_grouping() {
        let (_file, repo) = fixtures::repo().expect("fixture DB");
        let key = "sk-self-service-000001";
        let masked = mask_api_key(key);
        repo.db().with(|conn| {
            for (ts,provider,model,cost,tokens,owner) in [("2026-11-01T10:00:00Z","openai","gpt-4o",0.5,150,masked.as_str()),("2026-11-02T10:00:00Z","openai","gpt-4o",1.25,225,masked.as_str()),("2026-11-03T10:00:00Z","other","gpt-x",99.0,999,"different")] {
                conn.execute("INSERT INTO usageHistory(timestamp,provider,model,endpoint,apiKey,clientKey,promptTokens,completionTokens,cost) VALUES(?,?,?,'/chat',?,?,?,0,?)",params![ts,provider,model,owner,owner,tokens,cost]).db()?;
            }
            Ok(())
        }).expect("seed");
        assert_eq!(
            repo.get_api_key_usage_window(key, "2026-11-02")
                .expect("window"),
            UsageWindowTotals {
                requests: 1,
                prompt_tokens: 225,
                completion_tokens: 0,
                total_tokens: 225,
                cost_usd: 1.25
            }
        );
        let (rows, total) = repo
            .get_api_key_sessions(
                key,
                &SelfServiceSessionQuery {
                    sort: "lastSeen".into(),
                    ..Default::default()
                },
            )
            .expect("sessions");
        assert_eq!(total, 1);
        assert_eq!(rows[0].requests, 2);
    }
}
