use super::{Repo, key_ledger::KeyRows};
use crate::{Result, SqlExt};
use busbar_policy::budget::Spend;
use rusqlite::{params, types::Value};

impl Repo {
    pub fn spend_for_key_since(&self, raw_key: &str, since: &str) -> Result<Spend> {
        self.key_spend(raw_key, "", Vec::new(), since)
    }

    /// What `raw_key` used at no cost since `since`, per provider and model: provider, model,
    /// requests, tokens. The caller knows which of them are free and which have no price.
    pub fn free_usage_for_key_since(&self, raw_key: &str, since: &str) -> Result<Vec<(String, String, i64, i64)>> {
        if raw_key.is_empty() {
            return Ok(Vec::new());
        }
        self.db().with(|conn| {
            let rows = KeyRows::of(conn, raw_key)?;
            let sql = format!(
                "SELECT COALESCE(provider,''),COALESCE(model,''),COUNT(*),SUM(COALESCE(promptTokens,0)+COALESCE(completionTokens,0)) AS used FROM usageHistory WHERE {} AND COALESCE(cost,0.0)<=0 AND +timestamp>=? GROUP BY 1,2 HAVING used>0 ORDER BY used DESC",
                rows.filter
            );
            let mut values = rows.params().to_vec();
            values.push(Value::Text(since.into()));
            let mut statement = conn.prepare(&sql).db()?;
            let found = statement
                .query_map(rusqlite::params_from_iter(values), |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
                })
                .db()?
                .collect::<rusqlite::Result<Vec<_>>>()
                .db()?;
            Ok(found)
        })
    }

    /// Spend over the rows of `raw_key` matching `terms`, whose `?`s bind `values` in order.
    fn key_spend(&self, raw_key: &str, terms: &str, values: Vec<Value>, since: &str) -> Result<Spend> {
        if raw_key.is_empty() {
            return Ok(Spend::default());
        }
        self.db().with(|conn| {
            let rows = KeyRows::of(conn, raw_key)?;
            let mut sql = format!(
                "SELECT COALESCE(SUM(CAST(ROUND(COALESCE(cost,0.0)*1000000) AS INTEGER)),0),COALESCE(SUM(COALESCE(promptTokens,0)+COALESCE(completionTokens,0)),0) FROM usageHistory WHERE {}{terms}",
                rows.filter
            );
            if !since.is_empty() {
                sql.push_str(" AND +timestamp>=?");
            }
            let mut all = rows.params().to_vec();
            all.extend(values);
            if !since.is_empty() {
                all.push(Value::Text(since.into()));
            }
            conn.query_row(&sql, rusqlite::params_from_iter(all), |row| {
                Ok(Spend {
                    micros: row.get(0)?,
                    tokens: row.get(1)?,
                })
            })
            .db()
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
        let tag = tag.trim().to_lowercase();
        if tag.is_empty() {
            return Ok(Spend::default());
        }
        self.key_spend(
            raw_key,
            " AND instr(','||COALESCE(tags,'')||',',','||?||',')>0",
            vec![Value::Text(tag)],
            since,
        )
    }

    pub fn spend_for_model_since(
        &self,
        raw_key: &str,
        models: &[String],
        since: &str,
    ) -> Result<Spend> {
        if models.is_empty() {
            return Ok(Spend::default());
        }
        let placeholders = std::iter::repeat_n("?", models.len())
            .collect::<Vec<_>>()
            .join(",");
        self.key_spend(
            raw_key,
            &format!(" AND +model IN ({placeholders})"),
            models.iter().cloned().map(Value::Text).collect(),
            since,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{repo::fixtures, usage::mask_api_key};

    // Two keys with one mask: id-carrying rows go to their key, an id-less masked row to neither.
    #[test]
    fn iso_keys_with_colliding_masks_keep_their_own_spend() {
        let (_file, repo) = fixtures::repo().expect("fixture DB");
        let (a, b) = ("sk-machine-aaaaaa-zzzz", "sk-machine-bbbbbb-zzzz");
        let masked = mask_api_key(a);
        assert_eq!(masked, mask_api_key(b));
        for (id, key) in [("a", a), ("b", b)] {
            repo.create_api_key(crate::repo::CreateApiKeyParams { id: id.into(), key: key.into(), name: None, machine_id: None, key_display: None, token_quota: 0, context_limit: 0 }).expect("key");
        }
        repo.db().with(|conn| {
            for (key_id, key, cost, tokens) in [("a", masked.as_str(), 1.0, 1), ("b", masked.as_str(), 100.0, 100), ("", masked.as_str(), 5.0, 5), ("", a, 0.25, 2)] {
                conn.execute("INSERT INTO usageHistory(timestamp,apiKeyId,apiKey,clientKey,provider,model,tags,cost,promptTokens,completionTokens) VALUES('2026-01-02T00:00:00Z',?,?,?,'openai','m','t',?,?,0)", params![key_id, key, key, cost, tokens]).db()?;
            }
            Ok(())
        }).expect("seed ledger");
        let own = Spend { micros: 1_250_000, tokens: 3 };
        assert_eq!(repo.spend_for_key_since(a, "").expect("spend"), own);
        assert_eq!(repo.spend_for_key_tag_since(a, "t", "2026-01-01").expect("tag"), own);
        assert_eq!(repo.spend_for_model_since(a, &["m".into()], "").expect("model"), own);
        assert_eq!(repo.get_api_key_usage_window(a, "").expect("window").total_tokens, 3);
        assert_eq!(repo.get_api_key_usage_windows(a, "2026", "2026", "2026").expect("windows")[3].total_tokens, 3);
        let (rows, _) = repo.get_api_key_sessions(a, &Default::default()).expect("sessions");
        assert_eq!(rows.iter().map(|row| row.requests).sum::<i64>(), 2);
        assert_eq!(repo.get_api_key_token_usage(a).expect("quota"), 3);
        assert_eq!(repo.get_api_key_token_usage_by_id("a").expect("quota by id"), 3);
        let keys = repo.get_api_keys().expect("keys");
        let usage = repo.get_api_key_token_usage_for_keys(&keys).expect("quota page");
        assert_eq!((usage["a"], usage["b"]), (3, 100));
    }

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
