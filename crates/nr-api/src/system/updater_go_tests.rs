use super::{
    asset_file_name, asset_matches, auto_apply_allowed, compare_versions, parse_checksum_line,
};
use std::cmp::Ordering;

// go: internal/updater/updater_test.go::TestAutoApplyAllowed
#[test]
fn go_auto_apply_allowed() {
    for (current, latest, allowed) in [
        ("1.9.7", "1.9.8-rc1", false),
        ("1.9.7", "1.9.8", true),
        ("1.9.8-rc1", "1.9.8-rc2", true),
        ("1.9.8-rc1", "1.9.8", true),
        ("1.9.7", "1.9.8-rc.1", false),
    ] {
        assert_eq!(auto_apply_allowed(current, latest), allowed, "{current} -> {latest}");
    }
}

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

// go: internal/updater/updater_test.go::TestParseChecksumLine
#[test]
fn go_parse_checksum_line() {
    let digest = "9a".repeat(32);
    let cases = [
        (
            "two space text mode",
            format!("{digest}  rs-router-linux-amd64"),
            Some("rs-router-linux-amd64"),
        ),
        (
            "single space separator",
            format!("{digest} rs-router-linux-amd64"),
            Some("rs-router-linux-amd64"),
        ),
        (
            "star binary mode",
            format!("{digest} *rs-router-linux-amd64"),
            Some("rs-router-linux-amd64"),
        ),
        (
            "leading ./ prefix",
            format!("{digest}  ./rs-router-linux-amd64"),
            Some("./rs-router-linux-amd64"),
        ),
        (
            "digest too short",
            "abc123  9router-go-linux-amd64".to_owned(),
            None,
        ),
        (
            "digest is not hex",
            format!("{}  rs-router-linux-amd64", "zz".repeat(32)),
            None,
        ),
        ("no filename", digest.clone(), None),
        ("blank line", String::new(), None),
    ];
    for (name, line, expected_name) in cases {
        let got = parse_checksum_line(&line);
        match expected_name {
            Some(expected_name) => {
                assert_eq!(got, Some((digest.as_str(), expected_name)), "{name}")
            }
            None => assert!(got.is_none(), "{name}: {got:?}"),
        }
    }
}

// go: internal/updater/updater_test.go::TestAssetFileName
#[test]
fn go_asset_file_name() {
    let cases = [
        (
            "https://example.test/9router-go-linux-amd64",
            Some("9router-go-linux-amd64"),
        ),
        (
            "https://example.test/rs-router-windows-amd64.exe?token=abc",
            Some("rs-router-windows-amd64.exe"),
        ),
        ("https://example.test/dir/", Some("dir")),
        (
            "rs-router-darwin-arm64.tar.gz",
            Some("rs-router-darwin-arm64.tar.gz"),
        ),
    ];
    for (url, expected) in cases {
        assert_eq!(asset_file_name(url), expected, "{url}");
    }
}

// go: internal/updater/updater_test.go::TestMatchReleaseAsset
#[test]
fn go_match_release_asset() {
    let assets = [
        ("9router-go_linux_amd64.tar.gz", "url-linux-amd64"),
        ("9router-go_darwin_arm64.tar.gz", "url-darwin-arm64"),
        ("9router-go_windows_amd64.zip", "url-windows-amd64"),
        ("checksums.txt", "url-checksums"),
    ];
    let select = |os, arch| {
        assets
            .iter()
            .find(|(name, _)| asset_matches(name, os, arch))
            .map(|(_, url)| *url)
            .unwrap_or("")
    };
    assert_eq!(select("darwin", "arm64"), "url-darwin-arm64");
    assert_eq!(select("linux", "amd64"), "url-linux-amd64");
    assert_eq!(select("windows", "amd64"), "url-windows-amd64");

    let regression = [
        (
            "9router-go-tray-windows-amd64.exe",
            "url-tray-windows-amd64",
        ),
        ("9router-go-windows-amd64.exe", "url-server-windows-amd64"),
        ("9router-go-linux-amd64", "url-server-linux-amd64"),
        ("SHA256SUMS.txt", "url-checksums"),
    ];
    let select_regression = |os, arch| {
        regression
            .iter()
            .find(|(name, _)| asset_matches(name, os, arch))
            .map(|(_, url)| *url)
            .unwrap_or("")
    };
    assert_eq!(
        select_regression("windows", "amd64"),
        "url-server-windows-amd64"
    );
    assert_eq!(select_regression("freebsd", "amd64"), "");
    assert_eq!(
        select_regression("linux", "amd64"),
        "url-server-linux-amd64"
    );
}
