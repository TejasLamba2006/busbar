use super::Repo;
use crate::{Error, Result, SqlExt};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::Map;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct File {
    pub id: String,
    pub filename: String,
    pub bytes: i64,
    pub purpose: String,
    pub created_at: i64,
    #[serde(skip)]
    pub content: Vec<u8>,
    #[serde(flatten)]
    pub extra: Map<String, serde_json::Value>,
}

impl Repo {
    pub fn save_file(&self, file: &File) -> Result<()> {
        self.db().with(|conn| {
            conn.execute("INSERT INTO files(id,filename,bytes,purpose,created_at,content) VALUES(?,?,?,?,?,?)", rusqlite::params![file.id, file.filename, file.bytes, file.purpose, file.created_at, file.content]).db()?;
            Ok(())
        })
    }

    pub fn get_file(&self, id: &str) -> Result<File> {
        self.db().with(|conn| {
            conn.query_row(
                "SELECT id,filename,bytes,purpose,created_at FROM files WHERE id=?",
                [id],
                |row| {
                    Ok(File {
                        id: row.get(0)?,
                        filename: row.get(1)?,
                        bytes: row.get(2)?,
                        purpose: row.get(3)?,
                        created_at: row.get(4)?,
                        content: Vec::new(),
                        extra: Map::new(),
                    })
                },
            )
            .optional()
            .db()?
            .ok_or_else(|| Error::NotFound("file not found".into()))
        })
    }

    pub fn get_file_content(&self, id: &str) -> Result<Vec<u8>> {
        self.db().with(|conn| {
            conn.query_row("SELECT content FROM files WHERE id=?", [id], |row| {
                row.get(0)
            })
            .optional()
            .db()?
            .ok_or_else(|| Error::NotFound("file not found".into()))
        })
    }

    pub fn list_files(&self, purpose: &str) -> Result<Vec<File>> {
        self.db().with(|conn| {
            let sql = if purpose.is_empty() { "SELECT id,filename,bytes,purpose,created_at FROM files ORDER BY created_at DESC" } else { "SELECT id,filename,bytes,purpose,created_at FROM files WHERE purpose=? ORDER BY created_at DESC" };
            let mut stmt = conn.prepare(sql).db()?;
            let map_row = |row: &rusqlite::Row<'_>| Ok(File { id: row.get(0)?, filename: row.get(1)?, bytes: row.get(2)?, purpose: row.get(3)?, created_at: row.get(4)?, content: Vec::new(), extra: Map::new() });
            let rows = if purpose.is_empty() { stmt.query_map([], map_row).db()? } else { stmt.query_map([purpose], map_row).db()? };
            rows.collect::<rusqlite::Result<Vec<_>>>().db()
        })
    }

    pub fn delete_file(&self, id: &str) -> Result<()> {
        self.db().with(|conn| {
            let changed = conn.execute("DELETE FROM files WHERE id=?", [id]).db()?;
            if changed == 0 {
                return Err(Error::NotFound("file not found".into()));
            }
            Ok(())
        })
    }
}
