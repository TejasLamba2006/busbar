use tempfile::NamedTempFile;

use super::Repo;
use crate::{Db, Result};

/// Build per-repository tables over a temporary SQLite file.
pub(crate) fn repo() -> Result<(NamedTempFile, Repo)> {
    let file = NamedTempFile::new()?;
    let db = Db::open(file.path())?;
    crate::schema::ensure_core_schema(&db)?;
    Ok((file, Repo::new(db)))
}
