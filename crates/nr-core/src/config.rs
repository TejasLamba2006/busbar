//! Runtime configuration, ported from Go `internal/config`.
//!
//! Precedence per key (viper `AutomaticEnv` semantics): a non-empty OS
//! environment variable, then the `.env` file, then the built-in default.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use crate::atomicfile;

pub const DEFAULT_PORT: u16 = 20130;
pub const BUSBAR_DEFAULT_PORT: u16 = 20128;
/// Set by the npm launcher; a binary renamed `busbar` needs no variable.
pub const BUSBAR_ENV: &str = "BUSBAR_RUNTIME";
/// How an npm installation updates: it never replaces its own binary.
pub const NPM_UPDATE_MESSAGE: &str = "this installation is updated with npm: npm install -g busbar-ai@beta, then 'busbar restart'";

/// Whether this process runs as Busbar, decided once: program name `busbar` or `BUSBAR_RUNTIME`.
pub fn is_busbar() -> bool {
    static BUSBAR: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
        std::env::var_os(BUSBAR_ENV).is_some_and(|v| !v.is_empty())
            || std::env::args_os()
                .next()
                .is_some_and(|a| Path::new(&a).file_stem().is_some_and(|n| n == "busbar"))
    });
    *BUSBAR
}

fn data_dir_name(busbar: bool) -> &'static str {
    if busbar { ".busbar" } else { ".9router" }
}

/// `port.json` in the data dir, written when `serverPort` is saved and read at the next start.
pub fn write_port_file(data_dir: &Path, port: u16) -> std::io::Result<()> {
    std::fs::create_dir_all(data_dir)?;
    atomicfile::write_file(
        &data_dir.join("port.json"),
        format!("{{\"port\":{port}}}").as_bytes(),
        0o600,
    )
    .map_err(std::io::Error::other)
}

fn read_port_file(data_dir: &Path) -> Option<u16> {
    let text = std::fs::read(data_dir.join("port.json")).ok()?;
    let value: serde_json::Value = serde_json::from_slice(&text).ok()?;
    let port = &value["port"];
    port.as_u64()
        .or_else(|| port.as_str()?.parse().ok())
        .and_then(|p| u16::try_from(p).ok())
        .filter(|p| *p > 0)
}
pub const DEFAULT_API_KEY_SECRET: &str = "endpoint-proxy-api-key-secret";
pub const DEFAULT_MACHINE_ID_SALT: &str = "endpoint-proxy-salt";

/// Keys that Go copies from `.env` into the process environment because the
/// HTTP stack reads them with `os.Getenv` rather than through viper.
const SYNCED_ENV_KEYS: [&str; 13] = [
    "HTTP_PROXY",
    "http_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "ALL_PROXY",
    "all_proxy",
    "NO_PROXY",
    "no_proxy",
    "STRICT_SSL",
    "FORCE_FALLBACK_ON_ALL_UNAVAILABLE",
    "MAX_JSON_BODY_SIZE_MB",
    "FETCH_CONNECT_TIMEOUT_MS",
    "MINIMAX_CODE_RESPONSE_HEADERS_TIMEOUT_MS",
];

/// Command-line overrides of the token-saver and update switches (Go `app.CLIParams`).
/// `Some` means the flag was typed (or the env var was non-empty) and wins over settings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CliParams {
    pub rtk: Option<bool>,
    pub caveman: Option<bool>,
    pub ponytail: Option<bool>,
    pub adhd: Option<bool>,
    pub auto_update: bool,
    pub no_injection_guard: bool,
}

impl CliParams {
    /// Go `DefaultCLIParams`: the env vars when no flags were parsed.
    pub fn from_env_source(src: &EnvSource<'_>) -> Self {
        let flag = |key: &str, truthy: fn(&str) -> bool| {
            let v = src.get(key);
            (!v.is_empty()).then(|| truthy(&v))
        };
        CliParams {
            rtk: flag("RTK_ENABLED", |v| v != "false"),
            caveman: flag("CAVEMAN_ENABLED", |v| v == "true"),
            ponytail: flag("PONYTAIL_ENABLED", |v| v == "true"),
            adhd: flag("ADHD_ENABLED", |v| v == "true"),
            auto_update: src.get("AUTO_UPDATE") == "true",
            no_injection_guard: src.get("INJECTION_GUARD_DISABLED") == "true",
        }
    }
}

