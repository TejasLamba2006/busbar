use busbar_db::{Db, repo::Repo, schema, settings::parse_settings};
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("db1-settings.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

// go: internal/db/combo_attempt_cap_test.go::TestParseSettingsReadsComboMemberAttemptCap
#[test]
fn parse_settings_reads_combo_member_attempt_cap() {
    for (raw, expected) in [
        (r#"{"comboMemberAttemptCap":3}"#, 3),
        ("{}", 0),
        (r#"{"comboMemberAttemptCap":-2}"#, 0),
        (
            r#"{"comboMemberAttemptCap":3,"providerOverrides":{"groq":{"comboMemberAttemptCap":0}}}"#,
            3,
        ),
    ] {
        let settings = parse_settings(raw).expect("parse readable settings");
        assert_eq!(settings.combo_member_attempt_cap, expected);
    }
    let settings = parse_settings(r#"{"providerOverrides":{"groq":{"comboMemberAttemptCap":0}}}"#)
        .expect("parse provider override");
    assert_eq!(
        settings.provider_overrides["groq"].combo_member_attempt_cap,
        Some(0)
    );
}

// go: internal/db/no_rows_test.go::TestIsNoRowsMatchesWrappedSentinel
#[test]
fn is_no_rows_matches_wrapped_sentinel() {
    use std::error::Error;
    #[derive(Debug)]
    struct Context(rusqlite::Error);
    impl std::fmt::Display for Context {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "lookup combo: {}", self.0)
        }
    }
    impl Error for Context {
        fn source(&self) -> Option<&(dyn Error + 'static)> {
            Some(&self.0)
        }
    }

    let missing = rusqlite::Error::QueryReturnedNoRows;
    let wrapped = Context(missing);
    assert!(busbar_db::repo::is_no_rows_error(&wrapped));
    assert!(!busbar_db::repo::is_no_rows(&rusqlite::Error::InvalidQuery));
}

// go: internal/db/no_rows_test.go::TestGetComboByNameForRequestWrappedNoRowsReturnsNil
#[test]
fn missing_combo_by_name_returns_none() {
    let (_dir, repo) = setup();
    assert!(
        repo.get_combo_by_name("missing-combo")
            .expect("missing combo")
            .is_none()
    );
}
