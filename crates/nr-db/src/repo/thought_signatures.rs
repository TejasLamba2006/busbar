use super::{Repo, now_utc};
use crate::{Result, SqlExt};
use chrono::{DateTime, SecondsFormat, Utc};
use rusqlite::OptionalExtension;

#[derive(Clone, Debug)]
pub struct ThoughtSignatureRow {
    pub key: String,
    pub signature: String,
    pub family: String,
    pub expires_at: DateTime<Utc>,
}

impl Repo {
    pub fn save_thought_signature(
        &self,
        key: &str,
        signature: &str,
        family: &str,
        expires_at: DateTime<Utc>,
    ) -> Result<()> {
        if key.is_empty() || signature.is_empty() {
            return Err(crate::Error::BadRequest(
                "key and signature are required".into(),
            ));
        }
        self.db().with(|conn| {
            conn.execute("INSERT INTO thoughtSignatures(key,signature,family,expiresAt,updatedAt) VALUES(?,?,?,?,?) ON CONFLICT(key) DO UPDATE SET signature=excluded.signature,family=excluded.family,expiresAt=excluded.expiresAt,updatedAt=excluded.updatedAt", rusqlite::params![key,signature,family,expires_at.to_rfc3339_opts(SecondsFormat::Secs,true),now_utc()]).db()?;
            Ok(())
        })
    }

    pub fn get_thought_signature(&self, key: &str) -> Result<Option<ThoughtSignatureRow>> {
        let now = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true);
        self.db().with(|conn| {
            let row = conn.query_row("SELECT key,signature,family,expiresAt FROM thoughtSignatures WHERE key=? AND expiresAt>? LIMIT 1", rusqlite::params![key,now], |row| Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?,row.get::<_,String>(2)?,row.get::<_,String>(3)?))).optional().db()?;
            row.map(|(key,signature,family,expires)| DateTime::parse_from_rfc3339(&expires).map(|parsed| ThoughtSignatureRow { key,signature,family,expires_at: parsed.with_timezone(&Utc) }).map_err(|error| crate::Error::Db(error.to_string()))).transpose()
        })
    }

    pub fn load_thought_signatures(&self, limit: usize) -> Result<Vec<ThoughtSignatureRow>> {
        let limit = if limit == 0 { 2000 } else { limit };
        let now = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true);
        self.db().with(|conn| {
            let mut stmt = conn
                .prepare("SELECT key,signature,family,expiresAt FROM thoughtSignatures WHERE expiresAt>? ORDER BY updatedAt DESC,key DESC LIMIT ?")
                .db()?;
            let rows = stmt
                .query_map(
                    rusqlite::params![now, i64::try_from(limit).unwrap_or(i64::MAX)],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, String>(2)?,
                            row.get::<_, String>(3)?,
                        ))
                    },
                )
                .db()?
                .collect::<rusqlite::Result<Vec<_>>>()
                .db()?;
            rows.into_iter()
                .map(|(key, signature, family, expires)| {
                    let expires_at = DateTime::parse_from_rfc3339(&expires)
                        .map_err(|error| crate::Error::Db(error.to_string()))?
                        .with_timezone(&Utc);
                    Ok(ThoughtSignatureRow { key, signature, family, expires_at })
                })
                .collect()
        })
    }

    pub fn trim_thought_signatures(&self, keep: usize) -> Result<u64> {
        self.db().with(|conn| Ok(conn.execute("DELETE FROM thoughtSignatures WHERE key IN (SELECT key FROM thoughtSignatures ORDER BY updatedAt DESC,key DESC LIMIT -1 OFFSET ?)",[i64::try_from(keep).unwrap_or(i64::MAX)]).db()? as u64))
    }

    pub fn prune_thought_signatures(&self, now: DateTime<Utc>) -> Result<u64> {
        self.db().with(|conn| {
            Ok(conn
                .execute(
                    "DELETE FROM thoughtSignatures WHERE expiresAt<=?",
                    [now.to_rfc3339_opts(SecondsFormat::Secs, true)],
                )
                .db()? as u64)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repo::fixtures;
    use chrono::Duration;

    #[test]
    fn signature_round_trip_and_expiry() {
        let (_file, repo) = fixtures::repo().expect("repo");
        repo.save_thought_signature("key", "sig", "gemini", Utc::now() + Duration::minutes(1))
            .expect("save");
        assert_eq!(
            repo.get_thought_signature("key")
                .expect("get")
                .expect("row")
                .signature,
            "sig"
        );
        assert_eq!(
            repo.prune_thought_signatures(Utc::now() + Duration::minutes(2))
                .expect("prune"),
            1
        );
        assert!(
            repo.get_thought_signature("key")
                .expect("expired")
                .is_none()
        );
    }
}
