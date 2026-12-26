use super::snapshot::{create_snapshot, list_snapshots};
use super::write_snapshot;
use serde_json::json;
use std::{
    fs,
    path::{Path, PathBuf},
};

const SAFETY: &str = "9router-safety-";
const DAILY: &str = "9router-daily-";
const STAMP: &str = "20000101T000000.000000000";

/// One Go `writeSnapshotLocked`: a fresh listing, then a publish stamped with `stamp`.
fn publish(dir: &Path, prefix: &str, keep: usize, body: &[u8], stamp: &str) -> Result<PathBuf, String> {
    let files = list_snapshots(dir, prefix)?;
    create_snapshot(dir, prefix, &files, keep, body, stamp, &mut |staged, path| fs::hard_link(staged, path))
}

/// The published files of one kind, sorted by name like Go's `filepath.Glob`.
fn snapshot_paths(dir: &Path, prefix: &str) -> Vec<PathBuf> {
    let mut paths = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.file_name().unwrap().to_str().unwrap().starts_with(prefix))
        .collect::<Vec<_>>();
    paths.sort();
    paths
}

// go: internal/handlers/dashboard/settings_backup_test.go::TestSafetySnapshotsKeepNewestThree
#[test]
fn safety_snapshot_retention_keeps_newest_three() {
    let dir = tempfile::tempdir().unwrap();
    let mut paths = Vec::new();
    for index in 0..5 {
        paths.push(write_snapshot(dir.path(), "9router-safety-", &json!({"index":index}), 3).unwrap());
    }
    let files = fs::read_dir(dir.path()).unwrap().map(Result::unwrap).map(|entry| entry.path()).collect::<Vec<_>>();
    assert_eq!(files.len(), 3);
    for (index, path) in paths.iter().enumerate() {
        assert_eq!(path.exists(), index >= 2, "snapshot {index}: {path:?}");
    }
}

// go: internal/handlers/dashboard/settings_backup_test.go::TestDailySnapshotsKeepConfiguredCount
#[test]
fn daily_snapshot_retention_is_independent_of_safety_snapshots() {
    let dir = tempfile::tempdir().unwrap();
    for index in 0..9 {
        write_snapshot(dir.path(), DAILY, &json!({"daily":index}), 4).unwrap();
    }
    assert_eq!(snapshot_paths(dir.path(), DAILY).len(), 4);
    // The two kinds count independently: a safety write must not prune daily copies.
    write_snapshot(dir.path(), SAFETY, &json!({"safety":true}), 3).unwrap();
    assert_eq!(snapshot_paths(dir.path(), DAILY).len(), 4);
    assert_eq!(snapshot_paths(dir.path(), SAFETY).len(), 1);
}

// go: internal/handlers/dashboard/settings_backup_test.go::TestSnapshotRepeatedTimestamp
#[test]
fn repeated_snapshot_timestamp_never_replaces_existing_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let previous = dir.path().join(format!("{SAFETY}{STAMP}.json"));
    fs::write(&previous, "previous").unwrap();
    let mut paths = Vec::new();
    for index in 0..8 {
        paths.push(publish(dir.path(), SAFETY, 3, b"{}", STAMP).unwrap());
        if index == 0 {
            assert_eq!(fs::read(&previous).unwrap(), b"previous", "pre-existing snapshot overwritten");
        }
    }
    assert_eq!(snapshot_paths(dir.path(), SAFETY), paths[5..]);
}

// go: internal/handlers/dashboard/settings_backup_test.go::TestSnapshotClockRollback
#[test]
fn snapshot_sequence_allocates_after_latest_when_clock_rolls_back() {
    let dir = tempfile::tempdir().unwrap();
    let mut paths = Vec::new();
    for hour in ["10", "11", "12", "10", "10"] {
        let stamp = format!("20000101T{hour}0000.000000000");
        paths.push(publish(dir.path(), SAFETY, 3, b"{}", &stamp).unwrap());
    }
    let mut survivors = paths[2..].to_vec();
    survivors.sort();
    assert_eq!(snapshot_paths(dir.path(), SAFETY), survivors);
}

