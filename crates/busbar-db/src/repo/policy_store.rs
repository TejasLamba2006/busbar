//! Adapters that let `busbar-policy`, which cannot depend on this crate, read its
//! tables: the guardrail policy store and the semantic-cache backend.

use super::Repo;
use crate::{Db, Error, SqlExt};
use busbar_policy::guardrails::{PolicyRow, PolicyStore, PolicyStoreError, ScopeKey};
use busbar_policy::semanticcache::{CacheBackend, StoredRow};
use rusqlite::params;
use std::collections::HashMap;
use std::sync::Arc;

/// `guardrail_policies` as the resolver's policy store. Reads only the default
/// tenant's enabled rows, in id order.
#[derive(Clone)]
pub struct GuardrailPolicyStore(pub Arc<Repo>);

fn store_err(e: Error) -> PolicyStoreError {
    PolicyStoreError(format!("guardrails: {e}"))
}

impl PolicyStore for GuardrailPolicyStore {
    fn list_guardrail_policies(
        &self,
        scope: &str,
        scope_id: &str,
    ) -> Result<Vec<PolicyRow>, PolicyStoreError> {
        self.0.db().note_read(crate::ReadKind::GuardrailPolicies);
        self.0
            .db()
            .with(|c| {
                let mut stmt = c
                    .prepare(
                        "SELECT config FROM guardrail_policies \
                         WHERE tenant_id = 'default' AND scope = ? AND scope_id = ? AND enabled = ? \
                         ORDER BY id",
                    )
                    .db()?;
                let rows = stmt
                    .query_map(params![scope, scope_id, true], |r| {
                        Ok(PolicyRow { config: r.get(0)? })
                    })
                    .db()?;
                rows.collect::<rusqlite::Result<Vec<_>>>().db()
            })
            .map_err(store_err)
    }

    /// Every enabled policy in one statement, grouped by the scope the resolver walks.
    fn list_all_guardrail_policies(
        &self,
    ) -> Option<Result<HashMap<ScopeKey, Vec<PolicyRow>>, PolicyStoreError>> {
        self.0.db().note_read(crate::ReadKind::GuardrailPolicies);
        Some(
            self.0
                .db()
                .with(|c| {
                    let mut stmt = c
                        .prepare(
                            "SELECT scope, scope_id, config FROM guardrail_policies \
                             WHERE tenant_id = 'default' AND enabled = ? ORDER BY id",
                        )
                        .db()?;
                    let rows = stmt
                        .query_map(params![true], |r| {
                            Ok((
                                (r.get::<_, String>(0)?, r.get::<_, String>(1)?),
                                PolicyRow { config: r.get(2)? },
                            ))
                        })
                        .db()?;
                    let mut out: HashMap<ScopeKey, Vec<PolicyRow>> = HashMap::new();
                    for row in rows {
                        let (key, policy) = row.db()?;
                        out.entry(key).or_default().push(policy);
                    }
                    Ok(out)
                })
                .map_err(store_err),
        )
    }
}

/// `semanticCacheEntries` as the persistent semantic-cache backend.
#[derive(Clone)]
pub struct SemanticCacheBackend(pub Db);

fn msg(e: Error) -> String {
    e.to_string()
}

