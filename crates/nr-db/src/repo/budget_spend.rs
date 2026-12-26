use super::Repo;
use crate::{Result, SqlExt};
use nr_policy::budget::Spend;
use rusqlite::params;

impl Repo {
    pub fn spend_for_key_since(&self, raw_key: &str, since: &str) -> Result<Spend> {
        if raw_key.is_empty() {
            return Ok(Spend::default());
        }
        let masked = mask_api_key(raw_key);
        let mut sql = String::from(
            "SELECT COALESCE(SUM(CAST(ROUND(COALESCE(cost,0.0)*1000000) AS INTEGER)),0),COALESCE(SUM(COALESCE(promptTokens,0)+COALESCE(completionTokens,0)),0) FROM usageHistory WHERE (clientKey=? OR apiKey=? OR apiKey=?)",
        );
        if !since.is_empty() {
            sql.push_str(" AND timestamp>=?");
        }
        self.db().with(|conn| {
            let pair = if since.is_empty() {
                conn.query_row(&sql, params![masked, raw_key, masked], |row| {
                    Ok(Spend {
                        micros: row.get(0)?,
                        tokens: row.get(1)?,
                    })
                })
                .db()?
            } else {
                conn.query_row(&sql, params![masked, raw_key, masked, since], |row| {
                    Ok(Spend {
                        micros: row.get(0)?,
                        tokens: row.get(1)?,
                    })
                })
                .db()?
            };
            Ok(pair)
        })
    }

    pub fn spend_for_provider_since(&self, provider: &str, since: &str) -> Result<Spend> {
        if provider.is_empty() {
            return Ok(Spend::default());
        }
        let mut sql = String::from(
            "SELECT COALESCE(SUM(CAST(ROUND(COALESCE(cost,0.0)*1000000) AS INTEGER)),0),COALESCE(SUM(COALESCE(promptTokens,0)+COALESCE(completionTokens,0)),0) FROM usageHistory WHERE provider IN (?,?)",
        );
        if !since.is_empty() {
            sql.push_str(" AND timestamp>=?");
        }
        self.db().with(|conn| {
            let spend = if since.is_empty() {
                conn.query_row(&sql, super::stored_provider_ids(provider), |row| {
                    Ok(Spend {
                        micros: row.get(0)?,
                        tokens: row.get(1)?,
                    })
                })
                .db()?
            } else {
                conn.query_row(&sql, params![super::stored_provider_ids(provider)[0], super::stored_provider_ids(provider)[1], since], |row| {
                    Ok(Spend {
                        micros: row.get(0)?,
                        tokens: row.get(1)?,
                    })
                })
                .db()?
            };
            Ok(spend)
        })
    }

    pub fn spend_for_key_tag_since(&self, raw_key: &str, tag: &str, since: &str) -> Result<Spend> {
        if raw_key.is_empty() || tag.trim().is_empty() {
            return Ok(Spend::default());
        }
        let masked = mask_api_key(raw_key);
        let mut sql = String::from(
            "SELECT COALESCE(SUM(CAST(ROUND(COALESCE(cost,0.0)*1000000) AS INTEGER)),0),COALESCE(SUM(COALESCE(promptTokens,0)+COALESCE(completionTokens,0)),0) FROM usageHistory WHERE (clientKey=? OR apiKey=? OR apiKey=?) AND instr(','||COALESCE(tags,'')||',',','||?||',')>0",
        );
        if !since.is_empty() {
            sql.push_str(" AND timestamp>=?");
        }
        self.db().with(|conn| {
            let tag = tag.trim().to_lowercase();
            let spend = if since.is_empty() {
                conn.query_row(&sql, params![masked, raw_key, masked, tag], |row| {
                    Ok(Spend {
                        micros: row.get(0)?,
                        tokens: row.get(1)?,
                    })
                })
                .db()?
            } else {
                conn.query_row(&sql, params![masked, raw_key, masked, tag, since], |row| {
                    Ok(Spend {
                        micros: row.get(0)?,
                        tokens: row.get(1)?,
                    })
                })
                .db()?
            };
            Ok(spend)
        })
    }

    pub fn spend_for_model_since(
        &self,
        raw_key: &str,
        models: &[String],
        since: &str,
    ) -> Result<Spend> {
        if raw_key.is_empty() || models.is_empty() {
            return Ok(Spend::default());
        }
        let masked = mask_api_key(raw_key);
        let placeholders = std::iter::repeat_n("?", models.len())
            .collect::<Vec<_>>()
            .join(",");
        let mut sql = format!(
            "SELECT COALESCE(SUM(CAST(ROUND(COALESCE(cost,0.0)*1000000) AS INTEGER)),0),COALESCE(SUM(COALESCE(promptTokens,0)+COALESCE(completionTokens,0)),0) FROM usageHistory WHERE (clientKey=? OR apiKey=? OR apiKey=?) AND model IN ({placeholders})"
        );
        if !since.is_empty() {
            sql.push_str(" AND timestamp>=?");
        }
        let mut values = vec![
            rusqlite::types::Value::Text(masked.clone()),
            rusqlite::types::Value::Text(raw_key.into()),
            rusqlite::types::Value::Text(masked),
        ];
        values.extend(models.iter().cloned().map(rusqlite::types::Value::Text));
        if !since.is_empty() {
            values.push(rusqlite::types::Value::Text(since.into()));
        }
        self.db().with(|conn| {
            conn.query_row(&sql, rusqlite::params_from_iter(values), |row| {
                Ok(Spend {
                    micros: row.get(0)?,
                    tokens: row.get(1)?,
                })
            })
            .db()
        })
    }
}

fn mask_api_key(key: &str) -> String {
    let trimmed = key.trim();
    let count = trimmed.chars().count();
    if count <= 8 {
        return "***".into();
    }
    let prefix = trimmed.chars().take(8).collect::<String>();
    let suffix = trimmed.chars().skip(count - 4).collect::<String>();
    format!("{prefix}***{suffix}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repo::fixtures;

    #[test]
    fn key_spend_rounds_micro_cost_and_obeys_floor_and_attribution() {
        let (_file, repo) = fixtures::repo().expect("fixture DB");
        let raw = "sk-budget-spend-abcdefghij";
        let masked = mask_api_key(raw);
        repo.db().with(|conn| {
            for (ts,key,cost,tokens) in [("2026-01-01T00:00:00Z",masked.as_str(),0.0000005,12), ("2026-01-02T00:00:00Z",raw,1.25,13), ("2026-01-02T00:00:00Z","different",100.0,1000)] {
                conn.execute("INSERT INTO usageHistory(timestamp,apiKey,clientKey,cost,promptTokens,completionTokens) VALUES(?,?,?,?,?,0)", params![ts,key,key,cost,tokens]).db()?;
            }
            Ok(())
        }).expect("seed ledger");
        assert_eq!(
            repo.spend_for_key_since(raw, "").expect("all time"),
            Spend {
                micros: 1_250_001,
                tokens: 25
            }
        );
        assert_eq!(
            repo.spend_for_key_since(raw, "2026-01-02").expect("window"),
            Spend {
                micros: 1_250_000,
                tokens: 13
            }
        );
    }
}
