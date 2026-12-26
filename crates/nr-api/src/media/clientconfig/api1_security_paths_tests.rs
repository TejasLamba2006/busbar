use super::*;

#[test]
// go: internal/clientconfig/safefile_test.go::TestResolveGuard_AcceptsNewFileUnderExistingAncestor
fn new_target_is_accepted_under_existing_directory() {
    let dir = tempfile::tempdir().unwrap();
    let target_path = dir.path().join("a/b/new.json");
    std::fs::create_dir_all(target_path.parent().unwrap()).unwrap();
    let target = TargetFile {
        path: target_path.clone(),
        dir: dir.path().join("a/b"),
        format: Format::Jsonc,
        purpose: "test",
    };
    assert!(!super::write::guard(&target).unwrap());
    assert!(!target_path.exists());
}

#[test]
// go: internal/clientconfig/safefile_test.go::TestResolveGuard_ExistingFileSetsExisted
fn guard_recognizes_existing_regular_target() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    std::fs::write(&path, "{}").unwrap();
    assert!(
        super::write::guard(&TargetFile {
            path,
            dir: dir.path().to_owned(),
            format: Format::Jsonc,
            purpose: "test"
        })
        .unwrap()
    );
}

#[test]
// go: internal/clientconfig/safefile_test.go::TestResolveGuard_MissingBaseIsTypedAndNotCreated
fn guard_refuses_missing_base_without_creating_it() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing");
    let error = super::write::guard(&TargetFile {
        path: missing.join("settings.json"),
        dir: missing.clone(),
        format: Format::Jsonc,
        purpose: "test",
    })
    .unwrap_err();
    assert!(matches!(error, super::write::WriteError::BaseMissing(_)));
    assert!(!missing.exists());
}

#[test]
// go: internal/clientconfig/safefile_test.go::TestResolveGuard_RejectsDotDot
fn guard_refuses_dotdot_escape() {
    let base = tempfile::tempdir().unwrap();
    let parent = tempfile::tempdir().unwrap();
    let path = parent.path().join("outside.json");
    let target = TargetFile {
        path,
        dir: base.path().to_owned(),
        format: Format::Jsonc,
        purpose: "test",
    };
    assert!(super::write::guard(&target).is_err());
    assert!(std::fs::canonicalize(&target.dir).is_ok());
}

#[test]
// go: internal/clientconfig/safefile_test.go::TestResolveGuard_RejectsDeviceNamesAndADS
fn guard_refuses_device_names_and_ads_spellings() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["CON", "nul.txt", "a\\NUL", "a/file:stream", "a/COM1.log"] {
        let target = TargetFile {
            path: dir.path().join(name),
            dir: dir.path().to_owned(),
            format: Format::Jsonc,
            purpose: "test",
        };
        assert!(super::write::guard(&target).is_err(), "accepted {name}");
    }
}

#[test]
// go: internal/clientconfig/safefile_test.go::TestResolveGuard_RejectsAbsoluteAndEmpty
fn guard_rejects_absolute_and_empty_targets() {
    let dir = tempfile::tempdir().unwrap();
    for target_path in [dir.path().join("nested/file.json"), dir.path().join("")] {
        let target = TargetFile {
            path: target_path,
            dir: dir.path().to_owned(),
            format: Format::Jsonc,
            purpose: "test",
        };
        assert!(super::write::guard(&target).is_err());
    }
}

#[test]
// go: internal/clientconfig/safefile_test.go::TestResolveGuard_RejectsNonRegularTarget
fn guard_rejects_directory_as_target_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("folder");
    std::fs::create_dir(&path).unwrap();
    assert!(
        super::write::guard(&TargetFile {
            path,
            dir: dir.path().to_owned(),
            format: Format::Jsonc,
            purpose: "test"
        })
        .is_err()
    );
}

#[cfg(unix)]
#[test]
// go: internal/clientconfig/safefile_posix_test.go::TestResolveGuard_FinalComponentSymlinkRefused
fn guard_refuses_symlink_target() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("real.json");
    std::fs::write(&real, "{}").unwrap();
    let link = dir.path().join("link.json");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    assert!(
        super::write::guard(&TargetFile {
            path: link,
            dir: dir.path().to_owned(),
            format: Format::Jsonc,
            purpose: "test"
        })
        .is_err()
    );
}


#[cfg(unix)]
#[test]
// go: internal/clientconfig/safefile_posix_test.go::TestResolveGuard_AncestorSymlinkOutOfBase
fn guard_rejects_parent_symlink_escape() {
    let base = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(outside.path(), base.path().join("evil")).unwrap();
    let target = TargetFile {
        path: base.path().join("evil/passwd"),
        dir: base.path().to_owned(),
        format: Format::Jsonc,
        purpose: "test",
    };
    assert!(super::write::guard(&target).is_err());
    assert!(!outside.path().join("passwd").exists());
}






#[test]
// go: internal/clientconfig/safefile_test.go::TestResolveGuard_DoesNotTouchOutsideCanary
fn rejected_paths_never_change_outside_canary() {
    let base = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let canary = outside.path().join("canary.txt");
    std::fs::write(&canary, "untouched").unwrap();
    let before = std::fs::metadata(&canary).unwrap();
    for rel in ["../outside/canary.txt", "a/../../outside/canary.txt", "NUL"] {
        let target = TargetFile {
            path: base.path().join(rel),
            dir: base.path().to_owned(),
            format: Format::Jsonc,
            purpose: "test",
        };
        assert!(super::write::guard(&target).is_err());
    }
    let after = std::fs::metadata(&canary).unwrap();
    assert_eq!(after.len(), before.len());
    assert_eq!(std::fs::read(&canary).unwrap(), b"untouched");
}

#[cfg(unix)]
#[test]
// go: internal/clientconfig/safefile_posix_test.go::TestResolveGuard_AncestorSymlinkInsideBase
fn guard_accepts_parent_symlink_when_it_resolves_inside_base() {
    let base = tempfile::tempdir().unwrap();
    std::fs::create_dir(base.path().join("sub")).unwrap();
    std::os::unix::fs::symlink("sub", base.path().join("link")).unwrap();
    let target = TargetFile {
        path: base.path().join("link/config.json"),
        dir: base.path().join("link"),
        format: Format::Jsonc,
        purpose: "test",
    };
    assert!(!super::write::guard(&target).unwrap());
}

#[cfg(unix)]
#[test]
// go: internal/clientconfig/safefile_posix_test.go::TestResolveGuard_DeepAncestorSymlinkOutOfBase
fn guard_rejects_deep_parent_directory_symlink_escape() {
    let base = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(outside.path(), base.path().join("a")).unwrap();
    let target = TargetFile {
        path: base.path().join("a/b/c/new.json"),
        dir: base.path().join("a/b/c"),
        format: Format::Jsonc,
        purpose: "test",
    };
    assert!(super::write::guard(&target).is_err());
}
