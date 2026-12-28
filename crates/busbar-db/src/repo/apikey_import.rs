use super::{ApiKey, Repo, api_key_lookup_hash, hash_api_key, now_utc, verify_api_key};
use crate::{Error, Result, SqlExt};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::sync::LazyLock;

static IMPORT_KEY_PATTERN: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^sk-[A-Za-z0-9_-]{29,253}$").expect("static regex"));

#[derive(Clone, Debug, Default)]
pub struct ImportApiKeyParams {
    pub id: String,
    pub key: String,
    pub name: String,
    pub machine_id: String,
    pub note: String,
    pub allowed_models: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ImportApiKeyResult {
    pub created: bool,
    pub key: ApiKey,
}

impl Repo {
    /// Import a valid API key as a hashed row; explicit-ID retries are idempotent.
    pub fn import_api_key(&self, p: ImportApiKeyParams) -> Result<ImportApiKeyResult> {
        if !IMPORT_KEY_PATTERN.is_match(&p.key) {
            return Err(Error::BadRequest(
                "api key import invalid: malformed key".into(),
            ));
        }
        if !p.id.is_empty() && uuid::Uuid::parse_str(&p.id).is_err() {
            return Err(Error::BadRequest(
                "api key import invalid: id must be UUID".into(),
            ));
        }
        let id = if p.id.is_empty() {
            uuid::Uuid::new_v4().to_string()
        } else {
            p.id.clone()
        };
        self.db().with(|c| {
            let tx=c.unchecked_transaction().db()?;
            let existing:Option<(String,Option<String>,Option<String>)>=tx.query_row("SELECT key,keyHash,lookupHash FROM apiKeys WHERE id=?",[&id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional().db()?;
            if let Some((stored,hash,lookup))=existing {
                let matches=if let Some(hash)=hash.filter(|v|!v.is_empty()){verify_api_key(&p.key,&hash)}else if stored==p.key{true}else{lookup.as_deref()==Some(api_key_lookup_hash(&p.key).as_str())};
                if !matches{return Err(Error::Conflict("api key import conflict: ID already has different key".into()));}
                let key=load_key_by_id(&tx,&id)?;
                tx.commit().db()?;
                return Ok(ImportApiKeyResult{created:false,key});
            }
            let lookup=api_key_lookup_hash(&p.key);
            let duplicate:Option<String>=tx.query_row("SELECT id FROM apiKeys WHERE key=? OR lookupHash=? LIMIT 1",params![p.key,lookup],|r|r.get(0)).optional().db()?;
            if duplicate.is_some(){return Err(Error::Conflict("api key import conflict: key already exists".into()));}
            let hash=hash_api_key(&p.key)?;
            let display=mask_key(&p.key);
            let now=now_utc();
            tx.execute("INSERT INTO apiKeys(id,key,name,note,machineId,isActive,createdAt,keyHash,lookupHash,keyDisplay) VALUES(?,?,?,?,?,1,?,?,?,?)",params![id,format!("\0argon2id:{lookup}"),nonempty(&p.name),nonempty(&p.note),nonempty(&p.machine_id),now,hash,lookup,display]).db()?;
            let mut seen=std::collections::HashSet::new();
            for model in &p.allowed_models {let model=model.trim();if !model.is_empty()&&seen.insert(model.to_owned()){tx.execute("INSERT INTO api_key_model_access(api_key_id,model,created_at) VALUES(?,?,?)",params![id,model,now]).db()?;}}
            let key=load_key_by_id(&tx,&id)?;
            tx.commit().db()?;
            Ok(ImportApiKeyResult{created:true,key})
        })
    }
}

fn nonempty(value: &str) -> Option<&str> {
    (!value.is_empty()).then_some(value)
}

fn mask_key(key: &str) -> String {
    let chars = key.chars().collect::<Vec<_>>();
    if chars.len() <= 12 {
        return "***".into();
    }
    chars[..4].iter().collect::<String>()
        + &"•".repeat(chars.len() - 8)
        + &chars[chars.len() - 4..].iter().collect::<String>()
}

fn load_key_by_id(conn: &rusqlite::Connection, id: &str) -> Result<ApiKey> {
    let columns = conn
        .prepare("SELECT * FROM apiKeys")
        .db()?
        .column_names()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    conn.query_row("SELECT * FROM apiKeys WHERE id=?", [id], |row| {
        super::apikeys::read_key(row, &columns)
    })
    .db()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repo::{fixtures, is_hashed_api_key};

    #[test]
    fn import_hashes_secret_and_is_idempotent_by_explicit_id() {
        let (_file, repo) = fixtures::repo().expect("schema fixture");
        let p = ImportApiKeyParams {
            id: "123e4567-e89b-12d3-a456-426614174000".into(),
            key: "sk-importtest-0123456789abcdef01".into(),
            name: "imported".into(),
            allowed_models: vec![" model ".into(), "model".into()],
            ..Default::default()
        };
        let result = repo.import_api_key(p.clone()).expect("import");
        assert!(result.created);
        assert!(is_hashed_api_key(&result.key.key));
        assert!(verify_api_key(
            &p.key,
            result.key.key_hash.as_deref().expect("hash")
        ));
        assert_eq!(
            repo.get_allowed_models(&result.key.id).expect("allowlist"),
            ["model"]
        );
        assert!(!repo.import_api_key(p).expect("retry").created);
    }

    #[test]
    fn import_rejects_malformed_and_duplicate_keys() {
        let (_file, repo) = fixtures::repo().expect("schema fixture");
        let invalid = ImportApiKeyParams {
            key: "bad".into(),
            ..Default::default()
        };
        assert!(matches!(
            repo.import_api_key(invalid),
            Err(Error::BadRequest(_))
        ));
    }
}
