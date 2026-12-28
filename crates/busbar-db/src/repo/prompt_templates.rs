use super::{Repo, now_utc};
use crate::{Error, Result, SqlExt};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptTemplateRow {
    pub id: i64,
    pub slug: String,
    pub version: i64,
    pub content: String,
    pub content_hash: String,
    pub variables: Vec<String>,
    pub description: Option<String>,
    pub is_active: bool,
    pub created_at: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptTemplateSummary {
    pub slug: String,
    pub active_version: i64,
    pub total_versions: i64,
}

impl Repo {
    pub fn save_prompt_template(
        &self,
        slug: &str,
        content: &str,
        variables: &[String],
        description: Option<&str>,
    ) -> Result<PromptTemplateRow> {
        if slug.is_empty() || content.is_empty() {
            return Err(Error::BadRequest("slug and content are required".into()));
        }
        let hash = hex::encode(Sha256::digest(content.as_bytes()));
        let vars = if variables.is_empty() {
            None
        } else {
            Some(serde_json::to_string(variables)?)
        };
        self.db().with(|conn| {
            let tx = conn.unchecked_transaction().db()?;
            if let Some(row) = query_template(&tx, "SELECT id,slug,version,content,contentHash,variables,description,isActive,createdAt FROM prompt_templates WHERE slug=? AND contentHash=? LIMIT 1", rusqlite::params![slug, hash])? {
                tx.commit().db()?;
                return Ok(row);
            }
            tx.execute("UPDATE prompt_templates SET isActive=0 WHERE slug=? AND isActive=1", [slug]).db()?;
            let version: i64 = tx.query_row("SELECT COALESCE(MAX(version),0)+1 FROM prompt_templates WHERE slug=?", [slug], |row| row.get(0)).db()?;
            let now = now_utc();
            tx.execute("INSERT INTO prompt_templates(slug,version,content,contentHash,variables,description,isActive,createdAt) VALUES(?,?,?,?,?,?,1,?)", rusqlite::params![slug,version,content,hash,vars,description,now]).db()?;
            let row = query_template(&tx, "SELECT id,slug,version,content,contentHash,variables,description,isActive,createdAt FROM prompt_templates WHERE slug=? AND version=?", rusqlite::params![slug,version])?.ok_or_else(|| Error::Internal("inserted template missing".into()))?;
            tx.commit().db()?;
            Ok(row)
        })
    }

    pub fn get_active_prompt_template(&self, slug: &str) -> Result<Option<PromptTemplateRow>> {
        self.query_prompt_template("SELECT id,slug,version,content,contentHash,variables,description,isActive,createdAt FROM prompt_templates WHERE slug=? AND isActive=1 LIMIT 1", [slug])
    }

    pub fn get_prompt_template_version(
        &self,
        slug: &str,
        version: i64,
    ) -> Result<Option<PromptTemplateRow>> {
        self.query_prompt_template("SELECT id,slug,version,content,contentHash,variables,description,isActive,createdAt FROM prompt_templates WHERE slug=? AND version=? LIMIT 1", rusqlite::params![slug,version])
    }

    pub fn list_prompt_template_versions(&self, slug: &str) -> Result<Vec<PromptTemplateRow>> {
        self.db().with(|conn| {
            let mut stmt = conn.prepare("SELECT id,slug,version,content,contentHash,variables,description,isActive,createdAt FROM prompt_templates WHERE slug=? ORDER BY version DESC").db()?;
            let rows = stmt.query_map([slug], scan_template).db()?;
            rows.collect::<rusqlite::Result<Vec<_>>>().db()
        })
    }

    pub fn list_prompt_templates(&self) -> Result<Vec<PromptTemplateSummary>> {
        self.db().with(|conn| {
            let mut stmt = conn.prepare("SELECT slug,MAX(CASE WHEN isActive THEN version ELSE 0 END),COUNT(*) FROM prompt_templates GROUP BY slug ORDER BY slug").db()?;
            let rows = stmt.query_map([], |row| Ok(PromptTemplateSummary { slug: row.get(0)?, active_version: row.get(1)?, total_versions: row.get(2)? })).db()?;
            rows.collect::<rusqlite::Result<Vec<_>>>().db()
        })
    }

    pub fn rollback_prompt_template(&self, slug: &str, version: i64) -> Result<PromptTemplateRow> {
        self.db().with(|conn| {
            let tx = conn.unchecked_transaction().db()?;
            let Some(mut target) = query_template(&tx, "SELECT id,slug,version,content,contentHash,variables,description,isActive,createdAt FROM prompt_templates WHERE slug=? AND version=?", rusqlite::params![slug,version])? else {
                return Err(Error::NotFound(format!("prompt template {slug} version {version} not found")));
            };
            tx.execute("UPDATE prompt_templates SET isActive=0 WHERE slug=?", [slug]).db()?;
            tx.execute("UPDATE prompt_templates SET isActive=1 WHERE slug=? AND version=?", rusqlite::params![slug,version]).db()?;
            tx.commit().db()?;
            target.is_active = true;
            Ok(target)
        })
    }

    fn query_prompt_template(
        &self,
        query: &str,
        args: impl rusqlite::Params,
    ) -> Result<Option<PromptTemplateRow>> {
        self.db()
            .with(|conn| conn.query_row(query, args, scan_template).optional().db())
    }
}

fn query_template(
    conn: &rusqlite::Connection,
    query: &str,
    args: impl rusqlite::Params,
) -> Result<Option<PromptTemplateRow>> {
    conn.query_row(query, args, scan_template).optional().db()
}

fn scan_template(row: &rusqlite::Row<'_>) -> rusqlite::Result<PromptTemplateRow> {
    let raw_variables: Option<String> = row.get(5)?;
    Ok(PromptTemplateRow {
        id: row.get(0)?,
        slug: row.get(1)?,
        version: row.get(2)?,
        content: row.get(3)?,
        content_hash: row.get(4)?,
        variables: raw_variables
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default(),
        description: row.get(6)?,
        is_active: row.get(7)?,
        created_at: row.get(8)?,
    })
}

#[cfg(test)]
mod tests {
    use crate::repo::fixtures;

    #[test]
    fn versions_dedupe_and_rollback() {
        let (_file, repo) = fixtures::repo().expect("repo");
        let first = repo
            .save_prompt_template("main", "one", &["name".into()], None)
            .expect("first");
        assert_eq!(
            repo.save_prompt_template("main", "one", &[], None)
                .expect("dedupe")
                .id,
            first.id
        );
        repo.save_prompt_template("main", "two", &[], None)
            .expect("second");
        let old = repo.rollback_prompt_template("main", 1).expect("rollback");
        assert!(old.is_active);
        assert_eq!(
            repo.get_active_prompt_template("main")
                .expect("active")
                .expect("row")
                .content,
            "one"
        );
    }
}
