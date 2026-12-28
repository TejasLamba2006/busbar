use super::{ApiKey, Repo, apikeys::read_key};
use crate::Result;
use rusqlite::OptionalExtension;

const LEGACY_KEY_COLUMNS: &[&str] = &[
    "id",
    "key",
    "name",
    "machineId",
    "isActive",
    "createdAt",
    "rateLimitRPM",
    "rateLimitTPM",
    "rateLimitConcurrency",
    "tokenQuota",
    "queueTimeoutMs",
    "contextLimit",
    "keyHash",
    "lookupHash",
    "keyDisplay",
    "expiresAt",
    "lastUsedAt",
    "usedCount",
    "metadata",
    "planId",
];

fn is_missing_column(error: &rusqlite::Error) -> bool {
    matches!(error, rusqlite::Error::SqliteFailure(_, Some(message)) if message.contains("no such column"))
}

fn read_row(
    conn: &rusqlite::Connection,
    sql: &str,
    value: Option<&str>,
) -> rusqlite::Result<Option<Vec<ApiKey>>> {
    let mut statement = conn.prepare(sql)?;
    let columns = statement
        .column_names()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let read = |row: &rusqlite::Row<'_>| read_key(row, &columns);
    match value {
        Some(value) => statement
            .query_row([value], read)
            .optional()
            .map(|row| row.map(|row| vec![row])),
        None => {
            let rows = statement.query_map([], read)?;
            rows.collect::<rusqlite::Result<Vec<_>>>().map(Some)
        }
    }
}

fn read_key_with_legacy_fallback(
    conn: &rusqlite::Connection,
    sql: &str,
    legacy_sql: &str,
    value: &str,
) -> Result<Option<ApiKey>> {
    match read_row(conn, sql, Some(value)) {
        Ok(rows) => Ok(rows.and_then(|mut rows| rows.pop())),
        Err(error) if is_missing_column(&error) => read_row(conn, legacy_sql, Some(value))
            .map(|rows| rows.and_then(|mut rows| rows.pop()))
            .map_err(|error| crate::Error::Db(error.to_string())),
        Err(error) => Err(crate::Error::Db(error.to_string())),
    }
}

impl Repo {
    pub(super) fn get_api_key_by_id_compatible(&self, id: &str) -> Result<Option<ApiKey>> {
        self.db().with(|conn| {
            read_key_with_legacy_fallback(
                conn,
                "SELECT * FROM apiKeys WHERE id=? LIMIT 1",
                "SELECT id,key,name,machineId,isActive,createdAt,rateLimitRPM,rateLimitTPM,rateLimitConcurrency,tokenQuota,queueTimeoutMs,contextLimit,keyHash,lookupHash,keyDisplay,expiresAt,lastUsedAt,usedCount,metadata,planId FROM apiKeys WHERE id=? LIMIT 1",
                id,
            )
        })
    }

    pub(super) fn get_api_key_by_key_compatible(&self, key: &str) -> Result<Option<ApiKey>> {
        self.db().with(|conn| {
            read_key_with_legacy_fallback(
                conn,
                "SELECT * FROM apiKeys WHERE key=? LIMIT 1",
                "SELECT id,key,name,machineId,isActive,createdAt,rateLimitRPM,rateLimitTPM,rateLimitConcurrency,tokenQuota,queueTimeoutMs,contextLimit,keyHash,lookupHash,keyDisplay,expiresAt,lastUsedAt,usedCount,metadata,planId FROM apiKeys WHERE key=? LIMIT 1",
                key,
            )
        })
    }

    pub(super) fn get_api_keys_compatible(&self) -> Result<Vec<ApiKey>> {
        self.db().with(|conn| {
            match read_row(conn, "SELECT * FROM apiKeys ORDER BY createdAt DESC", None) {
                Ok(Some(rows)) => Ok(rows),
                Ok(None) => Ok(Vec::new()),
                Err(error) if is_missing_column(&error) => read_row(
                    conn,
                    &format!(
                        "SELECT {} FROM apiKeys ORDER BY createdAt DESC",
                        LEGACY_KEY_COLUMNS.join(",")
                    ),
                    None,
                )
                .map(|rows| rows.unwrap_or_default())
                .map_err(|error| crate::Error::Db(error.to_string())),
                Err(error) => Err(crate::Error::Db(error.to_string())),
            }
        })
    }
}
