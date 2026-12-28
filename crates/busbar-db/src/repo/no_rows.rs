use rusqlite::Error;

pub fn is_no_rows(error: &Error) -> bool {
    matches!(error, Error::QueryReturnedNoRows)
}

pub fn is_no_rows_error(error: &(dyn std::error::Error + 'static)) -> bool {
    let mut current = Some(error);
    while let Some(source) = current {
        if source.downcast_ref::<Error>().is_some_and(is_no_rows) {
            return true;
        }
        current = source.source();
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_only_missing_rows() {
        assert!(is_no_rows(&Error::QueryReturnedNoRows));
        assert!(!is_no_rows(&Error::InvalidQuery));
    }
}
