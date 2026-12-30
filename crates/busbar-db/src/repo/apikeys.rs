use super::{Repo, now_utc};
use crate::{Result, SqlExt};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Map;

/// Client API key database row; unknown schema columns remain available in `extra`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiKey {
    pub id: String,
    #[serde(default)]
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine_id: Option<String>,
    #[serde(default)]
    pub is_active: i64,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lookup_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_display: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, serde_json::Value>,
}

/// Parameters used to insert a client key.
#[derive(Clone, Debug)]
pub struct CreateApiKeyParams {
    pub id: String,
    pub key: String,
    pub name: Option<String>,
    pub machine_id: Option<String>,
    pub key_display: Option<String>,
    pub token_quota: i64,
    pub context_limit: i64,
}

/// Sentinel identifying hashed API keys without exposing their plaintext.
const HASHED_KEY_PREFIX: &str = "\0argon2id:";

/// Return the SHA-256 hex lookup index for a plaintext key.
pub fn api_key_lookup_hash(plaintext: &str) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(plaintext.as_bytes()))
}

/// Derive an Argon2id PHC verifier using OS randomness.
pub fn hash_api_key(plaintext: &str) -> Result<String> {
    use argon2::{Argon2, Params, PasswordHasher, password_hash::SaltString};
    use rand::TryRngCore;
    let mut salt_bytes = [0_u8; 32];
    rand::rngs::OsRng
        .try_fill_bytes(&mut salt_bytes)
        .map_err(|e| crate::Error::Internal(e.to_string()))?;
    let salt =
        SaltString::encode_b64(&salt_bytes).map_err(|e| crate::Error::Internal(e.to_string()))?;
    let params =
        Params::new(65_536, 3, 4, Some(32)).map_err(|e| crate::Error::Internal(e.to_string()))?;
    Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params)
        .hash_password(plaintext.as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(|e| crate::Error::Internal(e.to_string()))
}

/// Verify PHC Argon2id key verifier; malformed verifiers fail closed.
pub fn verify_api_key(plaintext: &str, encoded: &str) -> bool {
    use argon2::{Argon2, PasswordVerifier, password_hash::PasswordHash};
    let Ok(hash) = PasswordHash::new(encoded) else {
        return false;
    };
    Argon2::default()
        .verify_password(plaintext.as_bytes(), &hash)
        .is_ok()
}

/// Whether row stores sentinel rather than a recoverable key.
pub fn is_hashed_api_key(key: &str) -> bool {
    key.starts_with(HASHED_KEY_PREFIX)
}

impl Repo {
    /// Fetch key row by ID.
    pub fn get_api_key_by_id(&self, id: &str) -> Result<Option<ApiKey>> {
        self.get_api_key_by_id_compatible(id)
    }