/// Resolved runtime configuration.
#[derive(Debug, Clone)]
pub struct Config {
    /// Bind host; empty means every interface (Go: `HOST`, then `BIND_ADDR`).
    pub host: String,
    pub port: u16,
    pub data_dir: PathBuf,
    pub jwt_secret: Option<String>,
    pub initial_password: Option<String>,
    /// `DATABASE_URL` (a DSN) or the resolved `DB_PATH`; `None` selects
    /// `DATA_DIR/db/data.sqlite`.
    pub database: Option<String>,
    pub api_key_secret: String,
    pub machine_id_salt: String,
    pub rtk_enabled: bool,
    pub caveman_enabled: bool,
    pub ponytail_enabled: bool,
    pub adhd_enabled: bool,
    pub seat_attempt_budget_ms: i64,
    pub cli: CliParams,
    /// Runs as Busbar (see [`is_busbar`]).
    pub busbar: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            host: String::new(),
            port: DEFAULT_PORT,
            data_dir: default_data_dir(false),
            jwt_secret: None,
            initial_password: None,
            database: None,
            api_key_secret: DEFAULT_API_KEY_SECRET.into(),
            machine_id_salt: DEFAULT_MACHINE_ID_SALT.into(),
            rtk_enabled: true,
            caveman_enabled: false,
            ponytail_enabled: false,
            adhd_enabled: false,
            seat_attempt_budget_ms: 0,
            cli: CliParams::default(),
            busbar: false,
        }
    }
}

type OsLookup<'a> = Box<dyn Fn(&str) -> Option<String> + 'a>;

/// One lookup layer pair: process environment over the parsed `.env`.
pub struct EnvSource<'a> {
    os: OsLookup<'a>,
    file: HashMap<String, String>,
}

impl<'a> EnvSource<'a> {
    pub fn new(os: impl Fn(&str) -> Option<String> + 'a, file: HashMap<String, String>) -> Self {
        EnvSource {
            os: Box::new(os),
            file,
        }
    }

    /// The real process environment plus `env_file` (missing file is fine).
    pub fn process(env_file: Option<&Path>) -> EnvSource<'static> {
        let file = env_file
            .and_then(|p| std::fs::read_to_string(p).ok())
            .map(|c| parse_dotenv(&c))
            .unwrap_or_default();
        EnvSource::new(|k| std::env::var(k).ok(), file)
    }

    /// viper `GetString`: empty OS values count as unset; missing keys are "".
    pub fn get(&self, key: &str) -> String {
        if let Some(v) = (self.os)(&key.to_ascii_uppercase()).filter(|v| !v.is_empty()) {
            return v;
        }
        self.file
            .get(&key.to_ascii_uppercase())
            .cloned()
            .unwrap_or_default()
    }

    fn get_or(&self, key: &str, default: &str) -> String {
        let v = self.get(key);
        if v.is_empty() { default.into() } else { v }
    }

    fn get_bool(&self, key: &str, default: bool) -> bool {
        let v = self.get(key);
        if v.is_empty() {
            default
        } else {
            parse_go_bool(&v)
        }
    }

    fn get_int(&self, key: &str) -> i64 {
        parse_go_int(&self.get(key)).unwrap_or(0)
    }

    /// Mirrors Go `syncEnvFromViper`: the `(key, value)` pairs that must be
    /// exported because the OS environment lacks them. Applying them is the
    /// caller's job (setting env vars is only sound before threads start).
    pub fn proxy_env_exports(&self) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = Vec::new();
        let os_get = |k: &str| (self.os)(k).filter(|v| !v.is_empty());
        for key in SYNCED_ENV_KEYS {
            if os_get(key).is_none() {
                let val = self.get(key).trim().to_owned();
                if !val.is_empty() {
                    out.push((key.into(), val));
                }
            }
        }
        let current = |out: &[(String, String)], k: &str| {
            os_get(k).or_else(|| out.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone()))
        };
        let all = current(&out, "ALL_PROXY").or_else(|| current(&out, "all_proxy"));
        if let Some(all) = all {
            if current(&out, "HTTP_PROXY").is_none() && current(&out, "http_proxy").is_none() {
                out.push(("HTTP_PROXY".into(), all.clone()));
            }
            if current(&out, "HTTPS_PROXY").is_none() && current(&out, "https_proxy").is_none() {
                out.push(("HTTPS_PROXY".into(), all));
            }
        }
        out
    }
}

