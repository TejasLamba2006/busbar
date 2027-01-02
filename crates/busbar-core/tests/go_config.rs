use std::{collections::HashMap, fs, path::PathBuf};

use busbar_core::config::{Config, DEFAULT_PORT, EnvSource, parse_dotenv, resolve_data_dir_with};

fn os_env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> + 'static {
    let map: HashMap<String, String> = pairs
        .iter()
        .map(|(k, v)| ((*k).into(), (*v).into()))
        .collect();
    move |k| map.get(k).cloned()
}

fn load(os: &[(&str, &str)], dotenv: &str) -> Config {
    let src = EnvSource::new(os_env(os), parse_dotenv(dotenv));
    Config::from_source(&src, &[])
}

// go: internal/config/config_test.go::TestLoadConfig
#[test]
fn go_load_config() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cfg = load(
        &[
            ("PORT", "20129"),
            ("DATA_DIR", dir.path().to_str().expect("utf8")),
            ("JWT_SECRET", "test-secret-value-123456"),
            ("INITIAL_PASSWORD", "custom-password"),
            ("API_KEY_SECRET", "custom-api-key-secret"),
            ("MACHINE_ID_SALT", "custom-salt"),
        ],
        "",
    );
    assert_eq!(cfg.port, 20129);
    assert_eq!(cfg.db_path(), dir.path().join("db").join("data.sqlite"));
    assert_eq!(cfg.jwt_secret.as_deref(), Some("test-secret-value-123456"));
    assert_eq!(cfg.initial_password.as_deref(), Some("custom-password"));
    assert_eq!(cfg.api_key_secret, "custom-api-key-secret");
    assert_eq!(cfg.machine_id_salt, "custom-salt");
}

// go: internal/config/config_test.go::TestLoadConfigDefaults
#[test]
fn go_load_config_defaults() {
    let dir = tempfile::tempdir().expect("tempdir");
    let data_dir = dir.path().to_str().expect("utf8");
    let mut cfg = load(
        &[
            ("PORT", ""),
            ("JWT_SECRET", ""),
            ("INITIAL_PASSWORD", ""),
            ("DATA_DIR", data_dir),
        ],
        "",
    );
    assert_eq!(cfg.port, 20128);
    assert_eq!(cfg.initial_password, None);
    assert_eq!(cfg.api_key_secret, "endpoint-proxy-api-key-secret");
    assert_eq!(cfg.machine_id_salt, "endpoint-proxy-salt");
    cfg.ensure_runtime_files();
    let secret = cfg.jwt_secret.clone().expect("generated secret");
    assert_eq!(secret.len(), 64);
    assert!(dir.path().join("jwt-secret").exists());
    // A second load reads the persisted secret.
    let mut again = load(&[("DATA_DIR", data_dir)], "");
    again.ensure_runtime_files();
    assert_eq!(again.jwt_secret, Some(secret));
}

// go: internal/config/config_test.go::TestLoadConfigInvalidPort
#[test]
fn go_load_config_invalid_port() {
    assert_eq!(load(&[("PORT", "abc")], "").port, DEFAULT_PORT);
    assert_eq!(load(&[("PORT", "-1")], "").port, DEFAULT_PORT);
}

// go: internal/config/config_test.go::TestLoadConfigFromDotEnv
#[cfg(unix)] // Windows ignores a Unix path in DATA_DIR
#[test]
fn go_load_config_from_dot_env() {
    let dotenv = "PORT=20140\nDATA_DIR=/tmp/rs-dotenv-data\nJWT_SECRET=dotenv-jwt-secret\n\
        INITIAL_PASSWORD=dotenv-initial-password\nAPI_KEY_SECRET=dotenv-api-key-secret\n\
        MACHINE_ID_SALT=dotenv-salt\nRTK_ENABLED=false\nCAVEMAN_ENABLED=true\n\
        PONYTAIL_ENABLED=true\nADHD_ENABLED=true\n";
    let cfg = load(&[], dotenv);
    assert_eq!(cfg.port, 20140);
    assert_eq!(
        cfg.db_path(),
        PathBuf::from("/tmp/rs-dotenv-data/db/data.sqlite")
    );
    assert_eq!(cfg.jwt_secret.as_deref(), Some("dotenv-jwt-secret"));
    assert_eq!(
        cfg.initial_password.as_deref(),
        Some("dotenv-initial-password")
    );
    assert_eq!(cfg.api_key_secret, "dotenv-api-key-secret");
    assert_eq!(cfg.machine_id_salt, "dotenv-salt");
    assert!(!cfg.rtk_enabled);
    assert!(cfg.caveman_enabled);
    assert!(cfg.ponytail_enabled);
    assert!(cfg.adhd_enabled);
}

