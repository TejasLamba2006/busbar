use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{ClientScope, Obj, Repo, data_map, now_utc};
use crate::{CachedSql, Result, SqlExt};

/// Provider credential and routing state. Unknown JSON columns round-trip unchanged.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderConnection {
    pub id: String,
    pub provider: String,
    pub auth_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<i64>,
    #[serde(default)]
    pub is_active: i64,
    #[serde(default)]
    pub data: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consecutive_use_count: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expiry_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alert_days: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_checked: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    #[serde(flatten)]
    pub extra: Obj,
}

fn canonical_of(stored: String) -> String {
    match super::canonical_provider(&stored) {
        ours if ours == stored => stored,
        ours => ours.to_owned(),
    }
}

/// The `email` column Busbar reads an account's address from, taken from the payload; `None` keeps the column.
fn email_column(data: &Obj) -> Option<String> {
    data.get("email")
        .and_then(Value::as_str)
        .filter(|email| !email.is_empty())
        .map(str::to_owned)
}

/// A flag a stored connection spells as a bool, a number or "true"/"false"/"1"/"0" (Go `parseMediaBool`).
fn media_flag(value: &Value) -> Option<bool> {
    match value {
        Value::Bool(flag) => Some(*flag),
        Value::Number(number) => number.as_f64().map(|number| number != 0.0),
        Value::String(text) => match text.trim().to_lowercase().as_str() {
            "false" | "0" => Some(false),
            "true" | "1" => Some(true),
            _ => None,
        },
        _ => None,
    }
}

/// Go `IsConnectionMediaActive`: media routing is allowed unless `mediaEnabled` or `isMediaActive`
/// is explicitly false, or `disabledKinds` names `media` or the requested kind, at the top level
/// or inside `providerSpecificData`.
pub fn is_connection_media_active(data: &str, kind: Option<&str>) -> bool {
    let kind = kind.map(str::trim).unwrap_or_default();
    let disabled = |scope: &Obj| {
        ["mediaEnabled", "isMediaActive"]
            .iter()
            .any(|key| scope.get(*key).and_then(media_flag) == Some(false))
            || scope
                .get("disabledKinds")
                .and_then(Value::as_array)
                .is_some_and(|kinds| {
                    kinds
                        .iter()
                        .filter_map(Value::as_str)
                        .any(|name| name == "media" || (!kind.is_empty() && name == kind))
                })
    };
    let data = data_map(data);
    !disabled(&data)
        && !data
            .get("providerSpecificData")
            .and_then(Value::as_object)
            .is_some_and(disabled)
}

impl ProviderConnection {
    /// Whether the connection may serve a request made under `client` (`None`: an operator's
    /// key). A client uses the connections it owns (`providerSpecificData.ownerKeyId`) unless it
    /// switched them off (`clientActive`), and the operator's active ones as [`ClientScope`]
    /// says. The row's `isActive` is the operator's switch: a client's connection serves the
    /// operator's keys only while it is on, which is how the operator tries it out.
    pub fn in_scope(&self, client: Option<&ClientScope>) -> bool {
        row_in_scope(&self.provider, self.is_active == 1, &self.data, client)
    }
}

pub(super) fn row_in_scope(provider: &str, active: bool, raw: &str, client: Option<&ClientScope>) -> bool {
    let operators = || {
        client.is_none_or(|client| client.uses_operators && active && !client.owns(provider))
    };
    // Most rows name no owner and are judged without being parsed.
    if !raw.contains("ownerKeyId") {
        return operators();
    }
    let data = data_map(raw);
    let psd = data.get("providerSpecificData");
    let owner = match psd.and_then(|psd| psd.get("ownerKeyId")) {
        None | Some(Value::Null | Value::Bool(false)) => None,
        Some(Value::String(owner)) if owner.is_empty() => None,
        Some(Value::String(owner)) => Some(owner.clone()),
        Some(other) => Some(other.to_string()),
    };
    match (client, owner) {
        (_, None) => operators(),
        (None, Some(_)) => active,
        (Some(client), Some(owner)) => {
            owner == client.key_id
                && psd.and_then(|psd| psd.get("clientActive")) != Some(&Value::Bool(false))
        }
    }
}

fn hydrate_connection(
    conn: &rusqlite::Connection,
    repo: &Repo,
    connection: &mut ProviderConnection,
) -> Result<()> {
    let pairs = super::vault::sealed_pairs_for(conn, &connection.id);
    let mut data = data_map(&connection.data);
    repo.open_connection_data(&connection.id, &mut data, &pairs);
    connection.data = serde_json::to_string(&data)?;
    Ok(())
}

