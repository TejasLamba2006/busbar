use super::*;
use std::{fs, os::unix::fs::PermissionsExt};

use super::write::{apply_one, write_backup, write_backup_with_stem};
fn target(path: &std::path::Path) -> TargetFile {
    TargetFile {
        path: path.to_owned(),
        dir: path.parent().unwrap().to_owned(),
        format: Format::Jsonc,
        purpose: "test",
    }
}

fn plan(file: TargetFile, edits: Vec<Edit>) -> FilePlan {
    FilePlan {
        file,
        edits,
        remove_file: false,
    }
}

fn string_edit(value: &str) -> Edit {
    Edit {
        path: vec!["key".into()],
        op: Op::Str(value.into()),
        create: true,
    }
}

#[test]
// go: internal/clientconfig/atomicwrite_posix_test.go::TestWriteFileAtomic_NewFileIsOwnerOnly
fn new_config_file_has_owner_only_permissions() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("new.json");
    fs::write(dir.path().join("seed"), "").unwrap();
    super::apply_one(&plan(target(&path), vec![string_edit("secret")])).unwrap();
    assert_eq!(
        fs::metadata(path).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[test]
// go: internal/clientconfig/atomicwrite_posix_test.go::TestWriteFileAtomic_PreservesExistingMode
fn replacement_preserves_existing_permissions() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    fs::write(&path, "{\"key\":\"old\"}").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
    super::apply_one(&plan(target(&path), vec![string_edit("new")])).unwrap();
    assert_eq!(
        fs::metadata(path).unwrap().permissions().mode() & 0o777,
        0o640
    );
}

#[test]
// go: internal/clientconfig/atomicwrite_posix_test.go::TestWriteExclusiveBackup_ModeIgnoresUmask
fn backup_mode_is_owner_only_despite_umask() {
    const CHILD: &str = "RS_ROUTER_TEST_UMASK_CHILD";
    if std::env::var_os(CHILD).is_some() {
        let dir = tempfile::tempdir().unwrap();
        unsafe { libc::umask(0o277) };
        let name = super::write_backup(dir.path(), "settings.json", b"secret").unwrap();
        assert_eq!(fs::metadata(dir.path().join(name)).unwrap().permissions().mode() & 0o777, 0o600);
        return;
    }
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .arg("backup_mode_is_owner_only_despite_umask")
        .env(CHILD, "1")
        .status()
        .unwrap();
    assert!(status.success());
}

#[test]
// go: internal/clientconfig/atomicwrite_test.go::TestWriteFileAtomic_ReplacesContent
fn atomic_write_replaces_full_content() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    fs::write(&path, "{\"key\":\"old\"}").unwrap();
    super::apply_one(&plan(target(&path), vec![string_edit("replacement")])).unwrap();
    let contents = fs::read_to_string(path).unwrap();
    assert!(contents.contains("replacement"));
    assert!(!contents.contains("old"));
}

#[test]
// go: internal/clientconfig/atomicwrite_test.go::TestWriteFileAtomic_WriteFailsMidway
fn atomic_write_failure_keeps_original_and_cleans_temp_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    fs::write(&path, b"original").unwrap();
    let result = super::write::write_atomic_with(
        &path, b"replacement", true,
        |temp, content| { use std::io::Write as _; temp.write_all(&content[..3])?; Err(std::io::Error::from_raw_os_error(libc::EIO)) },
        |_| panic!("failed write must not sync"),
        |_, _| panic!("failed write must not rename"),
    );
    assert_eq!(result.unwrap_err().raw_os_error(), Some(libc::EIO));
    assert_eq!(fs::read(&path).unwrap(), b"original");
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
// go: internal/clientconfig/atomicwrite_test.go::TestWriteFileAtomic_SyncFails
fn atomic_sync_failure_keeps_original_and_cleans_temp_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    fs::write(&path, b"original").unwrap();
    let result = super::write::write_atomic_with(
        &path, b"replacement", true,
        |temp, content| { use std::io::Write as _; temp.write_all(content) },
        |_| Err(std::io::Error::from_raw_os_error(libc::EIO)),
        |_, _| panic!("failed sync must not rename"),
    );
    assert_eq!(result.unwrap_err().raw_os_error(), Some(libc::EIO));
    assert_eq!(fs::read(&path).unwrap(), b"original");
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
// go: internal/clientconfig/atomicwrite_test.go::TestWriteFileAtomic_RenameFails
fn atomic_rename_failure_keeps_original_and_cleans_temp_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    fs::write(&path, b"original").unwrap();
    let result = super::write::write_atomic_with(
        &path, b"replacement", true,
        |temp, content| { use std::io::Write as _; temp.write_all(content) },
        |temp| temp.as_file().sync_all(),
        |_, _| Err(std::io::Error::from_raw_os_error(libc::EACCES)),
    );
    assert_eq!(result.unwrap_err().raw_os_error(), Some(libc::EACCES));
    assert_eq!(fs::read(&path).unwrap(), b"original");
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}
#[test]
// go: internal/clientconfig/atomicwrite_test.go::TestCreateTemp_SameDirectoryAsTarget
fn atomic_replace_keeps_target_in_its_directory() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    fs::write(&path, "{\"key\":\"old\"}").unwrap();
    super::apply_one(&plan(target(&path), vec![string_edit("new")])).unwrap();
    assert!(path.exists());
    assert_eq!(
        fs::read_dir(dir.path())
            .unwrap()
            .filter_map(std::result::Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().starts_with(".9router-"))
            .count(),
        0
    );
}

