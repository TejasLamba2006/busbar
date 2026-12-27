use super::{ApiKey, Repo, key_ledger::{KeyRows, has_owner_column}};
use crate::{Result, SqlExt};
use rusqlite::{Connection, OptionalExtension, params_from_iter};

/// Token usage of one key since its quota reset, with what pruning carried over.
fn token_usage(conn: &Connection, rows: &KeyRows) -> Result<i64> {
    let mark = match conn
        .query_row("SELECT quotaResetId FROM apiKeys WHERE id=?", [&rows.id], |row| {
            row.get::<_, Option<i64>>(0)
        })
        .optional()
    {
        Ok(mark) => mark.flatten().unwrap_or_default(),
        Err(error) if error.to_string().contains("no such column") => 0,
        Err(error) => return Err(crate::Error::Db(error.to_string())),
    };
    let mut values = rows.params().to_vec();
    values.push(mark.into());
    conn.query_row(
        &format!("SELECT COALESCE((SELECT SUM(COALESCE(promptTokens,0)+COALESCE(completionTokens,0)) FROM usageHistory WHERE {} AND +id>?4),0) + COALESCE((SELECT tokens FROM usageLedgerCarryover WHERE keyId=?1),0)", rows.filter),
        params_from_iter(values),
        |row| row.get(0),
    )
    .db()
}

impl Repo {
    /// Read API key token usage by the key's plaintext, including legacy masked/raw forms.
    pub fn get_api_key_token_usage(&self, raw_key: &str) -> Result<i64> {
        if raw_key.is_empty() {
            return Ok(0);
        }
        self.db()
            .with(|conn| token_usage(conn, &KeyRows::of(conn, raw_key)?))
    }

    /// Read quota usage for an API key row, respecting its reset high-water mark.
    pub fn get_api_key_token_usage_by_id(&self, key_id: &str) -> Result<i64> {
        if key_id.is_empty() {
            return Ok(0);
        }
        let Some(key) = self.get_api_key_by_id(key_id)? else {
            return Ok(0);
        };
        self.db().with(|conn| {
            token_usage(conn, &KeyRows::for_id(conn, Some(key.id), &key.key)?)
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
            let own = if has_owner_column(conn)? {
                "(u.apiKeyId=k.keyId OR u.apiKey=k.rawKey OR u.apiKey=k.maskedKey OR u.clientKey=k.maskedKey) AND (u.apiKeyId=k.keyId OR COALESCE(u.apiKeyId,'')='')"
            } else {
                "(u.apiKey=k.rawKey OR u.apiKey=k.maskedKey OR u.clientKey=k.maskedKey)"
            };
            let sql = format!("WITH k(keyId,rawKey,maskedKey,mark) AS (VALUES {row_values}) SELECT k.keyId,(SELECT COALESCE(SUM(COALESCE(u.promptTokens,0)+COALESCE(u.completionTokens,0)),0) FROM usageHistory u WHERE {own} AND +u.id>k.mark)+COALESCE((SELECT tokens FROM usageLedgerCarryover WHERE keyId=k.keyId),0) FROM k");
            let mut values = Vec::<rusqlite::types::Value>::with_capacity(keys.len() * 4);
            for key in &keys {
                values.extend(KeyRows::for_id(conn, Some(key.id.clone()), &key.key)?.params());
                values.push(marks.get(&key.id).copied().unwrap_or_default().into());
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