impl Repo {
    /// Read provider connections in upstream priority order; NULL priorities sort last.
    pub fn get_provider_connections(
        &self,
        provider: &str,
        active_only: bool,
    ) -> Result<Vec<ProviderConnection>> {
        self.db().note_read(crate::ReadKind::ProviderConnections);
        self.db().with(|c| {
            let mut sql = String::from("SELECT id, provider, authType, name, email, priority, isActive, data, lastUsedAt, consecutiveUseCount, expiresAt, expiryType, alertDays, lastChecked, note, createdAt, updatedAt FROM providerConnections");
            let mut clauses = Vec::new();
            if !provider.is_empty() { clauses.push("provider IN (?, ?)"); }
            if active_only { clauses.push("isActive = 1"); }
            if !clauses.is_empty() { sql.push_str(" WHERE "); sql.push_str(&clauses.join(" AND ")); }
            sql.push_str(" ORDER BY CASE WHEN priority IS NULL THEN 999999 ELSE priority END ASC, updatedAt DESC");
            let mut stmt = c.prepare_cached(&sql).db()?;
            let map_row = |row: &rusqlite::Row<'_>| -> rusqlite::Result<ProviderConnection> {
                let raw: String = row.get(7)?;
                Ok(ProviderConnection {
                    id: row.get(0)?, provider: canonical_of(row.get::<_, String>(1)?), auth_type: row.get(2)?, name: row.get(3)?, email: row.get(4)?,
                    priority: row.get(5)?, is_active: row.get(6)?, data: raw,
                    last_used_at: row.get(8)?, consecutive_use_count: row.get(9)?, expires_at: row.get(10)?, expiry_type: row.get(11)?, alert_days: row.get(12)?, last_checked: row.get::<_, Option<String>>(13)?.filter(|s| !s.is_empty()), note: row.get(14)?, created_at: row.get(15)?, updated_at: row.get(16)?, extra: Obj::new(),
                })
            };
            let [ours, busbar] = super::stored_provider_ids(provider);
            let rows = if !provider.is_empty() { stmt.query_map(params![ours, busbar], map_row) }
                else { stmt.query_map([], map_row) }.db()?;
            let mut connections = rows.collect::<rusqlite::Result<Vec<_>>>().db()?;
            if self.sealing_vault().is_some() {
                for connection in &mut connections {
                    hydrate_connection(c, self, connection)?;
                }
            }
            Ok(connections)
        })
    }

    /// [`Self::get_provider_connections`] for the connections a request made with `client` may
    /// use (see [`ProviderConnection::in_scope`]). `active_only` is the operator's switch and
    /// applies to no client.
    pub fn get_provider_connections_in_scope(
        &self,
        provider: &str,
        active_only: bool,
        client: Option<&ClientScope>,
    ) -> Result<Vec<ProviderConnection>> {
        Ok(self
            .get_provider_connections(provider, active_only && client.is_none())?
            .into_iter()
            .filter(|connection| connection.in_scope(client))
            .collect())
    }

    /// The connections a request made with `key` is confined to, read once per request so that
    /// the model check and the account selection judge the same state. Every key is asked: any
    /// key may have added accounts of its own.
    pub fn client_scope(&self, key: &super::ApiKey) -> Option<ClientScope> {
        let own = self.db().with(|conn| {
            let mut statement = conn
                .prepare_cached("SELECT provider,data FROM providerConnections WHERE data LIKE '%ownerKeyId%' AND instr(data, ?1) > 0")
                .db()?;
            let rows = statement
                .query_map([&key.id], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))
                .db()?;
            let me = ClientScope {
                key_id: key.id.clone(),
                own_providers: Default::default(),
                uses_operators: false,
                listed_providers: None,
            };
            let mut own = std::collections::HashSet::new();
            for row in rows {
                let (provider, data) = row.db()?;
                if row_in_scope(&provider, false, &data, Some(&me)) {
                    own.insert(super::canonical_provider(&provider).to_owned());
                }
            }
            Ok(own)
        });
        // Unreadable: the key keeps its own connections and gains no model beyond its list.
        key.client_scope(own.unwrap_or_default())
    }

    /// Find one provider connection by ID.
    pub fn get_provider_connection_by_id(&self, id: &str) -> Result<Option<ProviderConnection>> {
        self.db().with(|c| {
            let mut connection = c.query_row_cached("SELECT id, provider, authType, name, email, priority, isActive, data, lastUsedAt, consecutiveUseCount, expiresAt, expiryType, alertDays, lastChecked, note, createdAt, updatedAt FROM providerConnections WHERE id = ? LIMIT 1", [id], |r| {
                let raw: String = r.get(7)?;
                Ok(ProviderConnection { id:r.get(0)?, provider:canonical_of(r.get::<_, String>(1)?), auth_type:r.get(2)?, name:r.get(3)?, email:r.get(4)?, priority:r.get(5)?, is_active:r.get(6)?, data:raw, last_used_at:r.get(8)?, consecutive_use_count:r.get(9)?, expires_at:r.get(10)?, expiry_type:r.get(11)?, alert_days:r.get(12)?, last_checked:r.get::<_, Option<String>>(13)?.filter(|s| !s.is_empty()), note:r.get(14)?, created_at:r.get(15)?, updated_at:r.get(16)?, extra:Obj::new() })
            }).optional().db()?;
            if let Some(connection) = &mut connection
                && self.sealing_vault().is_some()
            {
                hydrate_connection(c, self, connection)?;
            }
            Ok(connection)
        })
    }

    /// Find a named connection for provider and auth type; empty names never conflict.
    pub fn get_provider_connection_by_name(
        &self,
        provider: &str,
        auth_type: &str,
        name: &str,
    ) -> Result<Option<ProviderConnection>> {
        if name.is_empty() {
            return Ok(None);
        }
        self.db().with(|c| {
            let mut connection = c.query_row("SELECT id, provider, authType, name, email, priority, isActive, data, lastUsedAt, consecutiveUseCount, expiresAt, expiryType, alertDays, lastChecked, note, createdAt, updatedAt FROM providerConnections WHERE provider IN (?, ?) AND authType = ? AND name = ? ORDER BY rowid ASC LIMIT 1", params![super::stored_provider_ids(provider)[0], super::stored_provider_ids(provider)[1], auth_type, name], |r| {
                let raw: String = r.get(7)?;
                Ok(ProviderConnection { id:r.get(0)?, provider:canonical_of(r.get::<_, String>(1)?), auth_type:r.get(2)?, name:r.get(3)?, email:r.get(4)?, priority:r.get(5)?, is_active:r.get(6)?, data:raw, last_used_at:r.get(8)?, consecutive_use_count:r.get(9)?, expires_at:r.get(10)?, expiry_type:r.get(11)?, alert_days:r.get(12)?, last_checked:r.get::<_, Option<String>>(13)?.filter(|s| !s.is_empty()), note:r.get(14)?, created_at:r.get(15)?, updated_at:r.get(16)?, extra:Obj::new() })
            }).optional().db()?;
            if let Some(connection) = &mut connection
                && self.sealing_vault().is_some()
            {
                hydrate_connection(c, self, connection)?;
            }
            Ok(connection)
        })
    }

    /// Insert full connection payload, assigning next priority when omitted.
    pub fn create_provider_connection(
        &self,
        id: &str,
        provider: &str,
        auth_type: &str,
        name: &str,
        priority: Option<i64>,
        data: &Obj,
    ) -> Result<()> {
        let data_json = serde_json::to_string(data)?;
        let now = now_utc();
        self.db().with(|conn| {
            let tx = conn.unchecked_transaction().db()?;
            let priority = match priority { Some(priority) => priority, None => tx.query_row("SELECT COALESCE(MAX(priority), 0) + 1 FROM providerConnections WHERE provider IN (?, ?)", params![super::stored_provider_ids(provider)[0], super::stored_provider_ids(provider)[1]], |row| row.get::<_, i64>(0)).db()? };
            tx.execute("INSERT INTO providerConnections (id, provider, authType, name, email, priority, isActive, data, createdAt, updatedAt) VALUES (?, ?, ?, ?, ?, ?, 1, ?, ?, ?)", params![id, provider, auth_type, name, email_column(data), priority, data_json, now, now]).db()?;
            let stored = self.seal_on_write(&tx, id, &data_json)?;
            if stored != data_json {
                tx.execute("UPDATE providerConnections SET data=? WHERE id=?", params![stored, id]).db()?;
            }
            tx.commit().db()?;
            Ok(())
        })
    }

    /// Replace connection name and payload without moving its rotation position.
    pub fn replace_provider_connection_payload(
        &self,
        id: &str,
        name: &str,
        data: &str,
    ) -> Result<()> {
        self.db().with(|conn| {
            let tx = conn.unchecked_transaction().db()?;
            let prepared = self.prepare_seal_in(&tx, id, data)?;
            let n = tx.execute(
                "UPDATE providerConnections SET name=?,data=?,secretWrappedDEK=?,secretCiphertext=?,tokenWrappedDEK=?,tokenCiphertext=?,refreshWrappedDEK=?,refreshCiphertext=?,email=COALESCE(?,email),updatedAt=? WHERE id=?",
                params![name, prepared.data, prepared.sealed[0], prepared.sealed[1], prepared.sealed[2], prepared.sealed[3], prepared.sealed[4], prepared.sealed[5], email_column(&data_map(data)), now_utc(), id],
            ).db()?;
            if n == 0 { return Err(crate::Error::NotFound(format!("replace provider connection {id}: no such connection"))); }
            tx.commit().db()?;
            Ok(())
        })
    }

    /// Merge refreshed OAuth fields only when account identity and stored snapshot still match.
    pub fn merge_reconnect_oauth_data(
        &self,
        id: &str,
        provider: &str,
        auth_type: &str,
        identity: &str,
        fields: &Obj,
    ) -> Result<()> {
        self.db().with(|conn| {
            let normalized_identity = identity.trim().to_lowercase();
            let tx = conn.unchecked_transaction().db()?;
            let (raw, snapshot_pairs): (String, super::vault::SealedPairs) = tx.query_row(
                "SELECT data,secretWrappedDEK,secretCiphertext,tokenWrappedDEK,tokenCiphertext,refreshWrappedDEK,refreshCiphertext FROM providerConnections WHERE id=?",
                [id],
                |row| Ok((row.get(0)?, [row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?])),
            ).optional().db()?.ok_or_else(|| crate::Error::NotFound(format!("connection {id} no longer exists")))?;
            let mut data = data_map(&raw);
            for key in ["email", "accessToken", "apiKey", "idToken", "expiresAt", "refreshToken"] {
                if let Some(value) = fields.get(key).filter(|value| !value.is_null()) {
                    data.insert(key.into(), value.clone());
                }
            }
            let prepared = self.prepare_seal_in(&tx, id, &serde_json::to_string(&data)?)?;
            let n = tx.execute(
                "UPDATE providerConnections SET data=?,secretWrappedDEK=?,secretCiphertext=?,tokenWrappedDEK=?,tokenCiphertext=?,refreshWrappedDEK=?,refreshCiphertext=?,email=COALESCE(?,email),updatedAt=? WHERE id=? AND data=? AND lower(trim(json_extract(data,'$.email')))=lower(trim(?)) AND provider=? AND authType=? AND COALESCE(secretWrappedDEK,'')=? AND COALESCE(secretCiphertext,'')=? AND COALESCE(tokenWrappedDEK,'')=? AND COALESCE(tokenCiphertext,'')=? AND COALESCE(refreshWrappedDEK,'')=? AND COALESCE(refreshCiphertext,'')=?",
                params![prepared.data, prepared.sealed[0], prepared.sealed[1], prepared.sealed[2], prepared.sealed[3], prepared.sealed[4], prepared.sealed[5], email_column(&data), now_utc(), id, raw, normalized_identity, provider, auth_type, snapshot_pairs[0], snapshot_pairs[1], snapshot_pairs[2], snapshot_pairs[3], snapshot_pairs[4], snapshot_pairs[5]],
            ).db()?;
            if n == 0 { return Err(crate::Error::Conflict(format!("connection {id} changed while signing in (or its account no longer matches); nothing was written"))); }
            tx.commit().db()?;
            Ok(())
        })
    }

    /// Set active state and stamp update time.
    pub fn set_connection_active(&self, id: &str, active: bool) -> Result<()> {
        self.db().with(|c| {
            c.execute(
                "UPDATE providerConnections SET isActive = ?, updatedAt = ? WHERE id = ?",
                params![i64::from(active), now_utc(), id],
            )
            .db()?;
            Ok(())
        })
    }
    /// Replaces the payload; callers hold data with the credentials opened, so it is sealed again.
    pub fn update_connection_data_context(&self, id: &str, data: &str) -> Result<()> {
        self.db().with(|conn| {
            let tx = conn.unchecked_transaction().db()?;
            let stored = self.seal_on_write(&tx, id, data)?;
            tx.execute(
                "UPDATE providerConnections SET data=?,email=COALESCE(?,email),updatedAt=? WHERE id=?",
                params![stored, email_column(&data_map(data)), now_utc(), id],
            )
            .db()?;
            tx.commit().db()?;
            Ok(())
        })
    }

    /// Replace provider connection name, nullable priority, active flag and data.
    pub fn update_provider_connection(
        &self,
        id: &str,
        name: &str,
        priority: Option<i64>,
        active: bool,
        data: &Obj,
    ) -> Result<()> {
        let encoded = serde_json::to_string(data)?;
        self.db().with(|conn| {
            let tx = conn.unchecked_transaction().db()?;
            let stored = self.seal_on_write(&tx, id, &encoded)?;
            tx.execute("UPDATE providerConnections SET name=?,priority=?,isActive=?,data=?,email=COALESCE(?,email),updatedAt=? WHERE id=?", params![if name.is_empty(){None}else{Some(name)}, priority, i64::from(active), stored, email_column(data), now_utc(), id]).db()?;
            tx.commit().db()?;
            Ok(())
        })
    }
    /// Resolve a connection the key `client` may use (see [`ProviderConnection::in_scope`]) by
    /// exact ID, then normalized account name. An operator's connection must also be active.
    pub fn resolve_connection_routing_by_prefix(
        &self,
        prefix: &str,
        client: Option<&ClientScope>,
    ) -> Option<(String, String)> {
        if prefix.is_empty() {
            return None;
        }
        let normalized = prefix.to_lowercase().replace(' ', "-");
        self.db()
            .with(|conn| {
                let mut statement = conn
                    .prepare("SELECT provider,id,isActive,data FROM providerConnections WHERE id=?1 OR lower(name)=lower(?1) OR lower(replace(name,' ','-'))=lower(?2) ORDER BY id=?1 DESC")
                    .db()?;
                let rows = statement
                    .query_map(params![prefix, normalized], |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, i64>(2)?,
                            row.get::<_, String>(3)?,
                        ))
                    })
                    .db()?;
                for row in rows {
                    let (provider, id, active, data) = row.db()?;
                    if (client.is_some() || active == 1)
                        && row_in_scope(&provider, active == 1, &data, client)
                    {
                        return Ok(Some((super::canonical_provider(&provider).to_owned(), id)));
                    }
                }
                Ok(None)
            })
            .ok()
            .flatten()
    }

    pub fn get_media_connections(
        &self,
        provider: &str,
        active_only: bool,
        kind: Option<&str>,
        client: Option<&ClientScope>,
    ) -> Result<Vec<ProviderConnection>> {
        Ok(self
            .get_provider_connections_in_scope(provider, active_only, client)?
            .into_iter()
            .filter(|conn| is_connection_media_active(&conn.data, kind))
            .collect())
    }

    /// Delete provider connection by ID.
    pub fn delete_provider_connection(&self, id: &str) -> Result<()> {
        self.db().with(|c| {
            c.execute("DELETE FROM providerConnections WHERE id=?", [id])
                .db()?;
            Ok(())
        })
    }
    /// Set priority and update timestamp.
    pub fn set_connection_priority(&self, id: &str, priority: i64) -> Result<()> {
        self.db().with(|c| {
            c.execute(
                "UPDATE providerConnections SET priority=?,updatedAt=? WHERE id=?",
                params![priority, now_utc(), id],
            )
            .db()?;
            Ok(())
        })
    }
    /// Move connection one position and renumber full provider pool atomically.
    pub fn reorder_provider_connections(
        &self,
        provider: &str,
        id: &str,
        direction: i32,
    ) -> Result<()> {
        self.db().with(|c|{let tx=c.unchecked_transaction().db()?;let mut s=tx.prepare("SELECT id FROM providerConnections WHERE provider IN (?,?) ORDER BY CASE WHEN priority IS NULL THEN 999999 ELSE priority END ASC, updatedAt DESC, id ASC").db()?;let rows=s.query_map(params![super::stored_provider_ids(provider)[0],super::stored_provider_ids(provider)[1]],|r|r.get::<_,String>(0)).db()?;let mut order=rows.collect::<rusqlite::Result<Vec<_>>>().db()?;drop(s);let Some(index)=order.iter().position(|x|x==id)else{return Err(crate::Error::NotFound(format!("reorder {provider}/{id}: connection not found in provider pool")))};let target=(index as i32+direction).clamp(0,order.len() as i32-1) as usize;if target!=index{order.swap(index,target)}let now=now_utc();for (rank,row_id) in order.iter().enumerate(){tx.execute("UPDATE providerConnections SET priority=?,updatedAt=? WHERE id=?",params![rank as i64+1,now,row_id]).db()?;}tx.commit().db()})
    }

    /// Replace connection data while preserving unknown fields in a valid existing JSON object.
    pub fn update_connection_data(&self, id: &str, data: &Obj) -> Result<()> {
        let raw = serde_json::to_string(data)?;
        self.db().with(|conn| {
            let tx = conn.unchecked_transaction().db()?;
            let stored = self.seal_on_write(&tx, id, &raw)?;
            let updated = tx
                .execute(
                    "UPDATE providerConnections SET data = ?, updatedAt = ? WHERE id = ?",
                    params![stored, now_utc(), id],
                )
                .db()?;
            if updated == 0 {
                return Err(crate::Error::NotFound(format!("connection {id} not found")));
            }
            tx.commit().db()
        })
    }

    /// Changes the payload as it is stored now, in one write transaction, so a caller whose own
    /// read is old cannot put a spent token back. `edit` sees the credentials opened and returns
    /// whether it changed anything. A missing row is left missing.
    pub fn edit_connection_data(&self, id: &str, edit: impl FnOnce(&mut Obj) -> bool) -> Result<()> {
        self.db().with(|conn| {
            let tx = conn.unchecked_transaction().db()?;
            let raw: Option<String> = tx
                .query_row("SELECT data FROM providerConnections WHERE id = ?", [id], |r| r.get(0))
                .optional()
                .db()?;
            let Some(raw) = raw else { return Ok(()) };
            let mut data = data_map(&raw);
            if self.sealing_vault().is_some() {
                let pairs = super::vault::sealed_pairs_for(&tx, id);
                self.open_connection_data(id, &mut data, &pairs);
            }
            if !edit(&mut data) {
                return Ok(());
            }
            let stored = self.seal_on_write(&tx, id, &serde_json::to_string(&data)?)?;
            tx.execute(
                "UPDATE providerConnections SET data = ?, updatedAt = ? WHERE id = ?",
                params![stored, now_utc(), id],
            )
            .db()?;
            tx.commit().db()
        })
    }

    /// Mutate one field in a connection's JSON payload without dropping unknown members.
    pub fn set_connection_data_field(&self, id: &str, key: &str, value: Value) -> Result<()> {
        self.db().with(|c| {
            let tx = c.unchecked_transaction().db()?;
            let raw: Option<String> = tx
                .query_row(
                    "SELECT data FROM providerConnections WHERE id = ?",
                    [id],
                    |r| r.get(0),
                )
                .optional()
                .db()?;
            let Some(raw) = raw else { return Ok(()) };
            let mut payload = data_map(&raw);
            payload.insert(key.to_owned(), value);
            let encoded = serde_json::to_string(&payload)?;
            tx.execute(
                "UPDATE providerConnections SET data = ?, updatedAt = ? WHERE id = ?",
                params![encoded, now_utc(), id],
            )
            .db()?;
            tx.commit().db()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repo::fixtures;

    #[test]
    fn a_connection_busbar_stored_as_freepi_is_ours_and_stays_stored_as_freepi() {
        let (_file, repo) = fixtures::repo().expect("schema fixture");
        let stored = |id: &str| {
            repo.db()
                .with(|conn| conn.query_row("SELECT provider FROM providerConnections WHERE id=?", [id], |row| row.get::<_, String>(0)).db())
                .expect("stored provider")
        };
        repo.db()
            .with(|conn| {
                conn.execute("INSERT INTO providerConnections(id,provider,authType,name,priority,isActive,data,createdAt,updatedAt) VALUES('b','freepi','apikey','busbar',1,1,'{}','t','t')", [])
                    .db()
                    .map(|_| ())
            })
            .expect("busbar row");
        repo.create_provider_connection("n", "free-pi", "apikey", "ours", None, &Obj::new()).expect("create");
        assert_eq!(stored("n"), "free-pi");
        for asked in ["free-pi", "freepi"] {
            let found = repo.get_provider_connections(asked, true).expect("list");
            assert_eq!(found.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["b", "n"], "{asked}");
            assert!(found.iter().all(|c| c.provider == "free-pi"));
        }
        assert_eq!(repo.get_provider_connection_by_id("b").expect("read").expect("row").provider, "free-pi");
        assert_eq!(repo.get_provider_connection_by_name("free-pi", "apikey", "busbar").expect("by name").expect("row").id, "b");
        assert_eq!(repo.resolve_connection_routing_by_prefix("busbar", None), Some(("free-pi".into(), "b".into())));
        assert_eq!(repo.provider_active_status().expect("status").get("free-pi"), Some(&true));

        let mut data = Obj::new();
        data.insert("apiKey".into(), Value::String("sk".into()));
        repo.update_provider_connection("b", "busbar", Some(1), true, &data).expect("update");
        repo.replace_provider_connection_payload("b", "busbar", "{\"apiKey\":\"sk2\"}").expect("replace");
        repo.update_connection_data("b", &data).expect("data");
        repo.set_connection_priority("b", 2).expect("priority");
        repo.reorder_provider_connections("free-pi", "b", -1).expect("reorder");
        assert_eq!(stored("b"), "freepi", "no write moves the stored id");
        let (provider, left) = repo.delete_provider_connection_with_count("b").expect("delete");
        assert_eq!((provider.as_str(), left), ("free-pi", 1));
    }

    #[test]
    fn edit_keeps_a_token_written_after_the_callers_read() {
        let (_file, repo) = fixtures::repo().expect("schema fixture");
        let mut data = Obj::new();
        data.insert("refreshToken".into(), "old".into());
        repo.create_provider_connection("c", "codex", "oauth", "c", None, &data).expect("create");
        data.insert("refreshToken".into(), "new".into());
        repo.update_connection_data("c", &data).expect("rotate");
        repo.edit_connection_data("c", |data| {
            data.insert("projectId".into(), "p".into());
            true
        })
        .expect("edit");
        let row = repo.get_provider_connection_by_id("c").expect("read").expect("row");
        let stored = data_map(&row.data);
        assert_eq!(stored["refreshToken"], "new");
        assert_eq!(stored["projectId"], "p");
    }

    #[test]
    fn model_locks_and_disabled_models_of_a_freepi_row_apply_under_our_id() {
        let (_file, repo) = fixtures::repo().expect("schema fixture");
        repo.db()
            .with(|conn| {
                conn.execute(
                    "INSERT INTO providerConnections(id,provider,authType,priority,isActive,data,createdAt,updatedAt) VALUES('b','freepi','apikey',1,1,'{\"modelLock_m\":\"2999-01-01T00:00:00Z\"}','t','t')",
                    [],
                )
                .db()
                .map(|_| ())
            })
            .expect("busbar row");
        assert!(!repo.is_provider_available("free-pi", "m", None).expect("locked"));
        assert!(repo.is_provider_available("free-pi", "other", None).expect("not locked"));

        repo.db()
            .with(|conn| conn.execute("INSERT INTO kv(scope,key,value) VALUES('disabledModels','mmf','[\"a\"]')", []).db().map(|_| ()))
            .expect("busbar scope row");
        assert_eq!(repo.get_kv("disabledModels", "mimo-free").expect("by our id"), "[\"a\"]");
        repo.set_kv("disabledModels", "mimo-free", "[\"a\",\"b\"]").expect("update");
        let scope = repo.get_kv_scope("disabledModels").expect("scope");
        assert_eq!(scope.keys().collect::<Vec<_>>(), ["mimo-free"]);
        let raw: i64 = repo.db().with(|conn| conn.query_row("SELECT COUNT(*) FROM kv WHERE scope='disabledModels' AND key='mmf'", [], |r| r.get(0)).db()).expect("count");
        assert_eq!(raw, 1, "the update stays under Busbar's key");
        repo.delete_kv("disabledModels", "mimo-free").expect("delete");
        assert_eq!(repo.get_kv("disabledModels", "mmf").expect("gone"), "");
    }

    #[test]
    fn switching_models_on_reaches_the_list_under_the_providers_other_name() {
        let (_file, repo) = fixtures::repo().expect("schema fixture");
        let old_rows = "INSERT INTO kv(scope,key,value) VALUES('disabledModels','bedrock-xai','[\"a\",\"b\"]'),('disabledModels','brx','[\"b\",\"c\"]'),('disabledModels','groq','[\"g\"]')";
        repo.db().with(|conn| conn.execute(old_rows, []).db().map(|_| ())).expect("rows");
        assert_eq!(repo.get_kv("disabledModels", "brx").expect("one name"), r#"["a","b","c"]"#);
        let scope = repo.get_kv_scope("disabledModels").expect("scope");
        assert_eq!(scope["brx"], scope["bedrock-xai"]);

        repo.set_kv("disabledModels", "brx", r#"["c"]"#).expect("switch a and b on");
        let scope = repo.get_kv_scope("disabledModels").expect("scope");
        let left: Vec<_> = scope.iter().map(|(key, value)| (key.as_str(), value.as_str())).collect();
        assert_eq!(left, [("brx", r#"["c"]"#), ("groq", r#"["g"]"#)]);

        repo.delete_kv("disabledModels", "bedrock-xai").expect("delete");
        assert_eq!(repo.get_kv("disabledModels", "brx").expect("gone"), "");
    }

    #[test]
    fn email_in_the_payload_fills_the_column_busbar_reads() {
        let (_file, repo) = fixtures::repo().expect("schema fixture");
        let email = |id: &str| {
            repo.db()
                .with(|conn| {
                    conn.query_row("SELECT email FROM providerConnections WHERE id=?", [id], |row| row.get::<_, Option<String>>(0)).db()
                })
                .expect("email column")
        };
        let mut data = Obj::new();
        data.insert("email".into(), Value::String("Person@Example.com".into()));
        repo.create_provider_connection("a", "claude", "oauth", "", None, &data).expect("create");
        assert_eq!(email("a").as_deref(), Some("Person@Example.com"));
        repo.create_provider_connection("b", "claude", "oauth", "", None, &Obj::new()).expect("create");
        assert_eq!(email("b"), None);
        data.insert("email".into(), Value::String("new@example.com".into()));
        repo.update_provider_connection("b", "", None, true, &data).expect("update");
        assert_eq!(email("b").as_deref(), Some("new@example.com"));
        repo.update_provider_connection("b", "", None, true, &Obj::new()).expect("update");
        assert_eq!(email("b").as_deref(), Some("new@example.com"), "a payload without email keeps the column");
    }

    #[test]
    fn reorder_moves_one_slot_and_renumbers_atomically() {
        let (_file, repo) = fixtures::repo().expect("schema fixture");
        for id in ["a", "b", "c"] {
            repo.create_provider_connection(id, "p", "oauth", "", None, &Obj::new())
                .expect("create");
        }
        repo.reorder_provider_connections("p", "c", -1)
            .expect("move up");
        let rows = repo.get_provider_connections("p", false).expect("list");
        assert_eq!(
            rows.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
            ["a", "c", "b"]
        );
        assert_eq!(
            rows.iter().map(|c| c.priority.unwrap()).collect::<Vec<_>>(),
            [1, 2, 3]
        );
        assert!(
            repo.reorder_provider_connections("p", "missing", 1)
                .is_err()
        );
    }

    #[test]
    fn priority_order_and_name_conflict_follow_upstream_queries() {
        let (_file, repo) = fixtures::repo().expect("fixture database");
        let mut payload = Obj::new();
        payload.insert("unknownSetting".into(), Value::String("preserved".into()));
        repo.create_provider_connection("first", "provider", "apikey", "same", Some(2), &payload)
            .expect("create");
        repo.create_provider_connection(
            "second",
            "provider",
            "apikey",
            "same",
            Some(1),
            &Obj::new(),
        )
        .expect("create duplicate name allowed in table");
        repo.create_provider_connection(
            "inactive",
            "provider",
            "apikey",
            "off",
            Some(0),
            &Obj::new(),
        )
        .expect("create");
        repo.set_connection_active("inactive", false)
            .expect("deactivate");
        let rows = repo
            .get_provider_connections("provider", true)
            .expect("list active");
        assert_eq!(
            rows.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            ["second", "first"]
        );
        assert_eq!(
            repo.get_provider_connection_by_name("provider", "apikey", "same")
                .expect("lookup")
                .map(|r| r.id),
            Some("first".into())
        );
        assert_eq!(
            serde_json::from_str::<Obj>(&rows[1].data).expect("data object")["unknownSetting"],
            "preserved"
        );
    }

    #[test]
    fn a_connection_serves_its_owner_and_the_keys_the_operator_opened_it_to() {
        let scope = |id: &str, own: &[&str], uses_operators| ClientScope {
            key_id: id.into(),
            own_providers: own.iter().map(|provider| (*provider).to_owned()).collect(),
            uses_operators,
            listed_providers: None,
        };
        let (k1, k2) = (scope("k1", &["p"], true), scope("k2", &[], false));
        let granted = scope("k3", &["other"], true);
        let row = |data: &str| ProviderConnection {
            data: data.to_owned(),
            is_active: 1,
            ..serde_json::from_value(serde_json::json!({
                "id": "c", "provider": "p", "authType": "apikey", "createdAt": "", "updatedAt": ""
            }))
            .unwrap()
        };
        let operators = row(r#"{"apiKey":"k"}"#);
        let owned = row(r#"{"providerSpecificData":{"ownerKeyId":"k1","clientActive":true}}"#);
        let switched_off = row(r#"{"providerSpecificData":{"ownerKeyId":"k1","clientActive":false}}"#);
        let unreadable_owner = row(r#"{"providerSpecificData":{"ownerKeyId":7}}"#);
        let empty_owner = row(r#"{"providerSpecificData":{"ownerKeyId":""}}"#);
        let off = |row: &ProviderConnection| ProviderConnection { is_active: 0, ..row.clone() };
        for unowned in [&operators, &empty_owner, &row("not json")] {
            assert!(unowned.in_scope(None) && off(unowned).in_scope(None));
            assert!(!unowned.in_scope(Some(&k1)), "its own connection of that provider comes first");
            assert!(!unowned.in_scope(Some(&k2)), "a client that was given nothing");
            assert!(unowned.in_scope(Some(&granted)) && !off(unowned).in_scope(Some(&granted)));
        }
        assert!(owned.in_scope(Some(&k1)) && off(&owned).in_scope(Some(&k1)));
        assert!(owned.in_scope(None) && !off(&owned).in_scope(None), "the operator's switch");
        for other in [&k2, &granted] {
            assert!(!owned.in_scope(Some(other)), "a client never uses another client's");
        }
        assert!(!switched_off.in_scope(Some(&k1)));
        assert!(!unreadable_owner.in_scope(Some(&k1)) && !off(&unreadable_owner).in_scope(None));
    }

    #[test]
    fn prefix_resolution_prefers_id_and_normalizes_names() {
        let (_file, repo) = fixtures::repo().expect("schema fixture");
        repo.create_provider_connection(
            "route-id",
            "provider",
            "apikey",
            "Some Name",
            None,
            &Obj::new(),
        )
        .expect("create");
        assert_eq!(
            repo.resolve_connection_routing_by_prefix("route-id", None),
            Some(("provider".into(), "route-id".into()))
        );
        assert_eq!(
            repo.resolve_connection_routing_by_prefix("some-name", None),
            Some(("provider".into(), "route-id".into()))
        );
        assert_eq!(repo.resolve_connection_routing_by_prefix("missing", None), None);
    }
}
