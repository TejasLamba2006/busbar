use super::compare_versions;
use std::cmp::Ordering;

// go: internal/updater/updater_test.go::TestCompareVersions
#[test]
fn go_compare_versions() {
    let cases = [
        ("1.0.0", "1.0.0", Ordering::Equal),
        ("1.1.0", "1.0.0", Ordering::Greater),
        ("1.0.0", "1.1.0", Ordering::Less),
        ("2.0.0", "1.9.9", Ordering::Greater),
        ("1.0.1", "1.0.0", Ordering::Greater),
        ("v1.2.3", "1.2.3", Ordering::Equal),
        ("v1.2.4", "v1.2.3", Ordering::Greater),
        ("v1.8.6-rc1", "1.8.5", Ordering::Greater),
        ("1.8.5", "1.8.6", Ordering::Less),
    ];
    for (left, right, expected) in cases {
        assert_eq!(compare_versions(left, right), expected, "{left} vs {right}");
    }
}

// go: internal/updater/updater_test.go::TestCompareVersions_PrereleasePrecedence
#[test]
fn go_compare_versions_prerelease_precedence() {
    let cases = [
        ("1.9.7", "1.9.7-rc1", Ordering::Greater),
        ("1.9.7-rc1", "1.9.7", Ordering::Less),
        ("1.9.7-rc2", "1.9.7-rc1", Ordering::Greater),
        ("1.9.7-10", "1.9.7-9", Ordering::Greater),
        ("1.9.7-rc1", "1.9.8", Ordering::Less),
        ("1.9.7-rc", "1.9.7-rc.1", Ordering::Less),
        ("1.9.7-rc.1", "1.9.7-rc", Ordering::Greater),
        ("1.9.7-1", "1.9.7-alpha", Ordering::Less),
        ("1.9.7-beta", "1.9.7-alpha", Ordering::Greater),
        ("1.9.7-alpha.2", "1.9.7-alpha.1", Ordering::Greater),
        ("1.9.7+build.9", "1.9.7", Ordering::Equal),
        ("1.9.7", "1.9.7-rc1+build.9", Ordering::Greater),
        ("1.9.7+aaa", "1.9.7+zzz", Ordering::Equal),
        ("1.10.0-rc1", "1.9.9", Ordering::Greater),
        ("v1.9.7", "v1.9.7-rc1", Ordering::Greater),
    ];
    for (left, right, expected) in cases {
        assert_eq!(compare_versions(left, right), expected, "{left} vs {right}");
    }
}
