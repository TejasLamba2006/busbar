use chrono::{SubsecRound, TimeZone, Utc};
use busbar_policy::semanticcache::{format_stored_at, parse_stored_at};

// go: internal/semanticcache/key_test.go::TestStoredAtFormat_SecondPrecisionWouldNeverExpire
#[test]
fn stored_at_format_keeps_subsecond_order() {
    let old =
        Utc.with_ymd_and_hms(2026, 10, 7, 15, 4, 5).unwrap() + chrono::Duration::milliseconds(100);
    let cutoff = old + chrono::Duration::milliseconds(50);
    assert!(format_stored_at(old) < format_stored_at(cutoff));
}

// go: internal/semanticcache/key_test.go::TestParseStoredAt_ReadsBothFormats
#[test]
fn parses_current_legacy_and_invalid_timestamps() {
    let expected = Utc.with_ymd_and_hms(2026, 10, 7, 15, 4, 5).unwrap()
        + chrono::Duration::nanoseconds(123_456_789);
    assert_eq!(parse_stored_at(&format_stored_at(expected)), Some(expected));
    assert_eq!(
        parse_stored_at("2026-10-07T15:04:05Z"),
        Some(expected.trunc_subsecs(0))
    );
    assert_eq!(parse_stored_at("not a timestamp"), None);
}
