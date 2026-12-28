use std::{
    fs,
    path::Path,
    sync::Mutex,
    time::{Duration, SystemTime},
};

use chrono::{Local, TimeZone};
use busbar_core::log::*;

/// The sink is process-global; tests that open it run one at a time.
static SINK_TESTS: Mutex<()> = Mutex::new(());

const STAMP: &str = "%Y-%m-%d_%H%M%S";

fn set_mtime(path: &Path, when: SystemTime) {
    fs::File::options()
        .write(true)
        .open(path)
        .expect("open")
        .set_modified(when)
        .expect("mtime");
}

fn opts(max_size: i64, interval_ms: u64) -> Options {
    Options {
        max_size,
        retention_days: 7,
        max_files: 3,
        check_interval: Duration::from_millis(interval_ms),
    }
}

// go: internal/log/file_test.go::TestParseAppLogFileSize
#[test]
fn go_parse_app_log_file_size() {
    for (raw, want) in [
        ("", 50 << 20),
        ("50MB", 50 << 20),
        ("50mb", 50 << 20),
        ("1kb", 1024),
        ("2k", 2048),
        ("1G", 1 << 30),
        ("1024", 1024),
        ("10 MB", 10 << 20),
        ("abc", 50 << 20),
        ("0", 50 << 20),
    ] {
        assert_eq!(parse_app_log_file_size(raw), want, "{raw:?}");
    }
}

// go: internal/log/file_test.go::TestRotateIfNeededRenamesAtTheSizeLimit
#[test]
fn go_rotate_if_needed_renames_at_the_size_limit() {
    let dir = tempfile::tempdir().expect("dir");
    let path = dir.path().join("app.log");
    fs::write(&path, "x".repeat(32)).expect("write");
    let now = Local::now();
    assert_eq!(rotate_if_needed(&path, 64, now), None);
    assert!(path.exists());
    let rotated = rotate_if_needed(&path, 32, now).expect("rotated at the limit");
    assert_eq!(
        rotated,
        dir.path().join(format!("app.{}.log", now.format(STAMP)))
    );
    assert_eq!(fs::read_to_string(&rotated).expect("read"), "x".repeat(32));
    assert!(!path.exists());
    assert_eq!(rotate_if_needed(&path, 32, now), None);
}

// go: internal/log/file_test.go::TestCleanupOldRotatedFiles
#[test]
fn go_cleanup_old_rotated_files() {
    let dir = tempfile::tempdir().expect("dir");
    let active = dir.path().join("app.log");
    let old = dir.path().join("app.2020-01-01_000000.log");
    let fresh = dir
        .path()
        .join(format!("app.{}.log", Local::now().format(STAMP)));
    let unrelated = dir.path().join("other.log");
    for p in [&active, &old, &fresh, &unrelated] {
        fs::write(p, "x").expect("write");
    }
    set_mtime(
        &old,
        SystemTime::now() - Duration::from_secs(30 * 24 * 3600),
    );
    cleanup_old_rotated_files(&active, 7, Local::now());
    assert!(!old.exists(), "rotated file past retention kept");
    assert!(fresh.exists() && active.exists() && unrelated.exists());
}

// go: internal/log/file_test.go::TestCleanupOverflowRotatedFiles
#[test]
fn go_cleanup_overflow_rotated_files() {
    let dir = tempfile::tempdir().expect("dir");
    let active = dir.path().join("app.log");
    fs::write(&active, "active").expect("write");
    let names = [
        "app.2026-01-01_000000.log",
        "app.2026-01-02_000000.log",
        "app.2026-01-03_000000.log",
    ];
    for (i, name) in names.iter().enumerate() {
        let p = dir.path().join(name);
        fs::write(&p, name).expect("write");
        set_mtime(
            &p,
            SystemTime::UNIX_EPOCH + Duration::from_secs(1_767_225_600 + 86_400 * i as u64),
        );
    }
    cleanup_overflow_rotated_files(&active, 2);
    assert!(!dir.path().join(names[0]).exists(), "oldest must go first");
    assert!(dir.path().join(names[1]).exists() && dir.path().join(names[2]).exists());
    assert!(active.exists());
}

