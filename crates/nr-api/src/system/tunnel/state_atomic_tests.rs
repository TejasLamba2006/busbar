//! Ports of `internal/tunnel/state_atomic_test.go`.

#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;

use super::pid::{load_pid, save_pid};
use super::state::{MODE_QUICK, Paths, State, load_state, save_state};

fn assert_no_temp_files(paths: &Paths) {
    for entry in std::fs::read_dir(paths.tunnel_dir()).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        assert!(!name.starts_with(".tmp-"), "temp file left behind: {name}");
    }
}

// go: internal/tunnel/state_atomic_test.go::TestSaveState_KeepsModeAndLeavesNoTemp
#[test]
fn save_state_keeps_mode_and_leaves_no_temp() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::new(dir.path());
    std::fs::create_dir_all(paths.tunnel_dir()).unwrap();
    let path = paths.state_file();
    std::fs::write(&path, r#"{"shortId":"old"}"#).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();

    let want = State::new("gwtest", "https://abc.trycloudflare.com", MODE_QUICK);
    save_state(&paths, &want).unwrap();
    assert_eq!(load_state(&paths), Some(want));
    let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o640, "mode {mode:o}, want 640 preserved");
    assert_no_temp_files(&paths);
}

// go: internal/tunnel/state_atomic_test.go::TestSavePID_WritesOwnerOnlyNoTemp
#[test]
fn save_pid_writes_owner_only_no_temp() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::new(dir.path());
    save_pid(&paths, 4242).unwrap();
    let mode = std::fs::metadata(paths.pid_file()).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "mode {mode:o}, want 600");
    assert_eq!(load_pid(&paths), 4242);
    assert_no_temp_files(&paths);
}