/// Go `syncEnvFromViper`: copies `HTTP_PROXY` and the other synced keys that only `./.env` sets
/// into the process environment, because the HTTP clients read them from there.
///
/// # Safety
/// `std::env::set_var` is unsound once another thread may read the environment: call this once,
/// from `main`, before the async runtime or any other thread starts. Never from library code.
pub unsafe fn sync_env_from_dotenv() {
    // Windows has no HOME, and Node's `os.homedir()` is USERPROFILE even when a shell sets one.
    // Every `$HOME` lookup in the gateway then agrees with it.
    #[cfg(windows)]
    if let Some(profile) = std::env::var_os("USERPROFILE") {
        // SAFETY: the caller guarantees the process is still single-threaded.
        unsafe { std::env::set_var("HOME", profile) };
    }
    for (key, value) in EnvSource::process(Some(Path::new(".env"))).proxy_env_exports() {
        // SAFETY: the caller guarantees the process is still single-threaded.
        unsafe { std::env::set_var(key, value) };
    }
}

impl Config {
    /// Side-effect free: process env plus `./.env`.
    pub fn from_env() -> Self {
        Self::from_source(
            &EnvSource::process(Some(Path::new(".env"))),
            &env_file_candidates(),
        )
    }

    /// Go `LoadConfigFromViper` minus the filesystem writes.
    pub fn from_source(src: &EnvSource<'_>, env_candidates: &[PathBuf]) -> Self {
        Self::from_source_as(src, env_candidates, is_busbar())
    }

    pub fn from_source_as(src: &EnvSource<'_>, env_candidates: &[PathBuf], busbar: bool) -> Self {
        let host = {
            let h = src.get("HOST").trim().to_owned();
            if h.is_empty() {
                src.get("BIND_ADDR").trim().to_owned()
            } else {
                h
            }
        };
        let data_dir = match src.get("DATA_DIR") {
            d if !usable_data_dir(&d) => resolve_data_dir_as(src, env_candidates, busbar),
            d => PathBuf::from(d),
        };
        let port = u16::try_from(src.get_int("PORT"))
            .ok()
            .filter(|p| *p > 0)
            .unwrap_or_else(|| {
                if busbar {
                    read_port_file(&data_dir).unwrap_or(BUSBAR_DEFAULT_PORT)
                } else {
                    DEFAULT_PORT
                }
            });
        let mut database = src.get("DATABASE_URL").trim().to_owned();
        if database.is_empty() {
            database = src.get("DB_PATH");
        }
        let database = (!database.is_empty()).then(|| resolve_db_path(&database));
        Config {
            host,
            port,
            data_dir,
            jwt_secret: Some(src.get("JWT_SECRET")).filter(|s| !s.is_empty()),
            initial_password: Some(src.get("INITIAL_PASSWORD")).filter(|s| !s.is_empty()),
            database,
            api_key_secret: src.get_or("API_KEY_SECRET", DEFAULT_API_KEY_SECRET),
            machine_id_salt: src.get_or("MACHINE_ID_SALT", DEFAULT_MACHINE_ID_SALT),
            rtk_enabled: src.get_bool("RTK_ENABLED", true),
            caveman_enabled: src.get_bool("CAVEMAN_ENABLED", false),
            ponytail_enabled: src.get_bool("PONYTAIL_ENABLED", false),
            adhd_enabled: src.get_bool("ADHD_ENABLED", false),
            seat_attempt_budget_ms: src.get_int("SEAT_ATTEMPT_BUDGET_MS"),
            cli: CliParams::from_env_source(src),
            busbar,
        }
    }

    /// Go `LoadConfig`: resolve, create `DATA_DIR`, and make sure a JWT secret exists
    /// (persisted to `DATA_DIR/jwt-secret`, 0600).
    pub fn load() -> Self {
        let src = EnvSource::process(Some(Path::new(".env")));
        let mut config = Self::from_source(&src, &env_file_candidates());
        config.ensure_runtime_files();
        config
    }

