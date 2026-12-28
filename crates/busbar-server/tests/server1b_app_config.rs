use busbar_core::config::{Config, EnvSource};
use std::{collections::HashMap, path::PathBuf};

// go: internal/app/app_test.go::TestConfigModule
#[test]
fn app_config_uses_environment_settings() {
    let env = HashMap::from([
        ("HOST".to_owned(), "127.0.0.1".to_owned()),
        ("PORT".to_owned(), "20145".to_owned()),
        ("DATA_DIR".to_owned(), "/tmp/router-config-test".to_owned()),
        ("RTK_ENABLED".to_owned(), "false".to_owned()),
    ]);
    let config = Config::from_source(&EnvSource::new(|_| None, env), &[]);
    assert_eq!(config.host, "127.0.0.1");
    assert_eq!(config.port, 20145);
    assert_eq!(config.data_dir, PathBuf::from("/tmp/router-config-test"));
    assert!(!config.rtk_enabled);
    assert_eq!(config.cli.rtk, Some(false));
}

// go: internal/app/app_test.go::TestProvideServer_WithHost
#[test]
fn server_uses_configured_host() {
    let config = Config {
        host: "127.0.0.1".to_owned(),
        ..Config::default()
    };
    assert_eq!(config.bind_host(), "127.0.0.1");
}
