use busbar_core::config::{CliParams, Config, EnvSource};
use std::collections::HashMap;

// go: internal/app/app_test.go::TestCLIParams
#[test]
fn cli_params_defaults_and_environment_overrides() {
    let defaults = Config::default();
    assert!(defaults.rtk_enabled);
    assert!(!defaults.adhd_enabled);

    let env = HashMap::from([
        ("RTK_ENABLED".to_owned(), "false".to_owned()),
        ("ADHD_ENABLED".to_owned(), "true".to_owned()),
    ]);
    let params = CliParams::from_env_source(&EnvSource::new(|_| None, env));
    assert_eq!(params.rtk, Some(false));
    assert_eq!(params.adhd, Some(true));
}
