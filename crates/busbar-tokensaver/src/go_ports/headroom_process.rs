use crate::headroom_lifecycle::{alive, managed_pid, parse_proxy_claim, pid_file, stop, write_pid};
use std::{path::Path, process::Child};

/// A process that stays alive for the duration of the test, so liveness checks have a real positive.
struct LiveProcess(Child);
impl LiveProcess {
    fn spawn() -> Self {
        Self(
            std::process::Command::new("sleep")
                .arg("30")
                .spawn()
                .expect("spawn helper process"),
        )
    }
    fn pid(&self) -> u32 {
        self.0.id()
    }
}
impl Drop for LiveProcess {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn write_proxy_pid_file(data_dir: &Path, content: &str) {
    std::fs::create_dir_all(data_dir.join("headroom")).expect("create headroom dir");
    std::fs::write(pid_file(data_dir), content).expect("write pid file");
}

// go: internal/headroom/process_pid_owner_test.go::TestGetManagedPidRejectsBareNumberClaim
#[test]
fn get_managed_pid_rejects_bare_number_claim() {
    let dir = tempfile::tempdir().expect("tempdir");
    let live = LiveProcess::spawn();
    write_proxy_pid_file(dir.path(), &live.pid().to_string());
    assert_eq!(
        managed_pid(dir.path()),
        None,
        "a bare-number claim naming live pid {}",
        live.pid()
    );
    assert!(
        !pid_file(dir.path()).exists(),
        "unverifiable pid file still present after the lookup"
    );
}

// go: internal/headroom/process_pid_owner_test.go::TestStopHeadroomProxyDoesNotSignalRecycledPID
#[tokio::test]
async fn stop_does_not_signal_recycled_pid() {
    let dir = tempfile::tempdir().expect("tempdir");
    let live = LiveProcess::spawn();
    write_proxy_pid_file(dir.path(), &live.pid().to_string());
    let res = stop(dir.path()).await.expect("stop");
    assert!(
        !res.stopped,
        "stop reported Stopped for a recycled pid {}",
        live.pid()
    );
    assert!(
        alive(live.pid()),
        "pid {} was signalled by stop: the stranger is dead",
        live.pid()
    );
}

// go: internal/headroom/process_pid_owner_test.go::TestGetManagedPidRejectsForeignExecutable
#[test]
fn get_managed_pid_rejects_foreign_executable() {
    let dir = tempfile::tempdir().expect("tempdir");
    let live = LiveProcess::spawn();
    let imposter = tempfile::tempdir()
        .expect("tempdir")
        .path()
        .join("not-the-proxy");
    write_proxy_pid_file(
        dir.path(),
        &format!("{} {}", live.pid(), imposter.display()),
    );
    assert_eq!(
        managed_pid(dir.path()),
        None,
        "pid {} runs a different executable",
        live.pid()
    );
}

// go: internal/headroom/process_pid_owner_test.go::TestStopHeadroomProxyStopsVerifiedProxy
#[tokio::test]
async fn stop_stops_verified_proxy() {
    let dir = tempfile::tempdir().expect("tempdir");
    let live = LiveProcess::spawn();
    let exe = std::fs::read_link(format!("/proc/{}/exe", live.pid())).expect("process image");
    write_proxy_pid_file(dir.path(), &format!("{} {}", live.pid(), exe.display()));
    assert_eq!(
        managed_pid(dir.path()),
        Some(live.pid()),
        "the verified pid"
    );
    let res = stop(dir.path()).await.expect("stop");
    assert!(
        res.stopped && res.pid == Some(live.pid()),
        "stop reached the verified proxy"
    );
}

// go: internal/headroom/process_pid_owner_test.go::TestParseProxyClaim
#[test]
fn parse_proxy_claim_cases() {
    let me = "/usr/local/bin/headroom";
    for (name, raw, pid, exe) in [
        (
            "pid with its executable verifies",
            format!("20130 {me}\n"),
            20130,
            me,
        ),
        (
            "bare pid parses without an identity",
            "20130\n".to_owned(),
            20130,
            "",
        ),
        ("missing file is not a claim", String::new(), 0, ""),
        ("malformed pid is not a claim", "not-a-pid\n".into(), 0, ""),
        ("zero is not a claim", format!("0 {me}"), 0, ""),
        ("negative pid is not a claim", format!("-1 {me}"), 0, ""),
        (
            "windows Program Files path with spaces",
            "20130 C:\\Program Files\\headroom\\headroom.exe\r\n".into(),
            20130,
            "C:\\Program Files\\headroom\\headroom.exe",
        ),
        (
            "posix path with spaces",
            "20130 /Users/Alice Smith/bin/headroom\n".into(),
            20130,
            "/Users/Alice Smith/bin/headroom",
        ),
    ] {
        let got = parse_proxy_claim(&raw);
        assert_eq!((got.pid, got.exe.as_str()), (pid, exe), "{name}");
    }
}

// go: internal/headroom/process_atomic_test.go::TestWritePid_AtomicReplace
#[test]
fn write_pid_atomic_replace() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().expect("tempdir");
    let exe = "/usr/local/bin/headroom";
    write_pid(dir.path(), 111, Some(exe)).expect("write_pid");
    let path = pid_file(dir.path());
    let claim = parse_proxy_claim(&std::fs::read_to_string(&path).expect("read"));
    assert_eq!((claim.pid, claim.exe.as_str()), (111, exe));
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).expect("chmod");
    write_pid(dir.path(), 222, Some(exe)).expect("write_pid (second)");
    let mode = std::fs::metadata(&path).expect("stat").permissions().mode() & 0o777;
    assert_eq!(mode, 0o640, "mode must be preserved");
    let claim = parse_proxy_claim(&std::fs::read_to_string(&path).expect("read"));
    assert_eq!((claim.pid, claim.exe.as_str()), (222, exe));
    for entry in std::fs::read_dir(path.parent().expect("parent")).expect("readdir") {
        let name = entry
            .expect("entry")
            .file_name()
            .to_string_lossy()
            .into_owned();
        assert!(!name.starts_with(".tmp-"), "temp file left behind: {name}");
    }
}