    /// [`Config::from_env`] with a data dir of its own under the temp dir. Test fixtures use this:
    /// the default data dir is the user's real `~/.9router`, and handlers write and prune there.
    #[doc(hidden)]
    pub fn isolated() -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let unique = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Self {
            data_dir: std::env::temp_dir()
                .join(format!("nr-test-data-{}-{unique}", std::process::id())),
            ..Self::from_env()
        }
    }

    /// Creates `DATA_DIR` and fills `jwt_secret` when the environment gave none.
    pub fn ensure_runtime_files(&mut self) {
        // Windows inherits the ACL, so limiting a new data directory covers all of its files.
        let created = !self.data_dir.exists();
        if std::fs::create_dir_all(&self.data_dir).is_ok() && created {
            crate::platform::restrict_to_user(&self.data_dir);
        }
        if self.jwt_secret.is_none() {
            self.jwt_secret = load_jwt_secret(&self.data_dir);
        }
    }

    /// `DATABASE_URL`/`DB_PATH` when set, else `DATA_DIR/db/data.sqlite`.
    pub fn database_path(&self) -> String {
        self.database
            .clone()
            .unwrap_or_else(|| self.default_db_path().to_string_lossy().into_owned())
    }

    /// The SQLite file (meaningless when [`Config::postgres_dsn`] is `Some`).
    pub fn db_path(&self) -> PathBuf {
        match &self.database {
            Some(p) => PathBuf::from(p),
            None => self.default_db_path(),
        }
    }

    /// `Some(dsn)` when the database setting selects PostgreSQL.
    pub fn postgres_dsn(&self) -> Option<&str> {
        self.database.as_deref().filter(|d| is_postgres_dsn(d))
    }

    fn default_db_path(&self) -> PathBuf {
        self.data_dir.join("db").join("data.sqlite")
    }

    /// Listen address; an empty host binds every interface like Go's `":port"`.
    pub fn bind_host(&self) -> &str {
        if self.host.is_empty() {
            "0.0.0.0"
        } else {
            self.host.trim_start_matches('[').trim_end_matches(']')
        }
    }
}

/// Go `db.detectEngine`.
pub fn is_postgres_dsn(dsn: &str) -> bool {
    dsn.starts_with("postgres://") || dsn.starts_with("postgresql://")
}

/// `DB_PATH` may name a directory: pick the first known database file inside it.
fn resolve_db_path(value: &str) -> String {
    let dir = Path::new(value);
    if !dir.is_dir() {
        return value.to_owned();
    }
    [
        ["db", "data.sqlite"].iter().collect::<PathBuf>(),
        PathBuf::from("data.sqlite"),
        PathBuf::from("9router.db"),
    ]
    .into_iter()
    .map(|rel| dir.join(rel))
    .find(|p| p.exists())
    .unwrap_or_else(|| dir.join("db").join("data.sqlite"))
    .to_string_lossy()
    .into_owned()
}

/// Go `ResolveDataDir` against the real process (`DATA_DIR`, `.env` files, home).
pub fn resolve_data_dir() -> PathBuf {
    resolve_data_dir_with(&EnvSource::process(None), &env_file_candidates())
}

/// `DATA_DIR` from the OS environment, then from the first readable `.env`
/// candidate that sets it, then `~/.9router` (`~/.busbar` as Busbar).
pub fn resolve_data_dir_with(src: &EnvSource<'_>, env_candidates: &[PathBuf]) -> PathBuf {
    resolve_data_dir_as(src, env_candidates, is_busbar())
}

fn resolve_data_dir_as(src: &EnvSource<'_>, env_candidates: &[PathBuf], busbar: bool) -> PathBuf {
    if let Some(d) = (src.os)("DATA_DIR")
        .map(|d| d.trim().to_owned())
        .filter(|d| usable_data_dir(d))
    {
        return PathBuf::from(d);
    }
    for path in env_candidates {
        let Ok(content) = std::fs::read_to_string(path) else {
            continue;
        };
        if let Some(dir) = parse_dotenv(&content)
            .get("DATA_DIR")
            .map(|d| d.trim().to_owned())
            .filter(|d| usable_data_dir(d))
        {
            return PathBuf::from(dir);
        }
    }
    default_data_dir(busbar)
}

