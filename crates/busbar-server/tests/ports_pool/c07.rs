//! Batch of ported Go tests.

#[cfg(target_os = "macos")]
// go: internal/proc/executable_darwin_test.go::TestExecutableDarwinUsesRequestedPID
#[test]
fn go_executable_darwin_uses_requested_pid() {
    use std::process::Command;

    let self_path = busbar_server::proc::self_executable().expect("self executable");
    let own_pid = i64::from(std::process::id());
    let got = busbar_server::proc::executable(own_pid).expect("image of self");
    assert!(busbar_server::proc::same_executable(&got, &self_path));

    let mut child = Command::new("/bin/sleep")
        .arg("30")
        .spawn()
        .expect("start sleep child");
    let child_pid = i64::from(child.id());
    let result = busbar_server::proc::executable(child_pid);
    child.kill().expect("kill sleep child");
    child.wait().expect("wait for sleep child");

    let child_path = result.expect("image of child");
    assert!(
        busbar_server::proc::same_executable(&child_path, std::path::Path::new("/bin/sleep")),
        "child image {child_path:?} should resolve to /bin/sleep"
    );
    assert!(
        !busbar_server::proc::same_executable(&child_path, &self_path),
        "child image {child_path:?} should differ from self {self_path:?}"
    );
}