// go: internal/config/config_test.go::TestEnvPrecedenceOverDotEnv
#[test]
fn go_env_precedence_over_dot_env() {
    let dotenv = "PORT=20140\nAPI_KEY_SECRET=dotenv-secret\nMACHINE_ID_SALT=dotenv-salt\n\
        RTK_ENABLED=false\nCAVEMAN_ENABLED=false\nPONYTAIL_ENABLED=false\nADHD_ENABLED=false\n";
    let cfg = load(
        &[
            ("PORT", "20188"),
            ("API_KEY_SECRET", "os-api-key-secret"),
            ("MACHINE_ID_SALT", "os-salt"),
            ("RTK_ENABLED", "true"),
            ("CAVEMAN_ENABLED", "true"),
            ("PONYTAIL_ENABLED", "true"),
            ("ADHD_ENABLED", "true"),
        ],
        dotenv,
    );
    assert_eq!(cfg.port, 20188);
    assert_eq!(cfg.api_key_secret, "os-api-key-secret");
    assert_eq!(cfg.machine_id_salt, "os-salt");
    assert!(cfg.rtk_enabled && cfg.caveman_enabled && cfg.ponytail_enabled && cfg.adhd_enabled);
}

// go: internal/config/config_test.go::TestLoadConfig_HostAndBindAddr
#[test]
fn go_load_config_host_and_bind_addr() {
    assert_eq!(load(&[("HOST", "127.0.0.1")], "").host, "127.0.0.1");
    assert_eq!(
        load(&[("HOST", ""), ("BIND_ADDR", "0.0.0.0")], "").host,
        "0.0.0.0"
    );
}

fn data_dir_with(os: &[(&str, &str)], dir: &std::path::Path) -> PathBuf {
    let src = EnvSource::new(os_env(os), HashMap::new());
    resolve_data_dir_with(&src, &[dir.join(".env")])
}

#[test]
fn the_data_directory_env_file_wins_over_the_one_beside_the_program() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (beside_exe, data) = (dir.path().join("bin"), dir.path().join("data"));
    fs::create_dir_all(&beside_exe).expect("bin");
    fs::create_dir_all(&data).expect("data");
    fs::write(beside_exe.join(".env"), "PORT=20140\nJWT_SECRET=beside\n").expect("write");
    fs::write(data.join(".env"), "PORT=20141\nDATA_DIR=/elsewhere\n").expect("write");
    let data_env = data.to_string_lossy().into_owned();
    let src = EnvSource::installed_with(
        move |key| (key == "DATA_DIR").then(|| data_env.clone()),
        &[beside_exe.join(".env")],
    );
    let cfg = Config::from_source(&src, &[]);
    assert_eq!(cfg.port, 20141);
    assert_eq!(cfg.jwt_secret.as_deref(), Some("beside"));
    assert_eq!(cfg.data_dir, data);
}

// go: internal/config/config_test.go::TestResolveDataDir_PrefersOSEnvOverDotEnv
#[cfg(unix)] // Windows ignores a Unix path in DATA_DIR
#[test]
fn go_resolve_data_dir_prefers_os_env_over_dot_env() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(dir.path().join(".env"), "DATA_DIR=/from-file\n").expect("write");
    assert_eq!(
        data_dir_with(&[("DATA_DIR", "/from-env")], dir.path()),
        PathBuf::from("/from-env")
    );
}

// go: internal/config/config_test.go::TestResolveDataDir_FallsBackToDotEnv
#[cfg(unix)] // Windows ignores a Unix path in DATA_DIR
#[test]
fn go_resolve_data_dir_falls_back_to_dot_env() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(dir.path().join(".env"), "DATA_DIR=/from-file\n").expect("write");
    assert_eq!(
        data_dir_with(&[("DATA_DIR", "")], dir.path()),
        PathBuf::from("/from-file")
    );
}

// go: internal/config/config_test.go::TestResolveDataDir_DotEnvWithoutDataDirUsesDefault
#[test]
fn go_resolve_data_dir_dot_env_without_data_dir_uses_default() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(dir.path().join(".env"), "PORT=20140\n").expect("write");
    let got = data_dir_with(&[("DATA_DIR", "")], dir.path());
    assert!(got.ends_with(if cfg!(windows) { "busbar" } else { ".busbar" }), "{got:?}");
}

