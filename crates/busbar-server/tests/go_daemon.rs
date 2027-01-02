use std::{
    fs,
    path::Path,
    process::{Child, Command, Stdio},
};

use busbar_server::{
    daemon::{self, Claim, Paths, parse_claim},
    proc,
};

fn isolate() -> (tempfile::TempDir, Paths) {
    let dir = tempfile::tempdir().expect("data dir");
    let paths = Paths::new(dir.path());
    (dir, paths)
}

fn write_pid_file(paths: &Paths, content: &str) {
    fs::create_dir_all(&paths.dir).expect("run dir");
    fs::write(&paths.pid, content).expect("pid file");
}

fn dead_pid() -> i64 {
    (4_000_000..4_002_000)
        .find(|p| !proc::alive(*p))
        .expect("an unused PID")
}

struct Live(Child);

impl Drop for Live {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A process that stays alive for the duration of the test.
// go: internal/daemon/daemon_test.go::TestDaemonLivePIDHelper
#[test]
fn daemon_live_pid_helper() {
    if std::env::var_os("NR_SERVER_DAEMON_LIVE_PID_HELPER").is_some() {
        std::thread::sleep(std::time::Duration::from_secs(30));
    }
}

fn live_process() -> Live {
    Live(
        Command::new("sleep")
            .arg("30")
            .stdout(Stdio::null())
            .spawn()
            .expect("spawn sleep"),
    )
}

fn s(items: &[&str]) -> Vec<String> {
    items.iter().map(|i| (*i).to_owned()).collect()
}

// go: internal/daemon/daemon_test.go::TestChildArgsDropsBackgroundFlag
#[test]
fn go_child_args_drops_background_flag() {
    let cases: [(&[&str], &[&str]); 6] = [
        (&["--background", "--rtk=false"], &["--rtk=false"]),
        (&["-d", "--caveman"], &["--caveman"]),
        (&["--background=true", "-d=true"], &[]),
        (&["--background=false", "-d=false", "--rtk"], &["--rtk"]),
        (
            &["--rtk=false", "-d", "--auto-update=true"],
            &["--rtk=false", "--auto-update=true"],
        ),
        (&[], &[]),
    ];
    for (input, want) in cases {
        assert_eq!(daemon::child_args(&s(input)), s(want), "{input:?}");
    }
}

// go: internal/daemon/daemon_test.go::TestRunningPIDIgnoresStaleFile
#[test]
fn go_running_pid_ignores_stale_file() {
    let (_d, paths) = isolate();
    write_pid_file(&paths, &dead_pid().to_string());
    assert_eq!(daemon::running_pid(&paths), None);
    assert!(!paths.pid.exists(), "stale pid file must be removed");
}

// go: internal/daemon/daemon_test.go::TestRunningPIDMissingFile
#[test]
fn go_running_pid_missing_file() {
    let (_d, paths) = isolate();
    assert_eq!(daemon::running_pid(&paths), None);
}

// go: internal/daemon/daemon_test.go::TestRunningPIDMalformedFile
#[test]
fn go_running_pid_malformed_file() {
    let (_d, paths) = isolate();
    write_pid_file(&paths, "not-a-pid\n");
    assert_eq!(daemon::running_pid(&paths), None);
}

// go: internal/daemon/daemon_test.go::TestRunningPIDReportsLiveProcess
#[test]
fn go_running_pid_reports_live_process() {
    let (_d, paths) = isolate();
    let live = live_process();
    let pid = i64::from(live.0.id());
    let exe = proc::executable(pid).expect("image of the live pid");
    write_pid_file(&paths, &format!("{pid} {}", exe.display()));
    assert_eq!(daemon::running_pid(&paths), Some(live.0.id()));
}

// go: internal/daemon/daemon_test.go::TestUnregisterPIDKeepsForeignClaim
#[test]
fn go_unregister_pid_keeps_foreign_claim() {
    let (_d, paths) = isolate();
    daemon::register(&paths).expect("register");
    let foreign = dead_pid().to_string();
    write_pid_file(&paths, &foreign);
    daemon::unregister(&paths);
    assert_eq!(
        fs::read_to_string(&paths.pid)
            .expect("pid file kept")
            .trim(),
        foreign
    );
}

// go: internal/daemon/daemon_test.go::TestRegisterPIDReplacesStaleFile
#[test]
fn go_register_pid_replaces_stale_file() {
    let (_d, paths) = isolate();
    write_pid_file(&paths, &dead_pid().to_string());
    daemon::register(&paths).expect("register");
    assert_eq!(daemon::running_pid(&paths), Some(std::process::id()));
}

// go: internal/daemon/daemon_test.go::TestStopWithoutDaemonIsNoop
#[test]
fn go_stop_without_daemon_is_noop() {
    let (_d, paths) = isolate();
    let res = daemon::stop(&paths, 20130).expect("stop");
    assert!(!res.stopped);
    assert_eq!(res.reason, "not_running");
}

// go: internal/daemon/daemon_test.go::TestLogTailReturnsLastLines
#[test]
fn go_log_tail_returns_last_lines() {
    let (_d, paths) = isolate();
    fs::create_dir_all(&paths.dir).expect("run dir");
    fs::write(&paths.log, "one\ntwo\nthree\nfour\n").expect("log");
    assert_eq!(daemon::log_tail(&paths, 2), "three\nfour");
    assert_eq!(daemon::log_tail(&paths, 99), "one\ntwo\nthree\nfour");
    assert_eq!(daemon::log_tail(&paths, 0), "one\ntwo\nthree\nfour");
}

// go: internal/daemon/daemon_test.go::TestLogTailMissingFile
#[test]
fn go_log_tail_missing_file() {
    let (_d, paths) = isolate();
    assert_eq!(daemon::log_tail(&paths, 10), "");
}

// go: internal/daemon/pidfile_test.go::TestLiveExecutableMatchesSelfExecutable
#[test]
fn go_live_executable_matches_self_executable() {
    let live = live_process();
    let pid = i64::from(live.0.id());
    let own = proc::self_executable().expect("self");
    // Between fork and exec the child still reports this test's own image.
    let got = (0..100)
        .find_map(|_| {
            let image = proc::executable(pid).expect("image path");
            if image != own {
                return Some(image);
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
            None
        })
        .expect("the child became sleep");
    let sleep = std::env::split_paths(&std::env::var_os("PATH").expect("PATH"))
        .map(|d| d.join("sleep"))
        .find(|p| p.is_file())
        .expect("sleep on PATH");
    assert_eq!(got, sleep.canonicalize().expect("canonical sleep"));
    // The path a process reports is the path this process would record for itself.
    let me = proc::executable(i64::from(std::process::id())).expect("own image");
    assert_eq!(me, proc::self_executable().expect("self"));
}

// go: internal/daemon/pidfile_test.go::TestRunningPIDReportsThisProcess
#[test]
fn go_running_pid_reports_this_process() {
    let (_d, paths) = isolate();
    daemon::register(&paths).expect("register");
    let raw = fs::read_to_string(&paths.pid).expect("pid file");
    let want = format!(
        "{} {}",
        std::process::id(),
        proc::self_executable().expect("self").display()
    );
    assert_eq!(raw.trim(), want);
    assert_eq!(daemon::running_pid(&paths), Some(std::process::id()));
}

// go: internal/daemon/pidfile_test.go::TestParseClaim
#[test]
fn go_parse_claim() {
    let own = "/usr/local/bin/busbar";
    let claim = |pid, exe: Option<&str>| Claim {
        pid,
        exe_path: exe.map(str::to_owned),
    };
    let cases = [
        (format!("20130 {own}\n"), claim(20130, Some(own))),
        ("20130\n".to_owned(), claim(20130, None)),
        (String::new(), Claim::default()),
        ("not-a-pid\n".to_owned(), Claim::default()),
        (format!("0 {own}"), Claim::default()),
        (format!("-1 {own}"), Claim::default()),
        (
            "20130 C:\\Program Files\\busbar\\busbar.exe\r\n".to_owned(),
            claim(20130, Some("C:\\Program Files\\busbar\\busbar.exe")),
        ),
        (
            "20130 C:\\Users\\HYPE AMD\\AppData\\Local\\busbar\\busbar.exe\n".to_owned(),
            claim(
                20130,
                Some("C:\\Users\\HYPE AMD\\AppData\\Local\\busbar\\busbar.exe"),
            ),
        ),
        (
            "20130 /Users/Alice Smith/Library/Application Support/busbar/busbar\n"
                .to_owned(),
            claim(
                20130,
                Some("/Users/Alice Smith/Library/Application Support/busbar/busbar"),
            ),
        ),
    ];
    for (raw, want) in cases {
        assert_eq!(parse_claim(&raw), want, "{raw:?}");
    }
}

// go: internal/daemon/pidfile_test.go::TestClaimOwner
#[test]
fn go_claim_owner() {
    let me = i64::from(std::process::id());
    let own = proc::self_executable()
        .expect("self")
        .to_string_lossy()
        .into_owned();
    let other = tempfile::tempdir()
        .expect("dir")
        .path()
        .join("other")
        .to_string_lossy()
        .into_owned();
    assert!(!Claim::default().owner());
    assert!(
        !Claim {
            pid: me,
            exe_path: None
        }
        .owner(),
        "a bare number carries nothing to check"
    );
    assert!(
        Claim {
            pid: me,
            exe_path: Some(own)
        }
        .owner()
    );
    assert!(
        !Claim {
            pid: me,
            exe_path: Some(other)
        }
        .owner()
    );
}

fn padded_line(i: usize, width: usize) -> String {
    let n = i.to_string();
    format!("{n}{}", "x".repeat(width - n.len()))
}

// go: internal/daemon/runlog_test.go::TestLogTailReadsOnlyTheTail
#[test]
fn go_log_tail_reads_only_the_tail() {
    let (_d, paths) = isolate();
    fs::create_dir_all(&paths.dir).expect("run dir");
    let (lines, width) = (100_000, 32);
    let body: String = (0..lines).map(|i| padded_line(i, width) + "\n").collect();
    assert!(body.len() as u64 > daemon::LOG_TAIL_MAX_BYTES);
    fs::write(&paths.log, body).expect("log");
    let want = [lines - 3, lines - 2, lines - 1]
        .map(|i| padded_line(i, width))
        .join("\n");
    let got = daemon::log_tail(&paths, 3);
    assert_eq!(got, want);
    assert!(!got.contains(&format!("\n{}", padded_line(0, width))));
}

// go: internal/daemon/runlog_test.go::TestLogTailWindowTruncatesTheOldestLine
#[test]
fn go_log_tail_window_truncates_the_oldest_line() {
    let (_d, paths) = isolate();
    fs::create_dir_all(&paths.dir).expect("run dir");
    let line_count = (daemon::LOG_TAIL_MAX_BYTES / 11) as usize + 10;
    let body: String = (0..line_count).map(|i| format!("line-{i}y\n")).collect();
    fs::write(&paths.log, body).expect("log");
    let got = daemon::log_tail(&paths, line_count + 10);
    assert!(
        got.ends_with(&format!("line-{}y", line_count - 1)),
        "must end on the newest line"
    );
    assert!((got.len() as u64) < daemon::LOG_TAIL_MAX_BYTES);
    assert!(
        got.split('\n').next().expect("first").starts_with("line-"),
        "started on a partial line"
    );
}

/// A log of exactly `size` bytes that ends with `line`, filled with whole lines.
fn append_log(paths: &Paths, line: &str, size: u64) {
    fs::create_dir_all(&paths.dir).expect("run dir");
    let filler = size as usize - line.len();
    // Same fill as the Go fixture, whose whole-line loop may overshoot the budget.
    let mut body = String::with_capacity(size as usize);
    while body.len() + 1 < filler {
        body.push_str("filler line\n");
    }
    while body.len() < filler {
        body.push('x');
    }
    body.push_str(line);
    fs::write(&paths.log, body).expect("log");
}

fn log_len(paths: &Paths) -> u64 {
    fs::metadata(&paths.log).expect("stat log").len()
}

// go: internal/daemon/runlog_test.go::TestOpenRunLogKeepsLogBounded
#[test]
fn go_open_run_log_keeps_log_bounded() {
    let (_d, paths) = isolate();
    let marker = "tail-marker\n";
    append_log(
        &paths,
        marker,
        daemon::RUN_LOG_MAX_BYTES + marker.len() as u64,
    );
    let _f = daemon::open_run_log(&paths).expect("open");
    assert_eq!(log_len(&paths), daemon::RUN_LOG_MAX_BYTES);
    assert!(
        daemon::log_tail(&paths, 0).contains("tail-marker"),
        "trimming dropped the newest line"
    );
    let mut aside = paths.log.clone().into_os_string();
    aside.push(".1");
    let head = fs::read(aside).expect("moved-aside head");
    assert_eq!(head.len(), marker.len() + 8);
}

// go: internal/daemon/runlog_test.go::TestOpenRunLogKeepsLogUnderCap
#[test]
fn go_open_run_log_keeps_log_under_cap() {
    use std::io::Write;
    let (_d, paths) = isolate();
    fs::create_dir_all(&paths.dir).expect("run dir");
    fs::write(&paths.log, "first\n").expect("log");
    let mut f = daemon::open_run_log(&paths).expect("open");
    f.write_all(b"second\n").expect("append");
    let mut aside = paths.log.clone().into_os_string();
    aside.push(".1");
    assert!(
        !Path::new(&aside).exists(),
        "a small log must not be rotated"
    );
    assert_eq!(daemon::log_tail(&paths, 0), "first\nsecond");
}

// go: internal/daemon/runlog_test.go::TestOpenRunLogReplacesOlderGeneration
#[test]
fn go_open_run_log_replaces_older_generation() {
    let (_d, paths) = isolate();
    for filler in ["older", "newer", "newest"] {
        let line = format!("{filler}\n");
        append_log(&paths, &line, daemon::RUN_LOG_MAX_BYTES + line.len() as u64);
        let f = daemon::open_run_log(&paths).expect("open");
        assert_eq!(
            log_len(&paths),
            daemon::RUN_LOG_MAX_BYTES,
            "after trimming {filler:?}"
        );
        drop(f);
    }
    let base = paths.log.to_string_lossy().into_owned();
    assert!(
        !Path::new(&format!("{base}.2")).exists(),
        "only one previous generation may survive"
    );
    let previous = fs::read(format!("{base}.1")).expect("previous generation");
    assert!(
        previous.len() as u64 <= daemon::RUN_LOG_MAX_BYTES,
        "must not accumulate"
    );
}

#[test]
fn a_running_server_does_not_outgrow_its_log() {
    use std::io::Write as _;
    let (_d, paths) = isolate();
    let mut server = daemon::open_run_log(&paths).expect("open");
    let filler = "x".repeat(daemon::RUN_LOG_MAX_BYTES as usize) + "\n";
    server.write_all(filler.as_bytes()).expect("append");
    daemon::rotate_run_log(&paths).expect("rotate");
    server.write_all(b"after\n").expect("append");
    assert_eq!(fs::read(&paths.log).expect("log"), b"after\n");
    let previous = format!("{}.1", paths.log.display());
    assert_eq!(
        fs::metadata(previous).expect("previous").len(),
        filler.len() as u64
    );
}

// go: internal/daemon/runlog_test.go::TestBindFailureSeenReadsOnlyTheTail
#[test]
fn go_bind_failure_seen_reads_only_the_tail() {
    let (_d, paths) = isolate();
    fs::create_dir_all(&paths.dir).expect("run dir");
    let noise = "noise\n".repeat(daemon::STARTUP_LOG_SCAN_BYTES as usize);
    let marker = daemon::BIND_FAILURE_MARKERS[0];
    fs::write(&paths.log, format!("startup chatter\n{noise}{marker}")).expect("log");
    assert!(
        daemon::bind_failure_seen(&paths),
        "a bind failure at the end must be seen"
    );
    fs::write(&paths.log, format!("{marker}{noise}")).expect("log");
    assert!(
        !daemon::bind_failure_seen(&paths),
        "a marker older than the window must not decide this start"
    );
    fs::write(&paths.log, "startup chatter\n").expect("log");
    assert!(!daemon::bind_failure_seen(&paths));
    fs::remove_file(&paths.log).expect("remove");
    assert!(
        !daemon::bind_failure_seen(&paths),
        "a missing log must not report a bind failure"
    );
}

// go: internal/daemon/runlog_atomic_test.go::TestTrimIfOversized_ReplacesLogWhole
#[test]
fn go_trim_if_oversized_replaces_log_whole() {
    use std::os::unix::fs::PermissionsExt;
    let (_d, paths) = isolate();
    fs::create_dir_all(&paths.dir).expect("run dir");
    fs::write(
        &paths.log,
        "x\n".repeat((daemon::RUN_LOG_MAX_BYTES / 2) as usize + 1024),
    )
    .expect("log");
    fs::set_permissions(&paths.log, fs::Permissions::from_mode(0o640)).expect("chmod");
    daemon::trim_if_oversized(&paths).expect("trim");
    let meta = fs::metadata(&paths.log).expect("stat");
    assert_eq!(
        meta.permissions().mode() & 0o777,
        0o640,
        "mode must be preserved"
    );
    assert!(meta.len() <= daemon::RUN_LOG_MAX_BYTES);
    for entry in fs::read_dir(&paths.dir).expect("readdir") {
        let name = entry.expect("entry").file_name();
        assert!(
            !name.to_string_lossy().starts_with(".tmp-"),
            "temp left behind: {name:?}"
        );
    }
}

/// Opens `port` after a delay, as a daemon does once its database is ready, and answers `/health`.
fn serve_later() -> String {
    let port = std::net::TcpListener::bind("127.0.0.1:0").expect("bind").local_addr().expect("addr").port();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(600));
        let listener = std::net::TcpListener::bind(("127.0.0.1", port)).expect("rebind");
        for mut stream in listener.incoming().flatten() {
            let _ = std::io::Read::read(&mut stream, &mut [0; 1024]);
            let _ = std::io::Write::write_all(&mut stream, b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n");
        }
    });
    format!("http://127.0.0.1:{port}")
}

#[test]
fn a_daemon_that_opens_its_port_after_the_limit_is_waited_for() {
    let (_d, paths) = isolate();
    let url = serve_later();
    daemon::wait_healthy(&paths, &url, std::process::id(), std::time::Duration::from_millis(50)).expect("waited");
}

#[test]
fn a_second_start_does_not_spawn_while_the_first_prepares() {
    let (_d, paths) = isolate();
    daemon::register(&paths).expect("register");
    let url = serve_later();
    let result = daemon::start(&paths, &url, &[]);
    assert!(
        matches!(result, Err(daemon::StartError::AlreadyRunning { pid, .. }) if pid == std::process::id()),
        "{result:?}"
    );
    assert_eq!(daemon::running_pid(&paths), Some(std::process::id()));
}