impl CacheBackend for SemanticCacheBackend {
    fn load(&self, cutoff: Option<&str>) -> Result<Vec<StoredRow>, String> {
        self.0
            .with(|c| {
                let mut sql = String::from(
                    "SELECT key, model, responseBody, contentType, storedAt, hitCount, tokensSaved \
                     FROM semanticCacheEntries",
                );
                if cutoff.is_some() {
                    sql.push_str(" WHERE storedAt >= ?");
                }
                let mut stmt = c.prepare(&sql).db()?;
                let map = |r: &rusqlite::Row<'_>| {
                    Ok(StoredRow {
                        key: r.get(0)?,
                        model: r.get(1)?,
                        response_body: r.get(2)?,
                        content_type: r.get::<_, Option<String>>(3)?.unwrap_or_default(),
                        stored_at: r.get(4)?,
                        hit_count: r.get(5)?,
                        tokens_saved: r.get(6)?,
                    })
                };
                // A row that cannot be read ends the load with an error: the caller
                // must not mistake a half-read table for a complete one.
                let rows = match cutoff {
                    Some(cut) => stmt
                        .query_map([cut], map)
                        .db()?
                        .collect::<rusqlite::Result<Vec<_>>>(),
                    None => stmt
                        .query_map([], map)
                        .db()?
                        .collect::<rusqlite::Result<Vec<_>>>(),
                };
                rows.db()
            })
            .map_err(msg)
    }

    fn upsert(&self, row: &StoredRow) -> Result<(), String> {
        self.0
            .with(|c| {
                c.execute(
                    "INSERT INTO semanticCacheEntries (key, model, responseBody, contentType, storedAt, hitCount, tokensSaved) \
                     VALUES (?, ?, ?, ?, ?, ?, ?) \
                     ON CONFLICT(key) DO UPDATE SET \
                       model = excluded.model, responseBody = excluded.responseBody, \
                       contentType = excluded.contentType, storedAt = excluded.storedAt, \
                       hitCount = excluded.hitCount, tokensSaved = excluded.tokensSaved",
                    params![row.key, row.model, row.response_body, row.content_type, row.stored_at, row.hit_count, row.tokens_saved],
                )
                .db()
                .map(|_| ())
            })
            .map_err(msg)
    }

    fn delete(&self, key: &str) -> Result<(), String> {
        self.exec(
            "DELETE FROM semanticCacheEntries WHERE key = ?",
            params![key],
        )
    }

    fn delete_all(&self) -> Result<(), String> {
        self.exec("DELETE FROM semanticCacheEntries", [])
    }

    fn delete_by_model(&self, model: &str) -> Result<(), String> {
        self.exec(
            "DELETE FROM semanticCacheEntries WHERE model = ?",
            params![model],
        )
    }

    fn delete_by_model_and_prefix(
        &self,
        model: &str,
        like_pattern: Option<&str>,
    ) -> Result<(), String> {
        match (model.is_empty(), like_pattern) {
            (false, Some(p)) => self.exec(
                "DELETE FROM semanticCacheEntries WHERE lower(model) = lower(?) AND key LIKE ? ESCAPE '\\'",
                params![model, p],
            ),
            (false, None) => self.exec(
                "DELETE FROM semanticCacheEntries WHERE lower(model) = lower(?)",
                params![model],
            ),
            (true, Some(p)) => self.exec(
                "DELETE FROM semanticCacheEntries WHERE key LIKE ? ESCAPE '\\'",
                params![p],
            ),
            (true, None) => self.exec("DELETE FROM semanticCacheEntries", []),
        }
    }

    fn delete_older_than(&self, cutoff: &str) -> Result<(), String> {
        self.exec(
            "DELETE FROM semanticCacheEntries WHERE storedAt < ?",
            params![cutoff],
        )
    }

    fn add_hit(&self, key: &str, tokens_saved: i64) -> Result<(), String> {
        self.exec(
            "UPDATE semanticCacheEntries SET hitCount = hitCount + 1, tokensSaved = tokensSaved + ? WHERE key = ?",
            params![tokens_saved, key],
        )
    }

    fn count(&self) -> Result<i64, String> {
        self.0
            .with(|c| {
                c.query_row("SELECT COUNT(*) FROM semanticCacheEntries", [], |r| {
                    r.get(0)
                })
                .db()
            })
            .map_err(msg)
    }
}

impl SemanticCacheBackend {
    fn exec(&self, sql: &str, p: impl rusqlite::Params) -> Result<(), String> {
        self.0
            .with(|c| c.execute(sql, p).db().map(|_| ()))
            .map_err(msg)
    }
}
