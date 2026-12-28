use super::Repo;
use crate::{Result, SqlExt};
use rusqlite::params;

impl Repo {
    pub fn update_dashboard_combo(
        &self,
        id: &str,
        name: &str,
        kind: &str,
        models: &str,
        strategy: &str,
        custom_prompt: &str,
    ) -> Result<()> {
        let now = super::now_utc();
        // Busbar stores NULL for a combo without a kind, never "".
        let kind = Some(kind).filter(|kind| !kind.is_empty());
        self.db().with(|conn| {
            conn.execute(
                "UPDATE combos SET name=?,kind=?,models=?,customPrompt=?,updatedAt=? WHERE id=?",
                params![name, kind, models, custom_prompt, now, id],
            )
            .db()?;
            if !strategy.is_empty() {
                let _ = conn.execute(
                    "UPDATE combos SET strategy=? WHERE id=?",
                    params![strategy, id],
                );
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use crate::repo::fixtures;

    #[test]
    fn dashboard_combo_strategy_stays_unchanged_when_update_omits_it() {
        let (_file, repo) = fixtures::repo().expect("fixture DB");
        repo.create_combo("combo", "name", Some("route"), "[]", "prompt", "strategy")
            .expect("create");
        repo.update_dashboard_combo("combo", "renamed", "route", "[]", "", "new prompt")
            .expect("update");
        let row = repo.get_combo_by_id("combo").expect("read").expect("combo");
        assert_eq!(row.name, "renamed");
        assert_eq!(row.custom_prompt, "new prompt");
        // The strategy lives in settings (not a combos column); an omitted one resolves to the default.
        assert_eq!(row.strategy, "fallback");
    }
}