// go: internal/config/config_test.go::TestLoadConfig_DBPathDirResolution
#[test]
fn go_load_config_db_path_dir_resolution() {
    let root = tempfile::tempdir().expect("tempdir");
    let case = |name: &str, file: Option<&[&str]>| -> (PathBuf, PathBuf) {
        let dir = root.path().join(name);
        fs::create_dir_all(&dir).expect("mkdir");
        if let Some(parts) = file {
            let target = parts.iter().fold(dir.clone(), |p, s| p.join(s));
            fs::create_dir_all(target.parent().expect("parent")).expect("mkdir");
            fs::write(&target, "").expect("write");
        }
        let cfg = load(&[("DB_PATH", dir.to_str().expect("utf8"))], "");
        (dir, cfg.db_path())
    };
    let (d, got) = case("db0", Some(&["db", "data.sqlite"]));
    assert_eq!(got, d.join("db").join("data.sqlite"));
    let (d, got) = case("db1", Some(&["data.sqlite"]));
    assert_eq!(got, d.join("data.sqlite"));
    let (d, got) = case("db2", Some(&["9router.db"]));
    assert_eq!(got, d.join("9router.db"));
    let (d, got) = case("db3", None);
    assert_eq!(got, d.join("db").join("data.sqlite"));
}

// go: internal/config/config_test.go::TestLoadJWTSecret_PersistAndRead
#[test]
fn go_load_jwt_secret_persist_and_read() {
    let dir = tempfile::tempdir().expect("tempdir");
    let data_dir = dir.path().to_str().expect("utf8");
    let mut first = load(&[("DATA_DIR", data_dir), ("JWT_SECRET", "")], "");
    first.ensure_runtime_files();
    let secret = first.jwt_secret.clone().expect("generated JWT secret");
    assert!(!secret.is_empty());
    let mut second = load(&[("DATA_DIR", data_dir), ("JWT_SECRET", "")], "");
    second.ensure_runtime_files();
    assert_eq!(second.jwt_secret, Some(secret));
}

// go: internal/config/config_test.go::TestSyncEnvFromViper
#[test]
fn go_sync_env_from_viper() {
    let dotenv = "HTTP_PROXY=http://127.0.0.1:8080\nHTTPS_PROXY=socks5h://192.168.22.206:1080\n\
        ALL_PROXY=socks5://192.168.22.206:1080\nSTRICT_SSL=true\n\
        FORCE_FALLBACK_ON_ALL_UNAVAILABLE=true\n";
    let src = EnvSource::new(os_env(&[]), parse_dotenv(dotenv));
    let exports: HashMap<String, String> = src.proxy_env_exports().into_iter().collect();
    assert_eq!(exports["HTTP_PROXY"], "http://127.0.0.1:8080");
    assert_eq!(exports["HTTPS_PROXY"], "socks5h://192.168.22.206:1080");
    assert_eq!(exports["ALL_PROXY"], "socks5://192.168.22.206:1080");
    assert_eq!(exports["STRICT_SSL"], "true");
    assert_eq!(exports["FORCE_FALLBACK_ON_ALL_UNAVAILABLE"], "true");
}

// go: internal/config/config_test.go::TestSyncEnvFromViper_PreservesExistingOSEnv
#[test]
fn go_sync_env_from_viper_preserves_existing_os_env() {
    let src = EnvSource::new(
        os_env(&[("HTTP_PROXY", "http://existing-os-proxy:9090")]),
        parse_dotenv("HTTP_PROXY=http://env-file-proxy:8080"),
    );
    assert!(
        src.proxy_env_exports()
            .iter()
            .all(|(k, _)| k != "HTTP_PROXY")
    );
}

// go: internal/config/config_database_url_test.go::TestDatabaseURLSelectsDSN
#[test]
fn go_database_url_selects_dsn() {
    let dsn = "postgres://router:router@db:5432/router?sslmode=disable";
    let cfg = load(
        &[("DATABASE_URL", dsn), ("DB_PATH", "/tmp/legacy.sqlite")],
        "",
    );
    assert_eq!(cfg.database_path(), dsn);
    assert_eq!(cfg.postgres_dsn(), Some(dsn));
    let cfg = load(
        &[("DATABASE_URL", ""), ("DB_PATH", "/tmp/legacy.sqlite")],
        "",
    );
    assert_eq!(cfg.database_path(), "/tmp/legacy.sqlite");
    assert_eq!(cfg.postgres_dsn(), None);
}

// go: internal/config/config_atomic_test.go::TestLoadJWTSecret_WritesOwnerOnlyNoTemp
#[cfg(unix)]
#[test]
fn go_load_jwt_secret_writes_owner_only_no_temp() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().expect("tempdir");
    let mut cfg = load(
        &[
            ("DATA_DIR", dir.path().to_str().expect("utf8")),
            ("JWT_SECRET", ""),
        ],
        "",
    );
    cfg.ensure_runtime_files();
    let secret = cfg.jwt_secret.expect("generated secret");
    let path = dir.path().join("jwt-secret");
    let mode = fs::metadata(&path).expect("stat").permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    for entry in fs::read_dir(dir.path()).expect("readdir") {
        let name = entry.expect("entry").file_name();
        assert!(
            !name.to_string_lossy().starts_with(".tmp-"),
            "temp left: {name:?}"
        );
    }
    assert_eq!(fs::read_to_string(&path).expect("read"), secret);
}
