use crate::SqlExt;
use crate::repo::Repo;
use busbar_core::Result;
use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct UsageByRunRow {
    pub timestamp: String,
    pub provider: String,
    pub model: String,
    pub tokens_input: i64,
    pub tokens_output: i64,
    pub tokens_cache_read: i64,
    pub tokens_cache_creation: i64,
    pub tokens_reasoning: i64,
    pub amount_usd: f64,
    pub request_id: String,
}

impl Repo {
    pub fn get_usage_by_run_tag(&self, run_tag: &str) -> Result<Vec<UsageByRunRow>> {
        if run_tag.is_empty() {
            return Ok(Vec::new());
        }
        self.db().with(|conn| {
            let mut statement = conn.prepare(
                "SELECT id,timestamp,COALESCE(provider,''),COALESCE(model,''),COALESCE(promptTokens,0),COALESCE(completionTokens,0),COALESCE(cost,0.0),COALESCE(tokens,'{}') FROM usageHistory WHERE sessionTag=? ORDER BY timestamp DESC,id DESC",
            ).db()?;
            let rows = statement.query_map(params![run_tag], |row| {
                let id: i64 = row.get(0)?;
                let raw: String = row.get(7)?;
                let tokens = serde_json::from_str::<Value>(&raw).unwrap_or(Value::Null);
                let token_value = |key: &str| tokens.get(key).and_then(|value| value.as_i64().or_else(|| value.as_f64().map(|n| n as i64))).unwrap_or_default();
                Ok(UsageByRunRow {
                    request_id: id.to_string(),
                    timestamp: row.get(1)?,
                    provider: row.get(2)?,
                    model: row.get(3)?,
                    tokens_input: row.get(4)?,
                    tokens_output: row.get(5)?,
                    amount_usd: row.get(6)?,
                    tokens_cache_read: ["cached_tokens", "cache_read_input_tokens", "prompt_eval_cached_count"].into_iter().map(token_value).find(|value| *value > 0).unwrap_or_default(),
                    tokens_cache_creation: token_value("cache_creation_input_tokens"),
                    tokens_reasoning: token_value("reasoning_tokens"),
                })
            }).db()?;
            rows.collect::<rusqlite::Result<Vec<_>>>().db()
        })
    }
}

#[cfg(test)]
mod tests {
    use crate::{Db, repo::Repo, schema};

    #[test]
    fn reads_exact_run_tag_newest_first_and_token_splits() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = Db::open(dir.path().join("usage.sqlite")).expect("db");
        schema::ensure_core_schema(&db).expect("schema");
        let repo = Repo::new(db.clone());
        let insert = |model: &str, tag: &str, tokens: &str| {
            repo.insert_usage_history(&super::super::UsageHistoryWrite {
                provider: "openai".into(),
                model: model.into(),
                prompt_tokens: 10,
                completion_tokens: 4,
                cost: 0.02,
                tokens: tokens.into(),
                session_tag: tag.into(),
                ..Default::default()
            })
            .expect("insert history");
        };
        insert(
            "older",
            "run-a",
            r#"{"cached_tokens":2,"cache_creation_input_tokens":3,"reasoning_tokens":4}"#,
        );
        insert("other", "run-b", "{}");
        insert("newer", "run-a", "{}");
        let rows = repo.get_usage_by_run_tag("run-a").expect("run rows");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].model, "newer");
        assert_eq!(rows[1].model, "older");
        assert_eq!(rows[1].tokens_cache_read, 2);
        assert_eq!(rows[1].tokens_cache_creation, 3);
        assert_eq!(rows[1].tokens_reasoning, 4);
        assert!(repo.get_usage_by_run_tag("").expect("empty tag").is_empty());
    }
}