// go: internal/handlers/dashboard/settings_backup_test.go::TestSnapshotWritersWithSameInitialListing
#[test]
fn competing_snapshot_publishes_keep_distinct_complete_files() {
    let dir = tempfile::tempdir().unwrap();
    for day in ["19990101", "19990102", "19990103"] {
        fs::write(dir.path().join(format!("{SAFETY}{day}T000000.000000000.json")), "{}").unwrap();
    }
    // Independent gateways can both finish listing before either publishes.
    let before = list_snapshots(dir.path(), SAFETY).unwrap();
    let mut want = vec![dir.path().join(format!("{SAFETY}19990103T000000.000000000.json"))];
    for body in [r#"{"writer":1}"#, r#"{"writer":2}"#] {
        want.push(create_snapshot(dir.path(), SAFETY, &before, 3, body.as_bytes(), STAMP, &mut |staged, path| fs::hard_link(staged, path)).unwrap());
    }
    assert_eq!(fs::read(&want[1]).unwrap(), br#"{"writer":1}"#, "first writer's snapshot lost");
    assert_eq!(snapshot_paths(dir.path(), SAFETY), want);
}

// go: internal/handlers/dashboard/settings_backup_test.go::TestSnapshotDelayedWriterCannotReportPrunedCopy
#[test]
fn delayed_snapshot_writer_cannot_report_a_pruned_copy() {
    let dir = tempfile::tempdir().unwrap();
    let mut stale = Vec::new();
    for index in 0..5 {
        let before = list_snapshots(dir.path(), SAFETY).unwrap();
        if index == 2 {
            stale = before; // writer pauses at sequence 1 while 2, 3, 4 publish
        }
        publish(dir.path(), SAFETY, 3, b"{}", "20000101T010000.000000000").unwrap();
    }
    let survivors = snapshot_paths(dir.path(), SAFETY);
    // After a clock rollback the stale sequence 2 has a different timestamp, so its path is
    // available even though the file is already outside retention.
    let error = create_snapshot(dir.path(), SAFETY, &stale, 3, br#"{"delayed":true}"#, STAMP, &mut |staged, path| fs::hard_link(staged, path)).unwrap_err();
    assert!(error.contains("pruned"), "stale writer reported {error}");
    assert_eq!(snapshot_paths(dir.path(), SAFETY), survivors);
}

// go: internal/handlers/dashboard/settings_backup_test.go::TestSnapshotPartialDoesNotCostRetentionSlot
#[test]
fn partial_snapshot_does_not_consume_retention_slot() {
    let dir = tempfile::tempdir().unwrap();
    for (day, body) in [("19990101", "{}"), ("19990102", "{}"), ("19990103", r#"{"unfinished":"#)] {
        fs::write(dir.path().join(format!("{SAFETY}{day}T000000.000000000.json")), body).unwrap();
    }
    write_snapshot(dir.path(), SAFETY, &json!({}), 3).unwrap();
    assert!(super::is_complete(&dir.path().join(format!("{SAFETY}19990101T000000.000000000.json"))), "partial snapshot displaced a valid safety backup");
}

// go: internal/handlers/dashboard/settings_backup_test.go::TestSnapshotUnsupportedHardLinksFailClosed
#[test]
fn unsupported_hard_links_fail_closed_without_touching_existing_files() {
    let dir = tempfile::tempdir().unwrap();
    let old = format!("{SAFETY}19990101T000000.000000000.json");
    fs::write(dir.path().join(&old), "{}").unwrap();
    let error = create_snapshot(dir.path(), SAFETY, &[], 1, br#"{"new":true}"#, STAMP, &mut |_, _| Err(std::io::ErrorKind::Unsupported.into())).unwrap_err();
    assert!(error.contains("unsupported"), "unsupported links returned {error}");
    let files = fs::read_dir(dir.path()).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect::<Vec<_>>();
    assert_eq!(files, [old], "failed publication changed backups");
}

#[test]
fn invalid_snapshot_prefix_fails_closed_without_touching_existing_file() {
    let dir = tempfile::tempdir().unwrap();
    let existing = dir.path().join("keep.json");
    fs::write(&existing, b"keep").unwrap();
    assert!(write_snapshot(dir.path(), "other-", &json!({}), 1).is_err());
    assert_eq!(fs::read(existing).unwrap(), b"keep");
}
