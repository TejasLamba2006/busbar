use http::{HeaderMap, HeaderName};
use busbar_resilience::headerquota::{self, HeaderQuotaNames, Snapshot};
use std::time::{Duration, UNIX_EPOCH};

fn names() -> HeaderQuotaNames {
    HeaderQuotaNames {
        limit: "x-quota-limit".into(),
        used: "x-quota-used".into(),
        remaining: "x-quota-remaining".into(),
        reset: "x-quota-reset".into(),
    }
}
fn headers(values: &[(&str, &str)]) -> HeaderMap {
    let mut result = HeaderMap::new();
    for (name, value) in values {
        result.insert(
            HeaderName::from_bytes(name.as_bytes()).unwrap(),
            value.parse().unwrap(),
        );
    }
    result
}
fn now() -> std::time::SystemTime {
    UNIX_EPOCH + Duration::from_secs(1_795_000_000)
}

// go: internal/headerquota/headerquota_test.go::TestParseCompleteSet
#[test]
fn go_parse_complete_set() {
    let parsed = headerquota::parse(
        &headers(&[
            ("x-quota-limit", "100000000"),
            ("x-quota-used", "37412880"),
            ("x-quota-remaining", "62587120"),
            ("x-quota-reset", "1795910400"),
        ]),
        &names(),
        &Snapshot::default(),
        now(),
    )
    .unwrap();
    assert_eq!((parsed.total, parsed.used), (100000000.0, 37412880.0));
    assert_eq!(parsed.reset_at, "2026-11-29T00:00:00Z");
    assert_eq!(parsed.updated_at, now());
}

// go: internal/headerquota/headerquota_test.go::TestParsePartialSetKeepsWhatWasThere
#[test]
fn go_parse_partial_set_keeps_what_was_there() {
    let previous = Snapshot {
        used: 40.0,
        total: 100.0,
        has_used: true,
        has_total: true,
        reset_at: "2026-12-11T00:00:00Z".into(),
        updated_at: now(),
    };
    let partial = headerquota::parse(
        &headers(&[("x-quota-used", "55")]),
        &names(),
        &previous,
        now(),
    )
    .unwrap();
    assert_eq!((partial.used, partial.total), (55.0, 100.0));
    assert_eq!(partial.reset_at, previous.reset_at);
    let reset = headerquota::parse(
        &headers(&[("x-quota-reset", &previous.reset_at)]),
        &names(),
        &previous,
        now(),
    )
    .unwrap();
    assert_eq!((reset.used, reset.total), (previous.used, previous.total));
}

// go: internal/headerquota/headerquota_test.go::TestParseNewWindowDropsOldCounters
#[test]
fn go_parse_new_window_drops_old_counters() {
    let previous = Snapshot {
        used: 99.0,
        total: 100.0,
        has_used: true,
        has_total: true,
        reset_at: "2026-12-10T00:00:00Z".into(),
        updated_at: now(),
    };
    let rollover = headerquota::parse(
        &headers(&[("x-quota-reset", "1795910400")]),
        &names(),
        &previous,
        now(),
    )
    .unwrap();
    assert!(!rollover.has_used && !rollover.has_total);
    let same = headerquota::parse(
        &headers(&[("x-quota-reset", &previous.reset_at)]),
        &names(),
        &previous,
        now(),
    )
    .unwrap();
    assert_eq!((same.used, same.total), (previous.used, previous.total));
}

// go: internal/headerquota/headerquota_test.go::TestParseMalformedValuesAreIgnored
#[test]
fn go_parse_malformed_values_are_ignored() {
    for value in ["abc", "-5", "NaN", "Inf", " "] {
        assert!(
            headerquota::parse(
                &headers(&[("x-quota-limit", value)]),
                &names(),
                &Snapshot::default(),
                now()
            )
            .is_none()
        );
    }
    assert!(
        headerquota::parse(
            &headers(&[("x-quota-reset", "not-a-date")]),
            &names(),
            &Snapshot::default(),
            now()
        )
        .is_none()
    );
}

