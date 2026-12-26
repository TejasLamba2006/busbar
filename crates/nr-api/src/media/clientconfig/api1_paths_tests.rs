use super::*;

#[test]
// go: internal/clientconfig/paths_test.go::TestPathResolution
fn path_resolution_uses_expected_locations_and_guard_bases() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path().to_path_buf();
    for tool in ALL {
        let options = Options {
            home: home.to_string_lossy().into_owned(),
            ..Options::default()
        };
        let targets = tool.paths(&options).unwrap();
        assert!(!targets.is_empty());
        for target in targets {
            assert!(target.path.is_absolute());
            assert!(!target.path.to_string_lossy().contains("$HOME"));
            assert_ne!(target.dir, home);
            assert!(target.path.starts_with(&target.dir));
            let suffix = target.path.strip_prefix(&home).unwrap();
            assert!(!suffix.to_string_lossy().contains('~'));
        }
    }
}

#[test]
// go: internal/clientconfig/paths_test.go::TestPathResolutionXDG
fn path_resolution_honors_xdg_config_home() {
    let home = tempfile::tempdir().unwrap();
    let xdg = tempfile::tempdir().unwrap();
    let _env = env::scoped(&[("XDG_CONFIG_HOME", xdg.path().to_str().unwrap())]);
    for tool in [Tool::Crush, Tool::OpenCode] {
        let options = Options {
            home: home.path().to_string_lossy().into_owned(),
            ..Options::default()
        };
        assert!(
            tool.paths(&options).unwrap()[0]
                .path
                .starts_with(xdg.path())
        );
    }
}

#[test]
// go: internal/clientconfig/paths_test.go::TestPiPathsLegacyFallback
fn pi_paths_legacy_file_is_used_only_without_agent_scoped_file() {
    let home = tempfile::tempdir().unwrap();
    let options = Options {
        home: home.path().to_string_lossy().into_owned(),
        ..Options::default()
    };
    let legacy = home.path().join(".pi/models.json");
    std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
    std::fs::write(&legacy, "{}").unwrap();
    assert_eq!(Tool::Pi.paths(&options).unwrap()[0].path, legacy);
    let agent = home.path().join(".pi/agent/models.json");
    std::fs::create_dir_all(agent.parent().unwrap()).unwrap();
    std::fs::write(&agent, "{}").unwrap();
    assert_eq!(Tool::Pi.paths(&options).unwrap()[0].path, agent);
}
