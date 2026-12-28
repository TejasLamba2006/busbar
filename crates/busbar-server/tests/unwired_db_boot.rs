use std::os::unix::fs::PermissionsExt;

// Go app/database.go ProvideDatabase: modes are re-asserted once the schema bootstrap wrote the sidecars.
#[test]
fn boot_restricts_sqlite_sidecars_after_schema_bootstrap() {
    let directory = tempfile::tempdir().expect("data dir");
    let config = busbar_server::Config {
        port: 0,
        data_dir: directory.path().to_owned(),
        jwt_secret: Some("db-boot-secret".into()),
        initial_password: None,
        ..busbar_server::Config::default()
    };
    let database = config.db_path();
    let _state = busbar_server::AppState::open(config).expect("app state");
    let mut checked = 0;
    for suffix in ["-wal", "-shm"] {
        let mut name = database.clone().into_os_string();
        name.push(suffix);
        let Ok(meta) = std::fs::metadata(&name) else {
            continue;
        };
        assert_eq!(meta.permissions().mode() & 0o777, 0o600, "{name:?}");
        checked += 1;
    }
    assert!(checked > 0, "the schema bootstrap leaves a -wal or -shm sidecar behind");
}
