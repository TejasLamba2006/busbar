use std::{
    path::Path,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use busbar_server::proc;

struct Live(Child);

impl Drop for Live {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A copy of this test binary running only the sleep helper below.
fn long_lived() -> Live {
    let exe = std::env::current_exe().expect("test binary");
    Live(
        Command::new(exe)
            .args(["--exact", "proc_sleep_helper", "--nocapture"])
            .env("BUSBAR_PROC_HELPER", "1")
            .stdout(Stdio::null())
            .spawn()
            .expect("start helper"),
    )
}

/// The payload `long_lived` spawns; it only sleeps when it is that child.
#[test]
fn proc_sleep_helper() {
    if std::env::var("BUSBAR_PROC_HELPER").is_ok_and(|v| v == "1") {
        std::thread::sleep(Duration::from_secs(60));
    }
}

// go: internal/proc/proc_test.go::TestAliveRejectsDeadAndInvalidPIDs
#[test]
fn go_alive_rejects_dead_and_invalid_pids() {
    assert!(!proc::alive(0) && !proc::alive(-1));
    let dead = (4_000_000..4_002_000)
        .find(|p| !proc::alive(*p))
        .expect("an unused PID");
    assert!(!proc::alive(dead));
}

// go: internal/proc/proc_test.go::TestAliveReportsRunningProcess
#[test]
fn go_alive_reports_running_process() {
    let live = long_lived();
    assert!(proc::alive(i64::from(live.0.id())));
}

// go: internal/proc/proc_test.go::TestTerminateEndsProcess
#[test]
fn go_terminate_ends_process() {
    let mut live = long_lived();
    let pid = i64::from(live.0.id());
    let deadline = Instant::now() + Duration::from_secs(2);
    while !proc::alive(pid) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    // Reap in the background like Go's `cmd.Wait()` goroutine, so the child is not a zombie.
    let waiter = std::thread::spawn(move || {
        let _ = live.0.wait();
        live
    });
    assert!(
        proc::terminate(pid, 2000),
        "Terminate reported the process is still alive"
    );
    assert!(
        !proc::alive(pid),
        "Terminate returned but the process is still running"
    );
    drop(waiter.join());
}

// go: internal/proc/proc_test.go::TestTerminateDeadProcessIsAlreadyDone
#[test]
fn go_terminate_dead_process_is_already_done() {
    assert!(proc::terminate(0, 100), "nothing to stop is success");
}

// go: internal/proc/proc_test.go::TestSelfExecutable
#[test]
fn go_self_executable() {
    assert!(
        !proc::self_executable()
            .expect("self executable")
            .as_os_str()
            .is_empty()
    );
}

// go: internal/proc/proc_test.go::TestForceKill_InvalidPIDs
#[test]
fn go_force_kill_invalid_pids() {
    assert!(proc::force_kill(0).is_err());
    assert!(proc::force_kill(-1).is_err());
}

// go: internal/proc/proc_test.go::TestResolveImagePath_EmptyAndEdge
#[test]
fn go_resolve_image_path_empty_and_edge() {
    assert_eq!(proc::resolve_image_path(Path::new("")), Path::new(""));
    assert_eq!(proc::resolve_image_path(Path::new("   ")), Path::new(""));
}

// go: internal/proc/proc_test.go::TestWaitExit_Timeout
#[test]
fn go_wait_exit_timeout() {
    let live = long_lived();
    assert!(
        !proc::wait_exit(i64::from(live.0.id()), 1),
        "wait on a live process must time out"
    );
}

// go: internal/proc/executable_test.go::TestExecutable_ReportsSelfForLiveChild
#[test]
fn go_executable_reports_self_for_live_child() {
    let live = long_lived();
    let path = proc::executable(i64::from(live.0.id())).expect("image of the live child");
    assert!(!path.as_os_str().is_empty());
    let own = proc::self_executable().expect("self");
    assert!(proc::same_executable(&path, &own), "{path:?} vs {own:?}");
}

// go: internal/proc/executable_test.go::TestExecutable_RejectsInvalidPID
#[test]
fn go_executable_rejects_invalid_pid() {
    assert!(proc::executable(0).is_err());
    assert!(proc::executable(-1).is_err());
}

// go: internal/proc/executable_test.go::TestSameExecutable
#[test]
fn go_same_executable() {
    let me = proc::self_executable().expect("self");
    assert!(proc::same_executable(&me, &me));

    assert!(!proc::same_executable(&me, Path::new("")));
    assert!(!proc::same_executable(Path::new(""), &me));
    assert!(!proc::same_executable(
        &me,
        Path::new("/definitely/not/this/binary")
    ));
}

/// `busbar restart` after `npm install -g` must still find the server that runs the old files.
#[cfg(target_os = "linux")]
#[test]
fn a_server_whose_files_npm_replaced_is_still_ours() {
    let native = "node_modules/busbar-ai-native-linux-x64/native/busbar";
    let installed = format!("/p/lib/node_modules/busbar-ai/{native}");
    let running = format!("/p/lib/node_modules/.busbar-ai-uZgc95dz/{native} (deleted)");
    assert!(proc::same_executable(Path::new(&running), Path::new(&installed)));
    let other = format!("/p/lib/node_modules/.other-ai-uZgc95dz/{native} (deleted)");
    assert!(!proc::same_executable(Path::new(&other), Path::new(&installed)));
}

// go: internal/proc/executable_test.go::TestExecutable_DeadProcessHasNoPath
#[test]
fn go_executable_dead_process_has_no_path() {
    let mut child = long_lived();
    let dead = i64::from(child.0.id());
    child.0.kill().expect("kill");
    child.0.wait().expect("wait");
    assert!(proc::executable(dead).is_err());
}
