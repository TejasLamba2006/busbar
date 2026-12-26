use nr_server::Config;
use std::path::PathBuf;

// go: internal/app/app_test.go::TestProvideConfigValue_Nil
#[test]
fn go_config_db_path() {
    let config = Config {
        host: String::new(),
        port: 20130,
        data_dir: PathBuf::from("/tmp/rs-router-go-app"),
        jwt_secret: None,
        initial_password: None,
        ..Default::default()
    };
    assert_eq!(
        config.db_path(),
        PathBuf::from("/tmp/rs-router-go-app/db/data.sqlite")
    );
}
