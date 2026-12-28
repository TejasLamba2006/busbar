#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::{fs, path::Path};

use busbar_core::atomicfile::write_file;

#[cfg(unix)]
fn mode(p: &Path) -> u32 {
    fs::metadata(p).expect("stat").permissions().mode() & 0o777
}

fn no_temp_left(dir: &Path) {
    for entry in fs::read_dir(dir).expect("readdir") {
        let name = entry.expect("entry").file_name();
        assert!(
            !name.to_string_lossy().starts_with(".tmp-"),
            "temp left behind: {name:?}"
        );
    }
}

// go: internal/atomicfile/atomicfile_test.go::TestWriteFile_ZeroPermIsOwnerOnly
#[cfg(unix)]
#[test]
fn go_write_file_zero_perm_is_owner_only() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("jwt-secret");
    write_file(&path, b"synthetic", 0).expect("write");
    assert_eq!(mode(&path), 0o600);
}

// go: internal/atomicfile/atomicfile_test.go::TestWriteFile_RenameFailureKeepsOriginal
#[test]
fn go_write_file_rename_failure_keeps_original() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("state.json");
    fs::write(&path, "original-content").expect("seed");
    let blocker = dir.path().join("blocked");
    fs::create_dir(&blocker).expect("blocker");
    write_file(&blocker, b"new", 0o600).expect_err("rename onto a directory must fail");
    assert_eq!(fs::read_to_string(&path).expect("read"), "original-content");
    no_temp_left(dir.path());
}

// go: internal/atomicfile/atomicfile_test.go::TestWriteFile_ReplacesContentWhole
#[test]
fn go_write_file_replaces_content_whole() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("model-catalog.json");
    fs::write(&path, r#"{"syncedAt":"old"}"#).expect("seed");
    write_file(&path, br#"{"syncedAt":"new"}"#, 0o644).expect("write");
    assert_eq!(
        fs::read_to_string(&path).expect("read"),
        r#"{"syncedAt":"new"}"#
    );
    no_temp_left(dir.path());
}

// go: internal/atomicfile/atomicfile_test.go::TestWriteFile_CreatesParentOwnerOnly
#[cfg(unix)]
#[test]
fn go_write_file_creates_parent_owner_only() {
    let root = tempfile::tempdir().expect("tempdir");
    let path = root.path().join("auth").join("cli-secret");
    write_file(&path, b"synthetic", 0o600).expect("write");
    assert_eq!(mode(path.parent().expect("parent")), 0o700);
    no_temp_left(path.parent().expect("parent"));
}

// go: internal/atomicfile/atomicfile_test.go::TestWriteFile_RejectsEmptyPath
#[test]
fn go_write_file_rejects_empty_path() {
    write_file(Path::new(""), b"x", 0o600).expect_err("empty path refused");
}

// go: internal/atomicfile/atomicfile_posix_test.go::TestWriteFile_NewFileGetsRequestedMode
#[cfg(unix)]
#[test]
fn go_write_file_new_file_gets_requested_mode() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("cli-secret");
    write_file(&path, b"synthetic-value", 0o600).expect("write");
    assert_eq!(mode(&path), 0o600);
    no_temp_left(dir.path());
}

// go: internal/atomicfile/atomicfile_posix_test.go::TestWriteFile_PreservesExistingMode
#[cfg(unix)]
#[test]
fn go_write_file_preserves_existing_mode() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("credentials.json");
    fs::write(&path, "original").expect("seed");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).expect("chmod");
    write_file(&path, b"replacement", 0o600).expect("write");
    assert_eq!(mode(&path), 0o640);
    assert_eq!(fs::read_to_string(&path).expect("read"), "replacement");
    no_temp_left(dir.path());
}
