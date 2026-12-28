use rusqlite::{OptionalExtension, params};

use super::{Repo, now_utc};
use crate::{Error, Result, SqlExt};

/// API-key policy snapshot persisted independently of keys.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyTemplate {
    pub id: String,
    pub name: String,
    pub description: String,
    pub policy: String,
    pub source_key_id: String,
    pub created_at: String,
    pub updated_at: String,
}

impl Repo {
    /// Add a template; names compare case-insensitively.
    pub fn create_key_template(&self, template: &KeyTemplate) -> Result<()> {
        let now = now_utc();
        self.db().with(|conn| {
            let exists: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM key_templates WHERE lower(name)=lower(?) AND id<>?)", params![template.name, template.id], |row| row.get(0)).db()?;
            if exists { return Err(Error::Conflict("key templates: name already exists".into())); }
            conn.execute("INSERT INTO key_templates(id,name,description,policy,source_key_id,created_at,updated_at) VALUES(?,?,?,?,?,?,?)", params![template.id, template.name, template.description, template.policy, template.source_key_id, now, now]).db()?;
            Ok(())
        })
    }

    /// Fetch a template by ID.
    pub fn get_key_template(&self, id: &str) -> Result<Option<KeyTemplate>> {
        self.db().with(|conn| conn.query_row("SELECT id,name,description,policy,source_key_id,created_at,updated_at FROM key_templates WHERE id=?", [id], read_template).optional().db())
    }

    /// List templates by case-insensitive name.
    pub fn list_key_templates(&self) -> Result<Vec<KeyTemplate>> {
        self.db().with(|conn| {
            let mut stmt=conn.prepare("SELECT id,name,description,policy,source_key_id,created_at,updated_at FROM key_templates ORDER BY lower(name),id").db()?;
            let rows=stmt.query_map([], read_template).db()?;
            rows.collect::<rusqlite::Result<Vec<_>>>().db()
        })
    }
}

fn read_template(row: &rusqlite::Row<'_>) -> rusqlite::Result<KeyTemplate> {
    Ok(KeyTemplate {
        id: row.get(0)?,
        name: row.get(1)?,
        description: row.get(2)?,
        policy: row.get(3)?,
        source_key_id: row.get(4)?,
        created_at: row.get(5)?,
        updated_at: row.get(6)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repo::fixtures;

    #[test]
    fn template_name_uniqueness_is_case_insensitive_and_lists_in_name_order() {
        let (_file, repo) = fixtures::repo().expect("schema fixture");
        for (id, name) in [("b", "Zulu"), ("a", "alpha")] {
            repo.create_key_template(&KeyTemplate {
                id: id.into(),
                name: name.into(),
                description: String::new(),
                policy: "{}".into(),
                source_key_id: String::new(),
                created_at: String::new(),
                updated_at: String::new(),
            })
            .expect("insert template");
        }
        let err = repo
            .create_key_template(&KeyTemplate {
                id: "c".into(),
                name: "ALPHA".into(),
                description: String::new(),
                policy: "{}".into(),
                source_key_id: String::new(),
                created_at: String::new(),
                updated_at: String::new(),
            })
            .expect_err("case-insensitive conflict");
        assert!(matches!(err, Error::Conflict(_)));
        assert_eq!(
            repo.list_key_templates()
                .expect("list")
                .iter()
                .map(|t| t.id.as_str())
                .collect::<Vec<_>>(),
            ["a", "b"]
        );
        assert!(
            repo.get_key_template("missing")
                .expect("missing template")
                .is_none()
        );
    }
}
