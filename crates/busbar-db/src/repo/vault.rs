//! Credential sealing for provider connection data.

use std::path::Path;
use std::sync::Arc;

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;

use super::{Obj, Repo, decode_object, now_utc};
use crate::{Error, Result, SqlExt};

/// Envelope-encryption backend implemented by `busbar-auth`.
pub trait Vault: Send + Sync {
    fn enabled(&self) -> bool;
    fn seal(&self, plaintext: &str) -> Result<(String, String)>;
    fn open(&self, wrapped_dek: &str, ciphertext: &str) -> Result<String>;
    fn rewrap(&self, wrapped_dek: &str, new_master_key: &[u8]) -> Result<String>;
    fn rotate(&self, _new_master_key: &[u8]) -> Result<()> {
        Err(Error::Internal("vault rotation unsupported".into()))
    }
}
/// One sealed credential slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SealSlot {
    Secret,
    Token,
    Refresh,
}
impl SealSlot {
    pub const ALL: [Self; 3] = [Self::Secret, Self::Token, Self::Refresh];
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Secret => "secret",
            Self::Token => "token",
            Self::Refresh => "refresh",
        }
    }
    fn index(self) -> usize {
        self as usize
    }
    fn fields(self) -> &'static [&'static str] {
        match self {
            Self::Secret => &["apiKey", "clientSecret"],
            Self::Token => &["accessToken", "authToken"],
            Self::Refresh => &["refreshToken"],
        }
    }
    fn columns(self) -> (&'static str, &'static str) {
        match self {
            Self::Secret => ("secretWrappedDEK", "secretCiphertext"),
            Self::Token => ("tokenWrappedDEK", "tokenCiphertext"),
            Self::Refresh => ("refreshWrappedDEK", "refreshCiphertext"),
        }
    }
}
/// Sealed credentials in slot order.
pub type SealedPairs = [String; 6];
/// Redacted data plus resulting sealed pairs.
#[derive(Clone, Debug)]
pub struct PreparedSeal {
    pub data: String,
    pub sealed: SealedPairs,
}
/// Connection still containing credentials in plaintext.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectionSealCandidate {
    pub id: String,
    pub data: String,
}
/// Credential sealing migration result.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SealResult {
    pub sealed: usize,
    pub skipped: Vec<String>,
}
const NESTED: &str = "nested.providerSpecificData.";
const NESTED_FIELDS: &[&str] = &[
    "consoleApiKey",
    "alibabaConsoleCookie",
    "alibabaConsoleSecToken",
    "xiaomiMimoConsoleCookie",
    "qwenCloudCookie",
    "qwenCloudSecToken",
    "volcConsoleCookie",
    "volcCsrfToken",
    "ollamaUsageCookie",
    "ollamaCloudUsageCookie",
    "ollamaCloudCookie",
    "usageCookie",
    "accessToken",
    "refreshToken",
    "idToken",
    "apiKey",
    "secretAccessKey",
    "awsSecretAccessKey",
    "sessionToken",
    "awsSessionToken",
    "openCodeGoAuthCookie",
    "opencodeGoAuthCookie",
    "authCookie",
    "deepSeekCookie",
    "firebaseIdToken",
];
const SEALED_COLUMNS: &str = "secretWrappedDEK,secretCiphertext,tokenWrappedDEK,tokenCiphertext,refreshWrappedDEK,refreshCiphertext";
fn nonempty(v: Option<&Value>) -> Option<&str> {
    v.and_then(Value::as_str).filter(|s| !s.is_empty())
}
fn read_pairs(r: &rusqlite::Row<'_>, i: usize) -> rusqlite::Result<SealedPairs> {
    Ok([
        r.get::<_, Option<String>>(i)?.unwrap_or_default(),
        r.get::<_, Option<String>>(i + 1)?.unwrap_or_default(),
        r.get::<_, Option<String>>(i + 2)?.unwrap_or_default(),
        r.get::<_, Option<String>>(i + 3)?.unwrap_or_default(),
        r.get::<_, Option<String>>(i + 4)?.unwrap_or_default(),
        r.get::<_, Option<String>>(i + 5)?.unwrap_or_default(),
    ])
}
pub(crate) fn sealed_pairs_for(c: &Connection, id: &str) -> SealedPairs {
    c.query_row(
        &format!("SELECT {SEALED_COLUMNS} FROM providerConnections WHERE id=?"),
        [id],
        |r| read_pairs(r, 0),
    )
    .unwrap_or_default()
}
fn get_sealed(c: &Connection, id: &str, slot: SealSlot) -> Result<Option<(String, String)>> {
    let (w, t) = slot.columns();
    let pair = c
        .query_row(
            &format!("SELECT {w},{t} FROM providerConnections WHERE id=? LIMIT 1"),
            [id],
            |r| {
                Ok((
                    r.get::<_, Option<String>>(0)?.unwrap_or_default(),
                    r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                ))
            },
        )
        .optional()
        .db()?;
    Ok(pair.filter(|(a, b)| !a.is_empty() || !b.is_empty()))
}
fn set_sealed(c: &Connection, id: &str, slot: SealSlot, w: &str, t: &str) -> Result<()> {
    let (wc, tc) = slot.columns();
    let n = c
        .execute(
            &format!("UPDATE providerConnections SET {wc}=?,{tc}=?,updatedAt=? WHERE id=?"),
            params![w, t, now_utc(), id],
        )
        .db()?;
    if n == 0 {
        return Err(Error::NotFound(format!(
            "set connection sealed {id}/{}: no such connection",
            slot.as_str()
        )));
    }
    Ok(())
}
fn merge_old(c: &Connection, vault: &dyn Vault, id: &str, dst: &mut Obj) -> bool {
    let Ok(Some((wrapped, ciphertext))) = get_sealed(c, id, SealSlot::Secret) else {
        return true;
    };
    let Ok(raw) = vault.open(&wrapped, &ciphertext) else {
        return false;
    };
    let Some(old) = decode_object(&raw) else {
        return false;
    };
    for (key, value) in old {
        dst.entry(key).or_insert(value);
    }
    true
}
fn take_nested(data: &mut Obj, dst: &mut Obj) {
    if let Some(Value::Object(psd)) = data.get_mut("providerSpecificData") {
        for name in NESTED_FIELDS {
            if let Some(v) = nonempty(psd.get(*name)).map(|s| Value::String(s.to_owned())) {
                dst.insert(format!("{NESTED}{name}"), v);
                psd.remove(*name);
            }
        }
    }
}
/// Whether a connection `data` blob holds credentials that sealing would move out of it.
pub fn has_secrets(raw: &str) -> bool {
    let Some(d) = decode_object(raw) else {
        return false;
    };
    for slot in SealSlot::ALL {
        if slot.fields().iter().any(|k| nonempty(d.get(*k)).is_some()) {
            return true;
        }
    }
    if let Some(Value::Object(psd)) = d.get("providerSpecificData") {
        return NESTED_FIELDS
            .iter()
            .any(|k| nonempty(psd.get(*k)).is_some());
    }
    false
}
/// True when every plaintext credential of `original` is present, unchanged, in `reopened`.
fn secrets_survive(original: &Obj, reopened: &Obj) -> bool {
    let same = |a: Option<&Value>, b: Option<&Value>| nonempty(a).is_none() || a == b;
    let nested = |data: &'_ Obj, key: &str| {
        data.get("providerSpecificData")
            .and_then(|psd| psd.get(key))
            .cloned()
    };
    SealSlot::ALL
        .iter()
        .flat_map(|slot| slot.fields())
        .all(|key| same(original.get(*key), reopened.get(*key)))
        && NESTED_FIELDS.iter().all(|key| {
            same(
                nested(original, key).as_ref(),
                nested(reopened, key).as_ref(),
            )
        })
}
impl Repo {
    /// Attach encryption vault; `None` disables sealing.
    pub fn set_vault(&self, vault: Option<Arc<dyn Vault>>) {
        *self.vault.write() = vault;
    }
    /// Current vault if attached.
    pub fn vault(&self) -> Option<Arc<dyn Vault>> {
        self.vault.read().clone()
    }
    pub(crate) fn sealing_vault(&self) -> Option<Arc<dyn Vault>> {
        self.vault().filter(|v| v.enabled())
    }
    /// Read sealed pair for one connection slot.
    pub fn get_connection_sealed(
        &self,
        id: &str,
        slot: SealSlot,
    ) -> Result<Option<(String, String)>> {
        self.db().with(|c| get_sealed(c, id, slot))
    }
    /// Write sealed pair for one connection slot.
    pub fn set_connection_sealed(&self, id: &str, slot: SealSlot, w: &str, t: &str) -> Result<()> {
        self.db().with(|c| set_sealed(c, id, slot, w, t))
    }
    /// Prepare redacted data and sealed pairs without database writes.
    pub fn prepare_seal(&self, id: &str, data: &str) -> Result<PreparedSeal> {
        self.db().with(|c| self.prepare_seal_in(c, id, data))
    }
    pub(crate) fn prepare_seal_in(
        &self,
        c: &Connection,
        id: &str,
        data: &str,
    ) -> Result<PreparedSeal> {
        let mut out = PreparedSeal {
            data: data.into(),
            sealed: sealed_pairs_for(c, id),
        };
        let Some(vault) = self.sealing_vault() else {
            return Ok(out);
        };
        let Some(mut fields) = decode_object(data) else {
            return Ok(out);
        };
        if get_sealed(c, id, SealSlot::Secret)?.is_some_and(|(wrapped, ciphertext)| {
            vault
                .open(&wrapped, &ciphertext)
                .ok()
                .and_then(|raw| decode_object(&raw))
                .is_none()
        }) {
            return Ok(out);
        }
        let mut any = false;
        for slot in SealSlot::ALL {
            let mut payload = Obj::new();
            for name in slot.fields() {
                if let Some(v) = fields.get(*name).filter(|v| nonempty(Some(v)).is_some()) {
                    payload.insert((*name).into(), v.clone());
                }
            }
            if payload.is_empty() {
                continue;
            }
            if slot == SealSlot::Secret {
                take_nested(&mut fields, &mut payload);
                merge_old(c, vault.as_ref(), id, &mut payload);
            }
            let (w, t) = vault.seal(&serde_json::to_string(&payload)?).map_err(|e| {
                Error::Internal(format!(
                    "prepare seal connection {id}/{}: {e}",
                    slot.as_str()
                ))
            })?;
            out.sealed[slot.index() * 2] = w;
            out.sealed[slot.index() * 2 + 1] = t;
            for name in payload.keys().filter(|k| !k.starts_with(NESTED)) {
                fields.remove(name);
            }
            any = true;
        }
        let mut nested = Obj::new();
        take_nested(&mut fields, &mut nested);
        if !nested.is_empty() {
            if !merge_old(c, vault.as_ref(), id, &mut nested) {
                return Ok(out);
            }
            let (w, t) = vault.seal(&serde_json::to_string(&nested)?).map_err(|e| {
                Error::Internal(format!("prepare seal connection {id}/nested: {e}"))
            })?;
            out.sealed[0] = w;
            out.sealed[1] = t;
            any = true;
        }
        if any {
            out.data = serde_json::to_string(&fields)?
        }
        Ok(out)
    }
    pub(crate) fn seal_on_write(&self, c: &Connection, id: &str, data: &str) -> Result<String> {
        if self.sealing_vault().is_none() || data.is_empty() {
            return Ok(data.into());
        }
        let before = sealed_pairs_for(c, id);
        let prepared = self.prepare_seal_in(c, id, data)?;
        for slot in SealSlot::ALL {
            let i = slot.index() * 2;
            if prepared.sealed[i..i + 2] != before[i..i + 2] {
                set_sealed(c, id, slot, &prepared.sealed[i], &prepared.sealed[i + 1])?
            }
        }
        Ok(prepared.data)
    }
    /// Reinject credentials from sealed slots into data map.
    pub fn open_connection_data(&self, id: &str, data: &mut Obj, pairs: &SealedPairs) {
        let Some(vault) = self.vault() else { return };
        for slot in SealSlot::ALL {
            let i = slot.index() * 2;
            if pairs[i].is_empty() || pairs[i + 1].is_empty() {
                continue;
            }
            let Ok(raw) = vault.open(&pairs[i], &pairs[i + 1]) else {
                tracing::warn!(
                    conn = id,
                    slot = slot.as_str(),
                    "sealed credential could not be opened"
                );
                continue;
            };
            let Some(values) = decode_object(&raw) else {
                continue;
            };
            for (key, value) in values {
                if let Some(key) = key.strip_prefix(NESTED) {
                    let psd = data
                        .entry("providerSpecificData")
                        .or_insert_with(|| Value::Object(Obj::new()));
                    if let Value::Object(psd) = psd {
                        psd.insert(key.into(), value);
                    }
                } else {
                    data.insert(key, value);
                }
            }
        }
    }
    /// List rows still carrying whitelisted credentials in plaintext.
    pub fn list_connections_needing_seal(&self) -> Result<Vec<ConnectionSealCandidate>> {
        self.db().with(|c| {
            let mut s = c.prepare("SELECT id,data FROM providerConnections").db()?;
            let rows = s
                .query_map([], |r| {
                    Ok(ConnectionSealCandidate {
                        id: r.get(0)?,
                        data: r.get(1)?,
                    })
                })
                .db()?;
            let mut out = Vec::new();
            for row in rows {
                let row = row.db()?;
                if has_secrets(&row.data) {
                    out.push(row)
                }
            }
            Ok(out)
        })
    }
    /// Count fully sealed versus plaintext connection rows.
    pub fn vault_counts(&self) -> Result<(usize, usize)> {
        self.db().with(|c|{let mut s=c.prepare("SELECT data,secretCiphertext,tokenCiphertext,refreshCiphertext FROM providerConnections").db()?;let rows=s.query_map([],|r|Ok((r.get::<_,String>(0)?,r.get::<_,Option<String>>(1)?.unwrap_or_default(),r.get::<_,Option<String>>(2)?.unwrap_or_default(),r.get::<_,Option<String>>(3)?.unwrap_or_default()))).db()?;let(mut sealed,mut plain)=(0,0);for row in rows{let(d,a,b,c)=row.db()?;if [a,b,c].iter().any(|s|!s.is_empty())&&!has_secrets(&d){sealed+=1}else{plain+=1}}Ok((sealed,plain))})
    }
    /// Rewrap every stored DEK, retaining ciphertext and reporting failures.
    pub fn rewrap_connection_deks(
        &self,
        vault: &dyn Vault,
        key: &[u8],
    ) -> Result<(usize, Vec<String>)> {
        if !vault.enabled() {
            return Err(Error::Internal("vault is disabled".into()));
        }
        self.db().with(|c|{let mut s=c.prepare(&format!("SELECT id,{SEALED_COLUMNS} FROM providerConnections WHERE secretWrappedDEK<>'' OR tokenWrappedDEK<>'' OR refreshWrappedDEK<>''")).db()?;let rows=s.query_map([],|r|Ok((r.get::<_,String>(0)?,read_pairs(r,1)?))).db()?;let targets=rows.collect::<rusqlite::Result<Vec<_>>>().db()?;let(mut count,mut failures)=(0,Vec::new());for(id,pairs)in targets{for slot in SealSlot::ALL{let i=slot.index()*2;if pairs[i].is_empty(){continue}let label=format!("{id}/{}",slot.as_str());let Ok(w)=vault.rewrap(&pairs[i],key)else{failures.push(label);continue};if set_sealed(c,&id,slot,&w,&pairs[i+1]).is_err(){failures.push(label)}else{count+=1}}}Ok((count,failures))})
    }
    /// Back up the database, then seal each plaintext row in its own transaction.
    pub fn migrate_plaintext_credentials(&self, path: &Path) -> Result<SealResult> {
        if self.sealing_vault().is_none() {
            return Ok(SealResult::default());
        }
        let candidates = self.list_connections_needing_seal()?;
        if candidates.is_empty() {
            return Ok(SealResult::default());
        }
        if !path.as_os_str().is_empty() {
            let stamp = chrono::Utc::now().format("%Y%m%d-%H%M%S-%f");
            let target = path
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .join(format!("pre-vault-{stamp}.sqlite"));
            self.db().with(|conn| {
                conn.execute("VACUUM INTO ?", [target.to_string_lossy().as_ref()])
                    .map_err(|error| {
                        Error::Db(format!("vault backup into {}: {error}", target.display()))
                    })?;
                Ok(())
            })?;
        }

        let mut result = SealResult::default();
        for row in candidates {
            let migrated = self.db().with(|conn| {
                let tx = conn.unchecked_transaction().db()?;
                let before = sealed_pairs_for(&tx, &row.id);
                let prepared = self.prepare_seal_in(&tx, &row.id, &row.data)?;
                if prepared.data == row.data {
                    return Ok(false);
                }
                let original = decode_object(&row.data).unwrap_or_default();
                let mut reopened = decode_object(&prepared.data).unwrap_or_default();
                self.open_connection_data(&row.id, &mut reopened, &prepared.sealed);
                if !secrets_survive(&original, &reopened) {
                    return Err(Error::Internal(format!(
                        "sealed credentials did not round-trip for connection {}",
                        row.id
                    )));
                }
                for slot in SealSlot::ALL {
                    let i = slot.index() * 2;
                    if prepared.sealed[i..i + 2] != before[i..i + 2] {
                        set_sealed(&tx, &row.id, slot, &prepared.sealed[i], &prepared.sealed[i + 1])?;
                    }
                }
                let updated = tx
                    .execute(
                        "UPDATE providerConnections SET data=? WHERE id=? AND data=?",
                        params![prepared.data, row.id, row.data],
                    )
                    .db()?;
                if updated == 0 {
                    return Err(Error::Internal("connection changed during migration".into()));
                }
                tx.commit().db()?;
                Ok(true)
            });
            match migrated {
                Ok(true) => result.sealed += 1,
                Ok(false) => {
                    let reason = format!("{}: credentials could not be safely sealed", row.id);
                    tracing::warn!(connection = row.id, "{reason}");
                    result.skipped.push(reason);
                }
                Err(error) => {
                    tracing::warn!(connection = row.id, %error, "credential migration left row plaintext");
                    result.skipped.push(format!("{}: {error}", row.id));
                }
            }
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repo::fixtures;
    struct PlainVault;
    impl Vault for PlainVault {
        fn enabled(&self) -> bool {
            true
        }
        fn seal(&self, plaintext: &str) -> Result<(String, String)> {
            Ok(("wrapped".into(), plaintext.into()))
        }
        fn open(&self, _wrapped: &str, ciphertext: &str) -> Result<String> {
            Ok(ciphertext.into())
        }
        fn rewrap(&self, wrapped: &str, _key: &[u8]) -> Result<String> {
            Ok(format!("new-{wrapped}"))
        }
    }
    #[test]
    fn seal_preserves_unknown_data_and_hydrates_secret() {
        let (_file, repo) = fixtures::repo().expect("fixture database");
        repo.create_provider_connection("conn", "p", "apikey", "n", Some(1), &Obj::new())
            .expect("connection");
        repo.set_vault(Some(Arc::new(PlainVault)));
        let mut data = Obj::new();
        data.insert("apiKey".into(), Value::String("secret".into()));
        data.insert("extension".into(), Value::Bool(true));
        let prepared = repo
            .prepare_seal("conn", &serde_json::to_string(&data).expect("encode"))
            .expect("seal");
        assert!(!prepared.data.contains("secret"));
        assert!(prepared.data.contains("extension"));
        repo.set_connection_sealed(
            "conn",
            SealSlot::Secret,
            &prepared.sealed[0],
            &prepared.sealed[1],
        )
        .expect("store secret");
        assert_eq!(prepared.sealed[0], "wrapped");
        assert_eq!(
            serde_json::from_str::<Obj>(&prepared.sealed[1]).unwrap()["apiKey"],
            "secret"
        );
    }
}