// go: internal/headerquota/headerquota_test.go::TestParseUsedAndRemainingWithoutLimit
#[test]
fn go_parse_used_and_remaining_without_limit() {
    let parsed = headerquota::parse(
        &headers(&[("x-quota-used", "40"), ("x-quota-remaining", "60")]),
        &names(),
        &Snapshot::default(),
        now(),
    )
    .unwrap();
    assert_eq!((parsed.used, parsed.total), (40.0, 100.0));
}

// go: internal/headerquota/headerquota_test.go::TestParseNoHeaderNamesConfiguredIsNoop
#[test]
fn go_parse_no_header_names_configured_is_noop() {
    assert!(
        headerquota::parse(
            &headers(&[("x-quota-limit", "1")]),
            &HeaderQuotaNames::default(),
            &Snapshot::default(),
            now()
        )
        .is_none()
    );
    assert!(headerquota::parse(&HeaderMap::new(), &names(), &Snapshot::default(), now()).is_none());
}

// go: internal/headerquota/headerquota_test.go::TestParseResetInMillis
#[test]
fn go_parse_reset_in_millis() {
    let parsed = headerquota::parse(
        &headers(&[("x-quota-reset", "1795910400000")]),
        &names(),
        &Snapshot::default(),
        now(),
    )
    .unwrap();
    assert_eq!(parsed.reset_at, "2026-11-29T00:00:00Z");
}

// go: internal/headerquota/headerquota_test.go::TestSnapshotFresh
#[test]
fn go_snapshot_fresh() {
    let now = chrono::DateTime::parse_from_rfc3339("2026-12-10T12:00:00Z")
        .unwrap()
        .to_utc()
        .into();
    let future = "2026-12-11T00:00:00Z".to_owned();
    let past = "2026-12-10T11:00:00Z".to_owned();
    assert!(
        Snapshot {
            used: 1.0,
            total: 10.0,
            has_used: true,
            has_total: true,
            reset_at: future,
            updated_at: now
        }
        .fresh(now)
    );
    assert!(
        !Snapshot {
            used: 1.0,
            total: 10.0,
            has_used: true,
            has_total: true,
            reset_at: past,
            updated_at: now
        }
        .fresh(now)
    );
    assert!(
        !Snapshot {
            used: 1.0,
            total: 10.0,
            has_used: true,
            has_total: true,
            updated_at: now - Duration::from_secs(25 * 3600),
            ..Snapshot::default()
        }
        .fresh(now)
    );
    assert!(
        !Snapshot {
            total: 10.0,
            has_total: true,
            updated_at: now,
            ..Snapshot::default()
        }
        .fresh(now)
    );
}

// go: internal/headerquota/headerquota_test.go::TestUpdateAndSnapshotFor
#[test]
fn go_update_and_snapshot_for() {
    headerquota::clear_all();
    let reading = headers(&[("x-quota-limit", "100"), ("x-quota-used", "25")]);
    headerquota::update("conn-1", &reading, &names(), now()).unwrap();
    assert_eq!(headerquota::snapshot_for("conn-1").unwrap().used, 25.0);
    let malformed = headers(&[("x-quota-limit", "bad")]);
    assert!(headerquota::update("conn-1", &malformed, &names(), now()).is_none());
    assert_eq!(headerquota::snapshot_for("conn-1").unwrap().total, 100.0);
    headerquota::clear("conn-1");
    assert!(headerquota::snapshot_for("conn-1").is_none());
}

// go: internal/headerquota/headerquota_test.go::TestResolveNamesPSDOverrideWins
#[test]
fn go_resolve_names_psd_override_wins() {
    let configured = HeaderQuotaNames {
        limit: "configured".into(),
        ..HeaderQuotaNames::default()
    };
    let psd = serde_json::json!({"quotaHeaders":{"limit":" x-custom "}});
    assert_eq!(
        headerquota::resolve_names(Some(&configured), Some(&psd)).limit,
        "x-custom"
    );
    assert_eq!(
        headerquota::resolve_names(Some(&configured), None),
        configured
    );
}

