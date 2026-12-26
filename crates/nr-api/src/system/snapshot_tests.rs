use std::fs;

use serde_json::json;

use super::write_snapshot;

#[test]
fn incomplete_snapshots_do_not_count_toward_retention() {
    let directory = tempfile::tempdir().unwrap();
    for (day, body) in [("19990101", "{}"), ("19990102", "{}"), ("19990103", "{partial")] {
        fs::write(directory.path().join(format!("9router-safety-{day}T000000.000000000.json")), body).unwrap();
    }
    write_snapshot(directory.path(), "9router-safety-", &json!({"current":true}), 2).unwrap();
    assert!(!directory.path().join("9router-safety-19990101T000000.000000000.json").exists());
    assert!(directory.path().join("9router-safety-19990102T000000.000000000.json").exists());
    assert!(directory.path().join("9router-safety-19990103T000000.000000000.json").exists());
}

#[test]
fn publishing_does_not_replace_a_same_timestamp_file() {
    let directory = tempfile::tempdir().unwrap();
    let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%S%.9f");
    let old = directory.path().join(format!("9router-safety-{stamp}.json"));
    fs::write(&old, b"previous bytes").unwrap();
    let written = write_snapshot(directory.path(), "9router-safety-", &json!({"current":true}), 3).unwrap();
    assert_ne!(written, old);
    assert_eq!(fs::read(old).unwrap(), b"previous bytes");
}

#[test]
fn pruning_ignores_daily_notes_and_unrelated_files() {
    let directory = tempfile::tempdir().unwrap();
    for name in [
        "9router-daily-19990101T000000.000000000.json",
        "9router-daily-notes.json",
        "9router-daily-19990101T000000.000000000-extra.json",
        "9router-safety-19990101T000000.000000000.json",
        "notes.json",
    ] {
        fs::write(directory.path().join(name), b"{}").unwrap();
    }
    write_snapshot(directory.path(), "9router-daily-", &json!({"current":true}), 1).unwrap();
    for name in [
        "9router-daily-notes.json",
        "9router-daily-19990101T000000.000000000-extra.json",
        "9router-safety-19990101T000000.000000000.json",
        "notes.json",
    ] {
        assert!(directory.path().join(name).exists(), "{name}");
    }
}