    /// Get all API keys, newest first.
    pub fn get_api_keys(&self) -> Result<Vec<ApiKey>> {
        self.get_api_keys_compatible()
    }
    /// Look up key by stored plaintext key.
    pub fn get_api_key_by_key(&self, key: &str) -> Result<Option<ApiKey>> {
        self.get_api_key_by_key_compatible(key)
    }
    /// Validate stored plaintext key and active flag.
    pub fn validate_api_key(&self, key: &str) -> Result<bool> {
        self.db().with(|c| {
            let row: Option<(i64, Option<String>, Option<String>)> = c
                .query_row(
                    "SELECT isActive,keyHash,lookupHash FROM apiKeys WHERE key=? LIMIT 1",
                    [key],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()
                .db()?;
            Ok(row.is_some_and(|(active, hash, lookup)| {
                active == 1
                    && hash.as_deref().is_none_or(str::is_empty)
                    && lookup.as_deref().is_none_or(str::is_empty)
                    && !is_hashed_api_key(key)
            }))
        })
    }
    /// Create active client key row and initial ceilings atomically.
    pub fn create_api_key(&self, p: CreateApiKeyParams) -> Result<()> {
        self.insert_api_key(p, None)
    }

    pub(super) fn insert_api_key(&self, p: CreateApiKeyParams, rules: Option<&super::KeyRules>) -> Result<()> {
        let now = now_utc();
        self.db().with(|conn| {
            let tx = conn.unchecked_transaction().db()?;
            tx.execute("INSERT INTO apiKeys (id,key,name,machineId,isActive,createdAt) VALUES (?,?,?,?,1,?)", params![p.id,p.key,p.name.filter(|value| !value.is_empty()),p.machine_id.filter(|value| !value.is_empty()),now]).db()?;
            if p.token_quota > 0 { tx.execute("UPDATE apiKeys SET tokenQuota=?,queueTimeoutMs=0 WHERE id=?", params![p.token_quota,p.id]).db()?; }
            if p.context_limit > 0 { tx.execute("UPDATE apiKeys SET contextLimit=? WHERE id=?", params![p.context_limit,p.id]).db()?; }
            if let Some(display) = p.key_display.filter(|value| !value.is_empty()) { tx.execute("UPDATE apiKeys SET keyDisplay=? WHERE id=?", params![display,p.id]).db()?; }
            if let Some(rules) = rules { super::apikey_busbar::write_rules(&tx, &p.id, rules)?; }
            tx.commit().db()
        })
    }
    /// Delete client key by row ID after persisting its pending request count.
    pub fn delete_api_key(&self, id: &str) -> Result<()> {
        self.flush_api_key_usage(id)?;
        self.db().with(|c| {
            c.execute("DELETE FROM apiKeys WHERE id=?", [id]).db()?;
            Ok(())
        })
    }
    /// Set client key active flag after persisting its pending request count.
    pub fn set_api_key_status(&self, id: &str, active: bool) -> Result<()> {
        self.flush_api_key_usage(id)?;
        self.db().with(|c| {
            c.execute(
                "UPDATE apiKeys SET isActive=? WHERE id=?",
                params![i64::from(active), id],
            )
            .db()?;
            Ok(())
        })
    }
    /// Set request rate ceilings.
    pub fn set_api_key_rate_windows(
        &self,
        id: &str,
        rpm: i64,
        tpm: i64,
        rph: i64,
        rpd: i64,
        concurrency: i64,
    ) -> Result<()> {
        self.db().with(|c|{c.execute("UPDATE apiKeys SET rateLimitRPM=?,rateLimitTPM=?,rateLimitRPH=?,rateLimitRPD=?,rateLimitConcurrency=? WHERE id=?",params![rpm,tpm,rph,rpd,concurrency,id]).db()?;Ok(())})
    }
    /// Set lifetime token quota and queue timeout.
    pub fn set_api_key_budget(
        &self,
        id: &str,
        token_quota: i64,
        queue_timeout_ms: i64,
    ) -> Result<()> {
        self.db().with(|c| {
            c.execute(
                "UPDATE apiKeys SET tokenQuota=?,queueTimeoutMs=? WHERE id=?",
                params![token_quota, queue_timeout_ms, id],
            )
            .db()?;
            Ok(())
        })
    }
    /// Set per-period spending limits.
    pub fn set_api_key_period_budget(
        &self,
        id: &str,
        limit_micros: i64,
        limit_tokens: i64,
        period: &str,
        alert_pct: i64,
        hard_cutoff: bool,
    ) -> Result<()> {
        self.db().with(|c|{c.execute("UPDATE apiKeys SET limitMicros=?,limitTokens=?,budgetPeriod=?,alertPct=?,hardCutoff=? WHERE id=?",params![limit_micros,limit_tokens,period,alert_pct,i64::from(hard_cutoff),id]).db()?;Ok(())})
    }
    pub fn set_api_key_default_tag(&self, id: &str, tag: &str) -> Result<()> {
        self.db().with(|conn| {
            conn.execute(
                "UPDATE apiKeys SET defaultTag=? WHERE id=?",
                params![tag.trim().to_lowercase(), id],
            )
            .db()?;
            Ok(())
        })
    }

    /// Set request context ceiling.
    pub fn set_api_key_context_limit(&self, id: &str, limit: i64) -> Result<()> {
        self.db().with(|c| {
            c.execute(
                "UPDATE apiKeys SET contextLimit=? WHERE id=?",
                params![limit, id],
            )
            .db()?;
            Ok(())
        })
    }
    /// Set per-session budget, iteration and session-id requirement caps.
    pub fn set_api_key_session_caps(
        &self,
        id: &str,
        max_budget_per_session: i64,
        max_iterations: i64,
        require_session_id: bool,
    ) -> Result<()> {
        self.db().with(|c| {
            c.execute(
                "UPDATE apiKeys SET maxBudgetPerSession=?,maxIterations=?,requireSessionID=? WHERE id=?",
                params![max_budget_per_session, max_iterations, i64::from(require_session_id), id],
            )
            .db()?;
            Ok(())
        })
    }
    /// Set key expiry timestamp.
    pub fn set_api_key_expiry(&self, id: &str, expires_at: &str) -> Result<()> {
        self.db().with(|c| {
            c.execute(
                "UPDATE apiKeys SET expiresAt=? WHERE id=?",
                params![expires_at, id],
            )
            .db()?;
            Ok(())
        })
    }
    /// Set operator-facing key metadata JSON.
    pub fn set_api_key_metadata(&self, id: &str, metadata: &str) -> Result<()> {
        self.db().with(|c| {
            c.execute(
                "UPDATE apiKeys SET metadata=? WHERE id=?",
                params![metadata, id],
            )
            .db()?;
            Ok(())
        })
    }
    /// Set operator-facing key name.
    pub fn set_api_key_name(&self, id: &str, name: &str) -> Result<()> {
        self.db().with(|c| {
            c.execute(
                "UPDATE apiKeys SET name=? WHERE id=?",
                params![if name.is_empty() { None } else { Some(name) }, id],
            )
            .db()?;
            Ok(())
        })
    }
    /// Set operator-facing note.
    pub fn set_api_key_note(&self, id: &str, note: &str) -> Result<()> {
        self.db().with(|c| {
            c.execute(
                "UPDATE apiKeys SET note=? WHERE id=?",
                params![if note.is_empty() { None } else { Some(note) }, id],
            )
            .db()?;
            Ok(())
        })
    }

    /// Find a hashed key by indexed SHA-256 lookup hash; empty hashes never match.
    pub fn find_api_key_by_lookup(&self, lookup_hash: &str) -> Result<Option<ApiKey>> {
        if lookup_hash.is_empty() {
            return Ok(None);
        }
        self.db().with(|c| {
            let mut s = c
                .prepare("SELECT * FROM apiKeys WHERE lookupHash=? LIMIT 1")
                .db()?;
            let columns = s.column_names().map(str::to_owned).collect::<Vec<_>>();
            s.query_row([lookup_hash], |r| read_key(r, &columns))
                .optional()
                .db()
        })
    }

    /// Mark a key row hashed, replacing plaintext with unique non-authenticating sentinel.
    pub fn hash_api_key_row(
        &self,
        id: &str,
        key_hash: &str,
        lookup_hash: &str,
        key_display: &str,
    ) -> Result<()> {
        let changed = self.db().with(|c| {
            c.execute(
                "UPDATE apiKeys SET key=?,keyHash=?,lookupHash=?,keyDisplay=? WHERE id=?",
                params![
                    format!("{HASHED_KEY_PREFIX}{lookup_hash}"),
                    key_hash,
                    lookup_hash,
                    key_display,
                    id
                ],
            )
            .db()
        })?;
        if changed == 0 {
            return Err(crate::Error::NotFound(format!(
                "hash api key row {id}: no such api key"
            )));
        }
        Ok(())
    }

    /// Replace secret with plaintext and clear stale hash credentials.
    pub fn rotate_api_key_secret(
        &self,
        id: &str,
        plaintext: &str,
        key_display: &str,
    ) -> Result<()> {
        let changed = self.db().with(|c| {
            c.execute(
                "UPDATE apiKeys SET key=?,keyDisplay=?,keyHash='',lookupHash='' WHERE id=?",
                params![plaintext, key_display, id],
            )
            .db()
        })?;
        if changed == 0 {
            return Err(crate::Error::NotFound(format!(
                "rotate api key secret {id}: no such api key"
            )));
        }
        Ok(())
    }

    /// Queue one use and flush accumulated usage at most once per minute.
    pub fn record_api_key_usage(&self, id: &str) -> Result<()> {
        match self.count_api_key_use(id)? {
            Some(uses) => self.store_api_key_uses(id, uses),
            None => Ok(()),
        }
    }

    /// Counts one use in memory. Once a minute it returns the uses to store with
    /// [`Self::store_api_key_uses`]; only that touches the database.
    pub fn count_api_key_use(&self, id: &str) -> Result<Option<(u64, String)>> {
        if id.is_empty() {
            return Ok(None);
        }
        let stamp = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let due = {
            let mut pending = self
                .api_key_usage
                .lock()
                .map_err(|_| crate::Error::Internal("api key usage lock poisoned".into()))?;
            let entry = pending.entry(id.to_owned()).or_insert((
                0,
                stamp.clone(),
                std::time::Instant::now(),
            ));
            entry.0 += 1;
            entry.1 = stamp;
            if entry.2.elapsed() >= std::time::Duration::from_secs(60) {
                let due = (entry.0, entry.1.clone());
                entry.0 = 0;
                entry.2 = std::time::Instant::now();
                Some(due)
            } else {
                None
            }
        };
        Ok(due)
    }

    pub fn store_api_key_uses(&self, id: &str, (count, last_used): (u64, String)) -> Result<()> {
        if let Err(error) = self.flush_api_key_usage_with(id, count as i64, &last_used) {
            self.restore_api_key_usage(id, count, last_used)?;
            return Err(error);
        }
        Ok(())
    }

    pub fn flush_api_key_usage(&self, id: &str) -> Result<()> {
        let pending = self
            .api_key_usage
            .lock()
            .map_err(|_| crate::Error::Internal("api key usage lock poisoned".into()))?
            .remove(id);
        if let Some((count, last_used, _)) = pending.filter(|(count, _, _)| *count > 0)
            && let Err(error) = self.flush_api_key_usage_with(id, count as i64, &last_used)
        {
            self.restore_api_key_usage(id, count, last_used)?;
            return Err(error);
        }
        Ok(())
    }

    pub fn flush_all_api_key_usage(&self) -> Result<()> {
        let pending = std::mem::take(
            &mut *self
                .api_key_usage
                .lock()
                .map_err(|_| crate::Error::Internal("api key usage lock poisoned".into()))?,
        );
        for (id, (count, last_used, _)) in
            pending.into_iter().filter(|(_, (count, _, _))| *count > 0)
        {
            if let Err(error) = self.flush_api_key_usage_with(&id, count as i64, &last_used) {
                self.restore_api_key_usage(&id, count, last_used)?;
                return Err(error);
            }
        }
        Ok(())
    }

    fn restore_api_key_usage(&self, id: &str, count: u64, last_used: String) -> Result<()> {
        let mut pending = self
            .api_key_usage
            .lock()
            .map_err(|_| crate::Error::Internal("api key usage lock poisoned".into()))?;
        let entry = pending.entry(id.to_owned()).or_insert((
            0,
            last_used.clone(),
            std::time::Instant::now(),
        ));
        entry.0 = entry.0.saturating_add(count);
        if entry.1 < last_used {
            entry.1 = last_used;
        }
        Ok(())
    }

    fn flush_api_key_usage_with(&self, id: &str, count: i64, last_used: &str) -> Result<()> {
        self.db().with(|conn| {
            conn.execute(
                "UPDATE apiKeys SET lastUsedAt=?,usedCount=COALESCE(usedCount,0)+? WHERE id=?",
                params![last_used, count, id],
            )
            .db()?;
            Ok(())
        })
    }
}

pub(super) fn read_key(row: &rusqlite::Row<'_>, columns: &[String]) -> rusqlite::Result<ApiKey> {
    let mut values = Map::new();
    for (index, name) in columns.iter().enumerate() {
        if matches!(
            name.as_str(),
            "id" | "key"
                | "name"
                | "machineId"
                | "isActive"
                | "createdAt"
                | "keyHash"
                | "lookupHash"
                | "keyDisplay"
        ) {
            continue;
        }
        let value = match row.get_ref(index)? {
            rusqlite::types::ValueRef::Null => serde_json::Value::Null,
            rusqlite::types::ValueRef::Integer(v) => serde_json::Value::from(v),
            rusqlite::types::ValueRef::Real(v) => serde_json::Value::from(v),
            rusqlite::types::ValueRef::Text(v) => {
                serde_json::Value::String(String::from_utf8_lossy(v).into_owned())
            }
            rusqlite::types::ValueRef::Blob(v) => {
                serde_json::Value::Array(v.iter().copied().map(serde_json::Value::from).collect())
            }
        };
        values.insert(
            name.clone(),
            if name == "hardCutoff" {
                serde_json::Value::Bool(value.as_i64().unwrap_or_default() != 0)
            } else {
                value
            },
        );
    }
    super::apikey_busbar::apply_limits(&mut values);
    let key_hash = row.get::<_, Option<String>>("keyHash").ok().flatten();
    let lookup_hash = row.get::<_, Option<String>>("lookupHash").ok().flatten();
    let key_display = row.get::<_, Option<String>>("keyDisplay").ok().flatten();
    Ok(ApiKey {
        id: row.get("id")?,
        key: row.get("key")?,
        name: row.get("name")?,
        machine_id: row.get("machineId")?,
        is_active: row.get("isActive")?,
        created_at: row.get("createdAt")?,
        key_hash,
        lookup_hash,
        key_display,
        extra: values,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repo::fixtures;
    #[test]
    fn create_validate_deactivate_and_preserve_row_shape() {
        let (_file, repo) = fixtures::repo().expect("fixture database");
        repo.create_api_key(CreateApiKeyParams {
            id: "id".into(),
            key: "sk-test".into(),
            name: Some("test".into()),
            machine_id: None,
            key_display: Some("sk-t***test".into()),
            token_quota: 123,
            context_limit: 4096,
        })
        .expect("create key");
        assert!(repo.validate_api_key("sk-test").expect("validate"));
        repo.set_api_key_status("id", false).expect("deactivate");
        assert!(!repo.validate_api_key("sk-test").expect("validate inactive"));
        let key = repo
            .get_api_key_by_key("sk-test")
            .expect("lookup")
            .expect("row");
        assert_eq!(key.name.as_deref(), Some("test"));
        assert_eq!(
            key.extra
                .get("tokenQuota")
                .and_then(serde_json::Value::as_i64),
            Some(123)
        );
        assert_eq!(
            key.extra
                .get("contextLimit")
                .and_then(serde_json::Value::as_i64),
            Some(4096)
        );
        assert_eq!(key.key_display.as_deref(), Some("sk-t***test"));
        let encoded = serde_json::to_value(key).expect("serialize row");
        assert!(encoded.get("machineId").is_none());
    }

    #[test]
    fn hash_lookup_hides_plaintext_and_hashing_multiple_keys_uses_unique_sentinels() {
        let (_file, repo) = fixtures::repo().expect("schema fixture");
        for id in ["one", "two"] {
            repo.create_api_key(CreateApiKeyParams {
                id: id.into(),
                key: format!("sk-{id}-secret"),
                name: None,
                machine_id: None,
                key_display: None,
                token_quota: 0,
                context_limit: 0,
            })
            .expect("create key");
            repo.hash_api_key_row(
                id,
                &format!("verifier-{id}"),
                &format!("lookup-{id}"),
                "masked",
            )
            .expect("hash");
            let row = repo
                .find_api_key_by_lookup(&format!("lookup-{id}"))
                .expect("lookup query")
                .expect("hashed row");
            assert!(!row.key.contains("secret"));
            assert_eq!(
                row.key_hash.as_deref(),
                Some(format!("verifier-{id}").as_str())
            );
        }
        assert!(
            repo.find_api_key_by_lookup("")
                .expect("empty lookup")
                .is_none()
        );
        assert!(repo.hash_api_key_row("missing", "h", "l", "d").is_err());
    }

    #[test]
    fn argon2_hash_round_trip_and_sha256_lookup_hash() {
        use sha2::Digest;
        let verifier = hash_api_key("sk-known-key").expect("hash");
        assert!(verifier.starts_with("$argon2id$v=19$m=65536,t=3,p=4$"));
        assert!(verify_api_key("sk-known-key", &verifier));
        assert!(!verify_api_key("wrong", &verifier));
        assert_eq!(
            api_key_lookup_hash("sk-abc123"),
            hex::encode(sha2::Sha256::digest(b"sk-abc123"))
        );
    }
}
