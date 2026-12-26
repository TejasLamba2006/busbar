use super::{Combo, Repo};
use crate::{Result, SqlExt};

impl Repo {
    pub fn get_combos_for_dashboard(&self) -> Result<Vec<Combo>> {
        self.db().with(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id,name,kind,models,'',COALESCE(matchRules,''),customPrompt,createdAt,updatedAt FROM combos ORDER BY createdAt ASC",
            ).db()?;
            let rows = stmt.query_map([], |row| {
                Ok(Combo {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    kind: row.get(2)?,
                    models: row.get(3)?,
                    strategy: row.get(4)?,
                    match_rules: row.get(5)?,
                    custom_prompt: row.get(6)?,
                    auto_members: Vec::new(),
                    created_at: row.get(7)?,
                    updated_at: row.get(8)?,
                    extra: Default::default(),
                })
            }).db()?;
            rows.collect::<rusqlite::Result<Vec<_>>>().db()
        })
        .map(|combos| self.resolve_combos(combos))
    }
}