// go: internal/log/file_test.go::TestOpenAppLogFileRotatesAndReopens
#[test]
fn go_open_app_log_file_rotates_and_reopens() {
    let _guard = SINK_TESTS.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().expect("dir");
    let path = dir.path().join("app.log");
    open_app_log_file_with(&path, opts(1, 20)).expect("open");
    let writer = app_log_writer().expect("sink");
    writer
        .write(b"one line that pushes the file past the one-byte limit\n")
        .expect("write");
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    loop {
        let rotated = fs::read_dir(dir.path())
            .expect("readdir")
            .flatten()
            .any(|e| e.file_name().to_string_lossy().starts_with("app.20"));
        if rotated {
            writer
                .write(b"line written after the rotation\n")
                .expect("write");
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "no rotation within 3s"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    close_app_log_file();
    assert!(path.exists(), "rotation must reopen the active path");
}

// go: internal/log/file_test.go::TestOpenAppLogFileAppendsAcrossRotations
#[test]
fn go_open_app_log_file_appends_across_rotations() {
    let _guard = SINK_TESTS.lock().unwrap_or_else(|e| e.into_inner());
    let path = tempfile::tempdir().expect("dir").keep().join("app.log");
    fs::write(&path, "existing line\n").expect("seed");
    open_app_log_file_with(&path, opts(1 << 20, 60_000)).expect("open");
    let writer = app_log_writer().expect("sink");
    let o = opts(1, 60_000);
    let mut now = Local::now();
    // A directory at the archive path forces a failed rename.
    fs::create_dir(rotated_path(&path, now)).expect("blocker");
    writer.rotate_once(&o, now);
    for (i, msg) in ["after failed rename", "after successful rename"]
        .iter()
        .enumerate()
    {
        writer.write(format!("{msg}\n").as_bytes()).expect("write");
        now += chrono::Duration::seconds(1);
        writer.rotate_once(&o, now);
        let data = fs::read_to_string(rotated_path(&path, now)).expect("archive");
        assert!(data.contains(msg), "{data:?}");
        assert!(i != 0 || data.starts_with("existing line\n"), "{data:?}");
    }
    close_app_log_file();
}

// go: internal/log/file_test.go::TestAppLogFileKeepsArchiveOnReopenFailure
#[test]
fn go_app_log_file_keeps_archive_on_reopen_failure() {
    let dir = tempfile::tempdir().expect("dir");
    let path = dir.path().join("app.log");
    let archive = rotated_path(&path, Local::now());
    let writer = AppLogWriter::new(
        open_app_log_writer(&archive).expect("archive"),
        path.clone(),
        true,
    );
    fs::create_dir(&path).expect("block active path");
    assert!(
        !writer.rotate(1, Local::now()),
        "retention could prune the only writable archive"
    );
    writer.write(b"fallback").expect("write");
    assert_eq!(fs::read_to_string(&archive).expect("read"), "fallback");
    fs::rename(&path, dir.path().join("unblocked")).expect("unblock");
    assert!(
        writer.rotate(1, Local::now()),
        "failed to reopen after the obstruction cleared"
    );
    assert!(path.exists());
}

// go: internal/log/file_test.go::TestTailFileLines
#[test]
fn go_tail_file_lines() {
    let dir = tempfile::tempdir().expect("dir");
    let path = dir.path().join("app.log");
    let body: String = (0..100).map(|i| format!("line-{i:02}\n")).collect();
    fs::write(&path, body).expect("write");
    let lines = tail_file_lines(&path, 5).expect("tail");
    assert_eq!(lines.len(), 5);
    assert_eq!(
        (lines[0].as_str(), lines[4].as_str()),
        ("line-95", "line-99")
    );
    let all = tail_file_lines(&path, 1000).expect("tail");
    assert_eq!(
        (all.len(), all[0].as_str(), all[99].as_str()),
        (100, "line-00", "line-99")
    );
    let empty = dir.path().join("empty.log");
    fs::write(&empty, "").expect("write");
    assert!(tail_file_lines(&empty, 10).expect("tail").is_empty());
    assert!(tail_file_lines(&dir.path().join("missing.log"), 10).is_err());
}

// go: internal/log/file_test.go::TestAppLogFilePathFollowsTheEnvVar
#[test]
fn go_app_log_file_path_follows_the_env_var() {
    let _guard = SINK_TESTS.lock().unwrap_or_else(|e| e.into_inner());
    let got = app_log_file_path_with(|k| (k == "LOG_FILE").then(|| "/tmp/app.log".to_owned()));
    assert_eq!(got, "/tmp/app.log");
}

// go: internal/log/rotation_test.go::TestAppLogFileSameSecondRotation
#[test]
fn go_app_log_file_same_second_rotation() {
    let dir = tempfile::tempdir().expect("dir");
    let path = dir.path().join("app.log");
    let now = Local
        .timestamp_opt(1_800_000_000, 0)
        .single()
        .expect("time");
    fs::write(&path, "first").expect("write");
    let first = rotate_if_needed(&path, 1, now).expect("first rotation");
    fs::write(&path, "second").expect("write");
    assert_eq!(
        rotate_if_needed(&path, 1, now + chrono::Duration::milliseconds(1)),
        None,
        "reused an archive"
    );
    assert_eq!(fs::read_to_string(&first).expect("read"), "first");
    let second =
        rotate_if_needed(&path, 1, now + chrono::Duration::seconds(1)).expect("next archive");
    assert_eq!(fs::read_to_string(second).expect("read"), "second");
}

// go: internal/log/rotation_test.go::TestAppLogFileConcurrentCloseReopen
#[test]
fn go_app_log_file_concurrent_close_reopen() {
    let _guard = SINK_TESTS.lock().unwrap_or_else(|e| e.into_inner());
    let path = tempfile::tempdir().expect("dir").keep().join("app.log");
    open_app_log_file_with(&path, opts(1 << 20, 60_000)).expect("open");
    let old = app_log_writer().expect("sink");
    old.write(b"before close\n").expect("write");
    let now = Local::now();
    close_app_log_file();
    open_app_log_file_with(&path, opts(1 << 20, 60_000)).expect("reopen");
    app_log_writer()
        .expect("sink")
        .write(b"after reopen\n")
        .expect("write");
    // A delayed tick from the closed sink must never rotate the new file.
    old.rotate_once(&opts(1, 60_000), now + chrono::Duration::seconds(1));
    let active = fs::read_to_string(&path).expect("active");
    assert!(active.contains("after reopen"), "{active:?}");
    let archive = fs::read_to_string(rotated_path(&path, now)).unwrap_or_default();
    assert_eq!(
        format!("{archive}{active}").matches("before close").count(),
        1
    );
    close_app_log_file();
}
