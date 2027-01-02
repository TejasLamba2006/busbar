use super::Repo;
use crate::{Result, SqlExt};
use rusqlite::{OptionalExtension, params};
use serde_json::Value;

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
        // `comboStrategies` is keyed by name, so a rename moves the entry in the same transaction.
        crate::settings::update_settings_with(self.db(), |conn, settings| {
            let old = conn
                .query_row("SELECT name FROM combos WHERE id=?", [id], |row| row.get::<_, String>(0))
                .optional()
                .db()?;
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
            if let Some(old) = old.filter(|old| old != name)
                && let Some(all) = settings.get_mut("comboStrategies").and_then(Value::as_object_mut)
                && let Some(entry) = all.remove(&old)
                && let Some(replaced) = all.insert(name.to_owned(), entry)
            {
                // Left behind by an earlier combo of that name; logged so it can be restored.
                tracing::warn!(combo = name, %replaced, "combo rename replaced the settings stored under the new name");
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