/// `~/.busbar` or `~/.9router`; on Windows `%APPDATA%\busbar` or `%APPDATA%\9router`, as the
/// Node builds place it.
pub fn default_data_dir(busbar: bool) -> PathBuf {
    if cfg!(windows) {
        std::env::var_os("APPDATA")
            .filter(|dir| !dir.is_empty())
            .map_or_else(|| home_dir().join("AppData").join("Roaming"), PathBuf::from)
            .join(data_dir_name(busbar).trim_start_matches('.'))
    } else {
        home_dir().join(data_dir_name(busbar))
    }
}

/// A `DATA_DIR` that names somewhere. Windows skips a Unix path left over from a Linux `.env`
/// or container config, as Node does.
fn usable_data_dir(dir: &str) -> bool {
    !dir.is_empty() && !(cfg!(windows) && dir.starts_with('/'))
}

/// `.env` in the working directory, then beside the executable, so a daemon
/// started from elsewhere finds the same file its CLI reports on.
pub fn env_file_candidates() -> Vec<PathBuf> {
    let mut out = vec![PathBuf::from(".env")];
    if let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(Path::to_path_buf))
    {
        out.push(dir.join(".env"));
    }
    out
}

fn load_jwt_secret(data_dir: &Path) -> Option<String> {
    let file = data_dir.join("jwt-secret");
    if let Ok(bytes) = std::fs::read(&file) {
        return Some(String::from_utf8_lossy(&bytes).into_owned());
    }
    let mut raw = [0u8; 32];
    if getrandom::fill(&mut raw).is_err() {
        return None;
    }
    let generated: String = raw.iter().map(|b| format!("{b:02x}")).collect();
    let _ = atomicfile::write_file(&file, generated.as_bytes(), 0o600);
    Some(generated)
}

/// Subset of the dotenv grammar viper accepts: `KEY=VALUE`, optional `export`,
/// `#` comments, single/double quotes. shortcut: no `$VAR` expansion, add if a
/// real `.env` needs it.
pub fn parse_dotenv(content: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for line in content.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line
            .strip_prefix("export ")
            .map(str::trim_start)
            .unwrap_or(line);
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        out.insert(key.trim().to_ascii_uppercase(), dotenv_value(value.trim()));
    }
    out
}

fn dotenv_value(raw: &str) -> String {
    if let Some(rest) = raw.strip_prefix('"')
        && let Some(end) = rest.rfind('"')
    {
        return rest[..end]
            .replace("\\n", "\n")
            .replace("\\r", "\r")
            .replace("\\\"", "\"")
            .replace("\\\\", "\\");
    }
    if let Some(rest) = raw.strip_prefix('\'')
        && let Some(end) = rest.rfind('\'')
    {
        return rest[..end].to_owned();
    }
    match raw.find(" #") {
        Some(i) => raw[..i].trim_end().to_owned(),
        None => raw.to_owned(),
    }
}

/// Go `strconv.ParseBool`; anything else is false (cast.ToBool).
fn parse_go_bool(s: &str) -> bool {
    matches!(s, "1" | "t" | "T" | "TRUE" | "true" | "True")
}

/// `strconv.ParseInt(s, 0, 0)`: sign, `0x`/`0b`/`0o` prefixes, leading-zero octal.
fn parse_go_int(s: &str) -> Option<i64> {
    let s = s.trim();
    let (neg, digits) = match s.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, s.strip_prefix('+').unwrap_or(s)),
    };
    let (radix, body) = if let Some(r) = digits
        .strip_prefix("0x")
        .or_else(|| digits.strip_prefix("0X"))
    {
        (16, r)
    } else if let Some(r) = digits
        .strip_prefix("0b")
        .or_else(|| digits.strip_prefix("0B"))
    {
        (2, r)
    } else if let Some(r) = digits
        .strip_prefix("0o")
        .or_else(|| digits.strip_prefix("0O"))
    {
        (8, r)
    } else if digits.len() > 1 && digits.starts_with('0') {
        (8, &digits[1..])
    } else {
        (10, digits)
    };
    let n = i64::from_str_radix(body, radix).ok()?;
    Some(if neg { -n } else { n })
}

fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}
