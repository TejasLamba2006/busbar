use crate::Error;

/// Convert query-not-found to `None` at the repository boundary.
pub fn optional_row<T>(result: rusqlite::Result<T>) -> rusqlite::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(error) => Err(error),
    }
}

/// Wrap database context without losing the original cause's readable text.
pub fn database_error(context: &str, error: rusqlite::Error) -> Error {
    Error::Db(format!("{context}: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn optional_row_preserves_found_absent_and_failure_states() {
        assert_eq!(optional_row(Ok(7)).expect("row"), Some(7));
        assert_eq!(
            optional_row::<i32>(Err(rusqlite::Error::QueryReturnedNoRows)).expect("missing"),
            None
        );
        assert!(optional_row::<i32>(Err(rusqlite::Error::InvalidQuery)).is_err());
    }
}