#[test]
// go: internal/clientconfig/concurrent_test.go::TestWriteFileAtomic_ConcurrentWritersLeaveOneCompleteFile
fn concurrent_atomic_writers_leave_one_complete_file_and_backup() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    fs::write(&path, r#"{"key":"original"}"#).unwrap();
    let plans = ["a".repeat(4096), "b".repeat(4096)].map(|body| {
        let escaped = quote(&body);
        plan(target(&path), vec![Edit {
            path: vec!["key".into()],
            op: Op::Literal(escaped),
            create: true,
        }])
    });
    let start = std::sync::Barrier::new(plans.len() + 1);
    std::thread::scope(|scope| {
        for plan in &plans {
            scope.spawn(move || {
                start.wait();
                let _ = super::apply_one(plan);
            });
        }
        start.wait();
    });
    let final_contents = fs::read_to_string(&path).unwrap();
    let config: serde_json::Value = serde_json::from_str(&final_contents).unwrap();
    assert!(config["key"] == "a".repeat(4096) || config["key"] == "b".repeat(4096));
    assert_eq!(
        fs::read_dir(dir.path())
            .unwrap()
            .filter_map(std::result::Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().starts_with(".9router-"))
            .count(),
        0
    );
    assert!(fs::read_dir(dir.path()).unwrap().any(|entry| {
        let entry = entry.unwrap();
        entry.file_name().to_string_lossy().contains(".bak.")
            && fs::read(entry.path()).unwrap() == br#"{"key":"original"}"#
    }));
}

#[test]
// go: internal/clientconfig/backup_test.go::TestWriteExclusiveBackup_SecondCallDoesNotOverwriteFirst
fn repeated_backups_use_distinct_files_and_keep_original_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let first = super::write_backup(dir.path(), "settings.json", b"v1").unwrap();
    let second = super::write_backup(dir.path(), "settings.json", b"v2").unwrap();
    assert_ne!(first, second);
    assert_eq!(fs::read(dir.path().join(first)).unwrap(), b"v1");
}

#[test]
// go: internal/clientconfig/backup_test.go::TestWriteExclusiveBackup_NameHasNoColon
fn backup_names_contain_no_colon() {
    let dir = tempfile::tempdir().unwrap();
    let name = super::write_backup(dir.path(), "settings.json", b"secret").unwrap();
    assert!(!name.contains(':'));
}

#[test]
// go: internal/clientconfig/backup_test.go::TestWriteExclusiveBackup_CollisionPicksSuffix
fn backup_collision_uses_first_free_suffix_without_replacing_existing_data() {
    let dir = tempfile::tempdir().unwrap();
    let stem = "settings.json.bak.20261019T101532.123456789Z";
    fs::write(dir.path().join(stem), b"old").unwrap();

    let name = write_backup_with_stem(dir.path(), "settings.json", b"new", stem).unwrap();
    assert_eq!(name, format!("{stem}-1"));
    assert_eq!(fs::read(dir.path().join(stem)).unwrap(), b"old");
    assert_eq!(fs::read(dir.path().join(name)).unwrap(), b"new");
}

#[test]
// go: internal/clientconfig/backup_test.go::TestWriteExclusiveBackup_CollisionExhausted
fn backup_collision_exhaustion_leaves_all_existing_files_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let stem = "settings.json.bak.20261019T101532.123456789Z";
    for attempt in 0..8 {
        let name = if attempt == 0 { stem.to_owned() } else { format!("{stem}-{attempt}") };
        fs::write(dir.path().join(name), b"occupied").unwrap();
    }

    let error = write_backup_with_stem(dir.path(), "settings.json", b"new", stem).unwrap_err();
    assert!(matches!(error, WriteError::BackupCollision(detail) if detail.contains("backup name collision")));
    let entries = fs::read_dir(dir.path()).unwrap().collect::<Result<Vec<_>, _>>().unwrap();
    assert_eq!(entries.len(), 8);
    for entry in entries {
        assert_eq!(fs::read(entry.path()).unwrap(), b"occupied");
    }
}

#[test]
// go: internal/clientconfig/large_file_warning_test.go::TestWriteFileAtomic_WarnsAboveLargeFileThreshold
fn large_client_config_write_is_not_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    fs::write(dir.path().join("seed"), "").unwrap();
    let contents = "x".repeat(1024 * 1024 + 1);
    let plan = FilePlan {
        file: target(&path),
        edits: vec![Edit { path: vec!["key".into()], op: Op::Str(contents.clone()), create: true }],
        remove_file: false,
    };
    apply_one(&plan).unwrap();
    assert!(fs::metadata(path).unwrap().len() > 1024 * 1024);
}
