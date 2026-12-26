use super::Repo;
use crate::{Result, SqlExt};

impl Repo {
    /// Reset quota against the latest ledger row without deleting history.
    pub fn reset_api_key_quota(&self, id: &str) -> Result<i64> {
        self.db().with(|conn| {
            let tx = conn.unchecked_transaction().db()?;
            let mark = tx
                .query_row("SELECT COALESCE(MAX(id),0) FROM usageHistory", [], |row| {
                    row.get::<_, i64>(0)
                })
                .db()?;
            let changed = tx
                .execute("UPDATE apiKeys SET quotaResetId=? WHERE id=?", (mark, id))
                .db()?;
            if changed == 0 {
                return Err(crate::Error::NotFound("api key not found".into()));
            }
            tx.execute("DELETE FROM usageLedgerCarryover WHERE keyId=?", [id])
                .db()?;
            tx.commit().db()?;
            Ok(mark)
        })
    }
}
