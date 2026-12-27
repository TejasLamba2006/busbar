//! Which `usageHistory` rows belong to one client key. A row names its key by `apiKeyId`; rows
//! older than that column carry only the key or its mask (12 characters of the secret), so a
//! mask counts only while no other key shares it.

use rusqlite::{Connection, OptionalExtension, params, types::Value};

use super::api_key_lookup_hash;
use crate::{Result, SqlExt, usage::mask_api_key};

/// `WHERE` term over `usageHistory`, binding [`KeyRows::params`] as `?1`-`?3`. The first group is
/// a flat `OR` so SQLite walks the three key indexes; further conditions need a unary `+` so the
/// planner does not trade them for a time or model index.
const OWN_ROWS: &str = "(apiKeyId=?1 OR apiKey=?2 OR apiKey=?3 OR clientKey=?3) AND (apiKeyId=?1 OR COALESCE(apiKeyId,'')='')";
/// [`OWN_ROWS`] for a ledger from before `apiKeyId`: the mask rule alone.
const OLD_OWN_ROWS: &str = "(apiKey=?2 OR apiKey=?3 OR clientKey=?3)";

/// A start adds `apiKeyId` or fails, but a ledger can be read without that step. The statement is
/// only prepared, and cached once it compiles. Any other failure is returned, not read as "old".
pub(crate) fn has_owner_column(conn: &Connection) -> Result<bool> {
    match conn.prepare_cached("SELECT apiKeyId FROM usageHistory LIMIT 0") {
        Ok(_) => Ok(true),
        Err(error) if error.to_string().contains("no such column") => Ok(false),
        Err(error) => Err(crate::Error::Db(error.to_string())),
    }
}

pub(crate) struct KeyRows {
    pub id: Option<String>,
    raw: String,
    mask: Option<String>,
    /// `WHERE` term selecting this key's rows, for this ledger's columns.
    pub filter: &'static str,
}

impl KeyRows {
    /// For the key the caller presented (or the stored key column).
    pub(super) fn of(conn: &Connection, presented: &str) -> Result<Self> {
        let id = conn
            .query_row(
                "SELECT id FROM apiKeys WHERE key=?1 UNION ALL SELECT id FROM apiKeys WHERE lookupHash=?2 LIMIT 1",
                params![presented, api_key_lookup_hash(presented)],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .db()?;
        Self::for_id(conn, id, presented)
    }

    pub(crate) fn for_id(conn: &Connection, id: Option<String>, raw: &str) -> Result<Self> {
        let mask = mask_api_key(raw);
        // `keyDisplay` is the mask of a key stored hashed; short keys all mask to `***`.
        let shared: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM apiKeys WHERE id IS NOT ?1 AND (keyDisplay=?2 OR CASE WHEN length(trim(key))>8 THEN substr(trim(key),1,8)||'***'||substr(trim(key),-4) ELSE '***' END=?2))",
                params![id, mask],
                |row| row.get(0),
            )
            .db()?;
        Ok(Self {
            id,
            raw: raw.to_owned(),
            mask: (!shared).then_some(mask),
            filter: if has_owner_column(conn)? { OWN_ROWS } else { OLD_OWN_ROWS },
        })
    }

    pub(super) fn params(&self) -> [Value; 3] {
        let text = |value: &Option<String>| value.clone().map_or(Value::Null, Value::Text);
        [text(&self.id), Value::Text(self.raw.clone()), text(&self.mask)]
    }

    /// [`KeyRows::filter`] for a row already read, by its `apiKeyId`, `clientKey` and `apiKey`.
    pub(crate) fn owns(&self, owner: &str, client: &str, api: &str) -> bool {
        if !owner.is_empty() {
            return self.id.as_deref() == Some(owner);
        }
        api == self.raw || self.mask.as_deref().is_some_and(|mask| client == mask || api == mask)
    }
}
