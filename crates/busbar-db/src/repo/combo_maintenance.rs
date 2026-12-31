use rusqlite::{OptionalExtension, params};
use serde_json::Value;

use super::{Repo, now_utc};
use crate::{Result, SqlExt};

impl Repo {
    pub fn prune_combo_models(&self, should_drop: impl Fn(&str) -> bool) -> Result<usize> {
        self.db().with(|conn| {
            let tx = conn.unchecked_transaction().db()?;
            let mut stmt = tx.prepare("SELECT id,models FROM combos").db()?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .db()?;
            let mut updates = Vec::new();
            for row in rows {
                let (id, raw) = row.db()?;
                let Ok(Value::Array(items)) = serde_json::from_str::<Value>(&raw) else {
                    continue;
                };
                let kept = items
                    .iter()
                    .filter(|item| {
                        let model = item
                            .as_str()
                            .or_else(|| item.get("model").and_then(Value::as_str))
                            .unwrap_or("");
                        model.is_empty() || !should_drop(model)
                    })
                    .cloned()
                    .collect::<Vec<_>>();
                if kept.len() != items.len() {
                    updates.push((id, serde_json::to_string(&kept)?));
                }
            }
            drop(stmt);
            let now = now_utc();
            for (id, models) in &updates {
                tx.execute(
                    "UPDATE combos SET models=?,updatedAt=? WHERE id=?",
                    params![models, now, id],
                )
                .db()?;
            }
            tx.commit().db()?;
            Ok(updates.len())
        })
    }

    /// Whether each provider has an active connection among the operator's own.
    pub fn provider_active_status(&self) -> Result<std::collections::HashMap<String, bool>> {
        self.provider_active_status_in_scope(None)
    }

    /// [`Self::provider_active_status`] among the connections the key `client` may use (see
    /// [`super::ProviderConnection::in_scope`]).
    pub fn provider_active_status_in_scope(
        &self,
        client: Option<&super::ClientScope>,
    ) -> Result<std::collections::HashMap<String, bool>> {
        self.db().with(|conn| {
            let mut out = std::collections::HashMap::new();
            // Rows that name no owner are the operator's: one aggregate, no row parsed.
            if client.is_none_or(|client| client.uses_operators) {
                let mut stmt = conn.prepare("SELECT provider,MAX(CASE WHEN isActive>0 THEN 1 ELSE 0 END) FROM providerConnections WHERE provider<>'' AND data NOT LIKE '%ownerKeyId%' GROUP BY provider").db()?;
                let rows = stmt.query_map([], |row| Ok((row.get::<_,String>(0)?,row.get::<_,i64>(1)?))).db()?;
                for row in rows {
                    let (provider, active) = row.db()?;
                    let seen = out.entry(super::canonical_provider(&provider).to_owned()).or_insert(false);
                    *seen |= active > 0;
                }
            }
            let mut stmt = conn.prepare("SELECT provider,CAST(isActive AS INTEGER),data FROM providerConnections WHERE data LIKE '%ownerKeyId%'").db()?;
            let rows = stmt.query_map([], |row| Ok((row.get::<_,String>(0)?,row.get::<_,i64>(1)?,row.get::<_,String>(2)?))).db()?;
            for row in rows {
                let (provider, active, data) = row.db()?;
                if provider.is_empty() || !super::connections::row_in_scope(&provider, active > 0, &data, client) { continue; }
                let seen = out.entry(super::canonical_provider(&provider).to_owned()).or_insert(false);
                *seen |= client.is_some() || active > 0;
            }
            Ok(out)
        })
    }

    pub fn delete_provider_connection_with_count(&self, id: &str) -> Result<(String, usize)> {
        self.db().with(|conn| {
            let tx = conn.unchecked_transaction().db()?;
            let provider: Option<String> = tx
                .query_row(
                    "SELECT provider FROM providerConnections WHERE id=?",
                    [id],
                    |row| row.get(0),
                )
                .optional()
                .db()?;
            let Some(provider) = provider else {
                tx.commit().db()?;
                return Ok((String::new(), 0));
            };
            tx.execute("DELETE FROM providerConnections WHERE id=?", [id])
                .db()?;
            let remaining = tx
                .query_row(
                    "SELECT COUNT(*) FROM providerConnections WHERE provider IN (?,?)",
                    super::stored_provider_ids(&provider),
                    |row| row.get::<_, i64>(0),
                )
                .db()? as usize;
            tx.commit().db()?;
            Ok((super::canonical_provider(provider.trim()).to_owned(), remaining))
        })
    }
}
