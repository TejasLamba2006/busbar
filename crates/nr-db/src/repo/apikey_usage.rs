use super::{ApiKey, Repo};
use crate::{Result, SqlExt};
use rusqlite::{OptionalExtension, params_from_iter};

fn mask_key(raw: &str) -> String {
    let chars = raw.chars().collect::<Vec<_>>();
    if chars.len() <= 8 {
        "***".into()
    } else {
        format!(
            "{}***{}",
            chars[..8].iter().collect::<String>(),
            chars[chars.len() - 4..].iter().collect::<String>()
        )
    }
}

impl Repo {
    /// Read API key token usage by the key's plaintext, including legacy masked/raw forms.
    pub fn get_api_key_token_usage(&self, raw_key: &str) -> Result<i64> {
        if raw_key.is_empty() {
            return Ok(0);
        }
        let masked = mask_key(raw_key);
        self.db().with(|conn| {
            let mark = match conn.query_row(
                "SELECT quotaResetId FROM apiKeys WHERE key=? LIMIT 1",
                [raw_key],
                |row| row.get::<_, Option<i64>>(0),
            ).optional() {
                Ok(mark) => mark.flatten().unwrap_or_default(),
                Err(error) if error.to_string().contains("no such column") => 0,
                Err(error) => return Err(crate::Error::Db(error.to_string())),
            };
            conn.query_row(
                "SELECT COALESCE((SELECT SUM(COALESCE(promptTokens,0)+COALESCE(completionTokens,0)) FROM usageHistory WHERE (clientKey=? OR apiKey=? OR apiKey=?) AND id>?),0) + COALESCE((SELECT tokens FROM usageLedgerCarryover WHERE keyId=(SELECT id FROM apiKeys WHERE key=? LIMIT 1)),0)",
                rusqlite::params![masked, raw_key, masked, mark, raw_key],
                |row| row.get(0),
            )
            .db()
        })
    }

    /// Read quota usage for an API key row, respecting its reset high-water mark.
    pub fn get_api_key_token_usage_by_id(&self, key_id: &str) -> Result<i64> {
        if key_id.is_empty() {
            return Ok(0);
        }
        let Some(key) = self.get_api_key_by_id(key_id)? else {
            return Ok(0);
        };
        let masked = mask_key(&key.key);
        self.db().with(|conn| {
            let mark = match conn.query_row(
                "SELECT quotaResetId FROM apiKeys WHERE id=?",
                [key_id],
                |row| row.get::<_, Option<i64>>(0),
            ) {
                Ok(mark) => mark.unwrap_or_default(),
                Err(error) if error.to_string().contains("no such column") => 0,
                Err(error) => return Err(crate::Error::Db(error.to_string())),
            };
            let query = "SELECT COALESCE((SELECT SUM(COALESCE(promptTokens,0)+COALESCE(completionTokens,0)) FROM usageHistory WHERE (clientKey=? OR apiKey=? OR apiKey=?) AND id>?),0) + COALESCE((SELECT tokens FROM usageLedgerCarryover WHERE keyId=?),0)";
            conn.query_row(query, rusqlite::params![masked, key.key, masked, mark, key_id], |row| row.get(0)).db()
        })
    }

    /// Return token usage for a page of keys, keyed by row ID.
    pub fn get_api_key_token_usage_for_keys(
        &self,
        keys: &[ApiKey],
    ) -> Result<std::collections::HashMap<String, i64>> {
        let mut usage = std::collections::HashMap::with_capacity(keys.len());
        let mut unique = std::collections::HashSet::with_capacity(keys.len());
        let keys = keys
            .iter()
            .filter(|key| {
                !key.id.is_empty() && !key.key.is_empty() && unique.insert(key.id.as_str())
            })
            .collect::<Vec<_>>();
        for key in &keys {
            usage.insert(key.id.clone(), 0);
        }
        if keys.is_empty() {
            return Ok(usage);
        }
        let marks = self.db().with(|conn| {
            let ids = std::iter::repeat_n("?", keys.len())
                .collect::<Vec<_>>()
                .join(",");
            let mut statement = conn
                .prepare(&format!(
                    "SELECT id,quotaResetId FROM apiKeys WHERE id IN ({ids})"
                ))
                .db()?;
            let rows = statement
                .query_map(
                    params_from_iter(keys.iter().map(|key| key.id.as_str())),
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, Option<i64>>(1)?.unwrap_or_default(),
                        ))
                    },
                )
                .db()?;
            rows.collect::<rusqlite::Result<std::collections::HashMap<_, _>>>()
                .db()
        });
        let marks = match marks {
            Ok(marks) => marks,
            Err(error) if matches!(&error, crate::Error::Db(message) if message.contains("no such column")) =>
            {
                for key in &keys {
                    usage.insert(key.id.clone(), self.get_api_key_token_usage(&key.key)?);
                }
                return Ok(usage);
            }
            Err(error) => return Err(error),
        };

        self.db().with(|conn| {
            let row_values = std::iter::repeat_n("(?,?,?,?)", keys.len()).collect::<Vec<_>>().join(",");
            let sql = format!("WITH k(keyId,rawKey,maskedKey,mark) AS (VALUES {row_values}) SELECT k.keyId,(SELECT COALESCE(SUM(COALESCE(u.promptTokens,0)+COALESCE(u.completionTokens,0)),0) FROM usageHistory u WHERE (u.clientKey=k.maskedKey OR u.apiKey=k.rawKey OR u.apiKey=k.maskedKey) AND u.id>k.mark)+COALESCE((SELECT tokens FROM usageLedgerCarryover WHERE keyId=k.keyId),0) FROM k");
            let mut values = Vec::<rusqlite::types::Value>::with_capacity(keys.len() * 4);
            for key in &keys {
                values.extend([
                    key.id.clone().into(), key.key.clone().into(), mask_key(&key.key).into(),
                    marks.get(&key.id).copied().unwrap_or_default().into(),
                ]);
            }
            let mut statement = conn.prepare(&sql).db()?;
            let rows = statement.query_map(params_from_iter(values), |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))).db()?;
            for row in rows {
                let (id, tokens) = row.db()?;
                usage.insert(id, tokens);
            }
            Ok(())
        })?;
        Ok(usage)
    }
}
