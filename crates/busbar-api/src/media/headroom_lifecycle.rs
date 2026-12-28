//! Lifecycle of the external Headroom proxy process: binary/python discovery,
//! the pid claim file, detached start, stop/restart and pip extras. Mirrors
//! the Go `internal/headroom` process helpers the dashboard handler drives.

use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use busbar_tokensaver::headroom_detect::{
    COMPRESSION_EXTRAS, DEFAULT_PORT, EXTRA_MARKERS, InstallStatus,
};
use serde_json::{Value, json};
use tokio::process::Command;

/// How long start waits for the proxy to stay up.
const STARTUP_TIMEOUT: Duration = Duration::from_secs(8);
const PIP_TIMEOUT: Duration = Duration::from_secs(8);
const PYTHON_NAMES: [&str; 6] = [
    "python3.13",
    "python3.12",
    "python3.11",
    "python3.10",
    "python3",
    "python",
];

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum HeadroomError {
    NotInstalled,
    NoPython,
    InvalidExtras,
    InstallFailed(String),
    UninstallFailed(String),
    StopFailed(String),
    EarlyExit(String),
    Other(String),
}

impl HeadroomError {
    /// The dashboard's error-code string.
    pub(crate) fn code(&self) -> &'static str {
        match self {
            Self::NotInstalled => "NOT_INSTALLED",
            Self::NoPython => "NO_PYTHON",
            Self::InvalidExtras => "INVALID_EXTRAS",
            Self::InstallFailed(_) => "INSTALL_FAILED",
            Self::UninstallFailed(_) => "UNINSTALL_FAILED",
            Self::StopFailed(_) => "STOP_FAILED",
            Self::EarlyExit(_) => "EARLY_EXIT",
            Self::Other(_) => "",
        }
    }
}

impl std::fmt::Display for HeadroomError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotInstalled => f.write_str("Headroom CLI not installed"),
            Self::NoPython => f.write_str("Python >= 3.10 not found"),
            Self::InvalidExtras => f.write_str("No valid extras to remove"),
            Self::InstallFailed(detail) => write!(f, "pip install exited with an error: {detail}"),
            Self::UninstallFailed(detail) => {
                write!(f, "pip uninstall exited with an error: {detail}")
            }
            Self::StopFailed(detail) => write!(f, "Failed to stop headroom proxy: {detail}"),
            Self::EarlyExit(detail) => {
                write!(f, "headroom proxy exited during startup: {detail}")
            }
            Self::Other(detail) => f.write_str(detail),
        }
    }
}

fn headroom_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("headroom")
}

fn pid_file(data_dir: &Path) -> PathBuf {
    headroom_dir(data_dir).join("proxy.pid")
}

/// Known Python/headroom bin dirs often missing from a packaged PATH.
fn extra_bin_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = [
        "/usr/local/bin",
        "/opt/homebrew/bin",
        "/Library/Frameworks/Python.framework/Versions/3.13/bin",
        "/Library/Frameworks/Python.framework/Versions/3.12/bin",
        "/Library/Frameworks/Python.framework/Versions/3.11/bin",
        "/Library/Frameworks/Python.framework/Versions/3.10/bin",
    ]
    .into_iter()
    .map(PathBuf::from)
    .collect();
    if let Some(home) = std::env::var_os("HOME") {
        dirs.push(PathBuf::from(home).join(".local/bin"));
    }
    dirs.push("/usr/bin".into());
    dirs.push("/bin".into());
    dirs
}

fn search_dirs() -> Vec<PathBuf> {
    let mut dirs = extra_bin_dirs();
    if let Some(path) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path));
    }
    dirs
}

fn extended_path() -> std::ffi::OsString {
    std::env::join_paths(search_dirs()).unwrap_or_default()
}

/// Locates the `headroom` CLI on the extended PATH.
pub(crate) fn find_headroom_binary() -> Option<PathBuf> {
    search_dirs()
        .into_iter()
        .find_map(|dir| busbar_core::platform::executable_in(&dir, "headroom"))
}

async fn run_output(program: &Path, args: &[&str], limit: Duration) -> Option<String> {
    let mut command = Command::new(program);
    command
        .args(args)
        .env("PATH", extended_path())
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let output = tokio::time::timeout(limit, command.output())
        .await
        .ok()?
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn python_candidates() -> Vec<PathBuf> {
    let mut list = Vec::new();
    let names = [
        "python3",
        "python3.13",
        "python3.12",
        "python3.11",
        "python",
    ];
    if let Some(binary) = find_headroom_binary() {
        if let Ok(real) = std::fs::canonicalize(&binary)
            && real != binary
            && let Some(dir) = real.parent()
        {
            list.extend(names.iter().map(|name| dir.join(name)));
        }
        if let Some(dir) = binary.parent() {
            list.extend(names.iter().map(|name| dir.join(name)));
        }
    }
    for dir in extra_bin_dirs() {
        list.extend(PYTHON_NAMES.iter().map(|name| dir.join(name)));
    }
    list.extend(PYTHON_NAMES.iter().map(PathBuf::from));
    list
}

fn at_least_python_310(version: &str) -> bool {
    let parsed = version.split_whitespace().find_map(|token| {
        let mut parts = token.split('.');
        Some((
            parts.next()?.parse::<u32>().ok()?,
            parts.next()?.parse::<u32>().ok()?,
        ))
    });
    parsed.is_some_and(|(major, minor)| major > 3 || (major == 3 && minor >= 10))
}

/// Finds a Python >= 3.10, preferring the interpreter that can see the
/// installed headroom-ai package.
pub(crate) async fn find_python310() -> Option<PathBuf> {
    let mut fallback = None;
    for candidate in python_candidates() {
        let Some(version) = run_output(&candidate, &["--version"], PIP_TIMEOUT).await else {
            continue;
        };
        if !at_least_python_310(&version) {
            continue;
        }
        if fallback.is_none() {
            fallback = Some(candidate.clone());
        }
        if run_output(
            &candidate,
            &["-m", "pip", "show", "headroom-ai"],
            PIP_TIMEOUT,
        )
        .await
        .is_some()
            || run_output(&candidate, &["-c", "import headroom"], PIP_TIMEOUT)
                .await
                .is_some()
        {
            return Some(candidate);
        }
    }
    fallback
}

/// Installed version and active extras from one `pip list` call.
pub(crate) async fn installed_extras(python: Option<&Path>) -> InstallStatus {
    let python = match python {
        Some(path) => path.to_path_buf(),
        None => match find_python310().await {
            Some(path) => path,
            None => return InstallStatus::default(),
        },
    };
    let listed = run_output(
        &python,
        &[
            "-m",
            "pip",
            "list",
            "--format=json",
            "--disable-pip-version-check",
        ],
        PIP_TIMEOUT,
    )
    .await;
    let listed = match listed {
        Some(listed) => listed,
        None => {
            let script = r#"import json, importlib.metadata; print(json.dumps([{"name": d.metadata["Name"], "version": d.version} for d in importlib.metadata.distributions()]))"#;
            match run_output(&python, &["-c", script], PIP_TIMEOUT).await {
                Some(listed) => listed,
                None => return InstallStatus::default(),
            }
        }
    };
    busbar_tokensaver::headroom_detect::parse_pip_list(listed.as_bytes())
}

pub(crate) fn extras_json(status: &InstallStatus) -> Value {
    json!({"code": status.code, "ml": status.ml})
}

/// The aggregate dashboard status object (`GetHeadroomStatus`).
pub(crate) async fn status(client: &reqwest::Client, url: &str) -> Value {
    let binary = find_headroom_binary();
    let python = find_python310().await;
    let local = busbar_tokensaver::headroom_detect::is_loopback_url(url);
    let extras = match binary {
        Some(_) => installed_extras(python.as_deref()).await,
        None => InstallStatus::default(),
    };
    json!({
        "installed": binary.is_some(),
        "path": binary,
        "running": probe_running(client, url).await,
        "python": python,
        "localUrl": local,
        "canStart": binary.is_some() && local,
        "version": extras.version,
        "extras": extras_json(&extras),
    })
}

/// Whether the proxy answers `GET /health`.
pub(crate) async fn probe_running(client: &reqwest::Client, url: &str) -> bool {
    if url.is_empty() {
        return false;
    }
    client
        .get(format!("{}/health", url.trim_end_matches('/')))
        .timeout(Duration::from_millis(1500))
        .send()
        .await
        .is_ok_and(|response| response.status().is_success())
}

/// What `proxy.pid` asserts: a PID and, optionally, the image it ran at spawn
/// time. A bare number (older build) cannot be verified.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct PidClaim {
    pub pid: u32,
    pub exe: String,
}

pub(crate) fn parse_proxy_claim(raw: &str) -> PidClaim {
    let line = raw.trim().lines().next().unwrap_or_default().trim();
    let (pid, exe) = match line.split_once([' ', '\t']) {
        Some((pid, exe)) => (pid, exe.trim()),
        None => (line, ""),
    };
    match pid.parse::<u32>() {
        Ok(pid) if pid > 0 => PidClaim {
            pid,
            exe: exe.to_owned(),
        },
        _ => PidClaim::default(),
    }
}

fn resolved(path: &str) -> PathBuf {
    busbar_core::platform::canonicalize(Path::new(path)).unwrap_or_else(|_| PathBuf::from(path))
}

/// Image of a live process, when the platform exposes it.
#[cfg(windows)]
fn executable_of(pid: u32) -> Option<String> {
    busbar_core::platform::process_image(pid).map(|path| path.to_string_lossy().into_owned())
}

#[cfg(windows)]
pub(crate) use busbar_core::platform::process_alive as alive;

/// Image of a live process, when the platform exposes it.
#[cfg(not(windows))]
fn executable_of(pid: u32) -> Option<String> {
    std::fs::read_link(format!("/proc/{pid}/exe"))
        .ok()
        .map(|path| path.to_string_lossy().into_owned())
}

#[cfg(not(windows))]
pub(crate) fn alive(pid: u32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

impl PidClaim {
    /// Still this proxy: alive and running the recorded image. An unverifiable
    /// claim is never a match.
    pub(crate) fn owner(&self) -> bool {
        if self.pid == 0 || self.exe.is_empty() || !alive(self.pid) {
            return false;
        }
        executable_of(self.pid)
            .is_some_and(|exe| exe == self.exe || resolved(&exe) == resolved(&self.exe))
    }
}

/// PID of the proxy this server started, or `None`. The pid file is a claim,
/// not a fact; a stale one is removed.
pub(crate) fn managed_pid(data_dir: &Path) -> Option<u32> {
    let claim = parse_proxy_claim(&std::fs::read_to_string(pid_file(data_dir)).ok()?);
    if claim.pid == 0 {
        return None;
    }
    if !claim.owner() {
        clear_pid(data_dir);
        return None;
    }
    Some(claim.pid)
}

fn clear_pid(data_dir: &Path) {
    let _ = std::fs::remove_file(pid_file(data_dir));
}

fn write_pid(data_dir: &Path, pid: u32, exe: Option<&str>) -> std::io::Result<()> {
    std::fs::create_dir_all(headroom_dir(data_dir))?;
    let line = match exe {
        Some(exe) => format!("{pid} {exe}"),
        None => pid.to_string(),
    };
    let temp = pid_file(data_dir).with_extension("pid.tmp");
    std::fs::write(&temp, line)?;
    std::fs::rename(temp, pid_file(data_dir))
}

pub(crate) struct StartResult {
    pub pid: u32,
    pub already_running: bool,
}

/// Spawns `headroom proxy` detached with stdio to proxy.log, records its pid
/// claim, then waits up to [`STARTUP_TIMEOUT`] for it to stay up.
pub(crate) async fn start(
    data_dir: &Path,
    port: u16,
    code_aware: bool,
    kompress: bool,
    binary: Option<PathBuf>,
) -> Result<StartResult, HeadroomError> {
    let port = if port == 0 { DEFAULT_PORT } else { port };
    let binary = binary
        .or_else(find_headroom_binary)
        .ok_or(HeadroomError::NotInstalled)?;
    if let Some(pid) = managed_pid(data_dir) {
        return Ok(StartResult {
            pid,
            already_running: true,
        });
    }
    std::fs::create_dir_all(headroom_dir(data_dir))
        .map_err(|error| HeadroomError::Other(format!("create headroom dir: {error}")))?;
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(headroom_dir(data_dir).join("proxy.log"))
        .map_err(|error| HeadroomError::Other(format!("open proxy.log: {error}")))?;
    let log_err = log
        .try_clone()
        .map_err(|error| HeadroomError::Other(format!("open proxy.log: {error}")))?;
    let mut args = vec!["proxy".to_owned(), "--port".into(), port.to_string()];
    if code_aware {
        args.push("--code-aware".into());
    }
    if !kompress {
        args.push("--disable-kompress".into());
    }
    let mut command = Command::new(&binary);
    command
        .args(&args)
        .env("PATH", extended_path())
        .stdin(Stdio::null())
        .stdout(log)
        .stderr(log_err)
        .kill_on_drop(false);
    #[cfg(unix)]
    command.process_group(0); // detached: survives server restart
    #[cfg(windows)]
    command.creation_flags(0x0800_0000 | 0x0000_0200); // no window, own process group
    let mut child = command
        .spawn()
        .map_err(|error| HeadroomError::Other(format!("spawn headroom proxy: {error}")))?;
    let pid = child
        .id()
        .ok_or_else(|| HeadroomError::Other("spawned process has no pid".into()))?;
    // The recorded image is the live process's own: a pip/uv console script
    // execs its interpreter, and only that image ties the PID to this proxy.
    let exe = executable_of(pid);
    if let Err(error) = write_pid(data_dir, pid, exe.as_deref()) {
        let _ = child.kill().await;
        return Err(HeadroomError::Other(format!("write pid file: {error}")));
    }
    match tokio::time::timeout(STARTUP_TIMEOUT, child.wait()).await {
        Ok(status) => {
            clear_pid(data_dir);
            let code = match status {
                Ok(status) => status
                    .code()
                    .map_or_else(|| "unknown".to_owned(), |code| code.to_string()),
                Err(_) => "unknown".into(),
            };
            Err(HeadroomError::EarlyExit(format!(
                "exited early (code={code}) — see proxy.log"
            )))
        }
        Err(_) => {
            // Reap the child when it eventually exits.
            tokio::spawn(async move {
                let _ = child.wait().await;
            });
            Ok(StartResult {
                pid,
                already_running: false,
            })
        }
    }
}

/// Ends the proxy and its interpreter child. Windows has no signal to drain on, so there is no
/// grace window. Returns whether the process is gone.
#[cfg(windows)]
pub(crate) async fn terminate(pid: u32, grace: Duration) -> bool {
    let _ = Command::new("taskkill")
        .args(["/T", "/F", "/PID", &pid.to_string()])
        .creation_flags(0x0800_0000)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await;
    let deadline = tokio::time::Instant::now() + grace;
    while alive(pid) && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    !alive(pid)
}

/// SIGTERM, then SIGKILL once the grace window passes. Returns whether the
/// process is gone.
#[cfg(not(windows))]
pub(crate) async fn terminate(pid: u32, grace: Duration) -> bool {
    let signal = |name: &'static str| async move {
        let _ = Command::new("kill")
            .args([name, &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
    };
    signal("-TERM").await;
    let deadline = tokio::time::Instant::now() + grace;
    while tokio::time::Instant::now() < deadline {
        if !alive(pid) || is_zombie(pid) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    signal("-KILL").await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    !alive(pid) || is_zombie(pid)
}

#[cfg(not(windows))]
fn is_zombie(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|stat| {
            stat.rsplit_once(')')
                .map(|(_, rest)| rest.trim_start().starts_with('Z'))
        })
        .unwrap_or(false)
}

pub(crate) struct StopResult {
    pub stopped: bool,
    pub reason: Option<&'static str>,
    pub pid: Option<u32>,
}

pub(crate) async fn stop(data_dir: &Path) -> Result<StopResult, HeadroomError> {
    let Some(pid) = managed_pid(data_dir) else {
        return Ok(StopResult {
            stopped: false,
            reason: Some("not_running"),
            pid: None,
        });
    };
    let gone = terminate(pid, Duration::from_millis(2000)).await;
    clear_pid(data_dir);
    if gone {
        Ok(StopResult {
            stopped: true,
            reason: None,
            pid: Some(pid),
        })
    } else {
        Err(HeadroomError::StopFailed(format!("pid {pid} did not exit")))
    }
}

/// Stops the managed proxy (up to ~3s), then starts fresh.
pub(crate) async fn restart(
    data_dir: &Path,
    port: u16,
    code_aware: bool,
    kompress: bool,
) -> Result<StartResult, HeadroomError> {
    if let Some(pid) = managed_pid(data_dir) {
        terminate(pid, Duration::from_millis(3000)).await;
        clear_pid(data_dir);
    }
    start(data_dir, port, code_aware, kompress, None).await
}

/// Last `max_lines` non-empty lines of a log file.
pub(crate) fn log_tail(path: &Path, max_lines: usize) -> String {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let lines: Vec<&str> = text.lines().filter(|line| !line.is_empty()).collect();
    lines[lines.len().saturating_sub(max_lines)..].join("\n")
}

pub(crate) fn install_log_tail(data_dir: &Path, max_lines: usize) -> String {
    log_tail(&headroom_dir(data_dir).join("install.log"), max_lines)
}

fn valid_extras(extras: &[String]) -> Vec<&str> {
    extras
        .iter()
        .map(String::as_str)
        .filter(|extra| COMPRESSION_EXTRAS.contains(extra))
        .collect()
}

/// Runs a `python -m pip` command with stdio to install.log (truncated) and
/// returns its exit code.
async fn run_pip(data_dir: &Path, python: &Path, args: &[String]) -> Result<i32, HeadroomError> {
    std::fs::create_dir_all(headroom_dir(data_dir))
        .map_err(|error| HeadroomError::Other(error.to_string()))?;
    let log = std::fs::File::create(headroom_dir(data_dir).join("install.log"))
        .map_err(|error| HeadroomError::Other(error.to_string()))?;
    let log_err = log
        .try_clone()
        .map_err(|error| HeadroomError::Other(error.to_string()))?;
    let status = Command::new(python)
        .args(args)
        .env("PATH", extended_path())
        .stdin(Stdio::null())
        .stdout(log)
        .stderr(log_err)
        .kill_on_drop(true)
        .status()
        .await
        .map_err(|error| HeadroomError::Other(error.to_string()))?;
    Ok(status.code().unwrap_or(-1))
}

/// Installs/upgrades `headroom-ai[proxy,<extras>]`.
pub(crate) async fn install_extras(
    data_dir: &Path,
    extras: &[String],
) -> Result<Value, HeadroomError> {
    let requested = valid_extras(extras);
    let python = find_python310().await.ok_or(HeadroomError::NoPython)?;
    if find_headroom_binary().is_none() {
        return Err(HeadroomError::NotInstalled);
    }
    // Built from a closed set (COMPRESSION_EXTRAS): no shell interpolation.
    let mut list = vec!["proxy"];
    list.extend(requested);
    let spec = format!("headroom-ai[{}]", list.join(","));
    let args = ["-m", "pip", "install", "--upgrade", spec.as_str()].map(str::to_owned);
    let code = run_pip(data_dir, &python, &args).await?;
    if code != 0 {
        return Err(HeadroomError::InstallFailed(format!(
            "exited with code={code} — see headroom/install.log"
        )));
    }
    let status = installed_extras(Some(&python)).await;
    Ok(json!({
        "success": true,
        "code": code,
        "spec": spec,
        "installed": status.installed,
        "version": status.version,
        "extras": extras_json(&status),
    }))
}

/// Removes the marker packages of each extra; the base install is never touched.
pub(crate) async fn uninstall_extras(
    data_dir: &Path,
    extras: &[String],
) -> Result<Value, HeadroomError> {
    let requested = valid_extras(extras);
    let python = find_python310().await.ok_or(HeadroomError::NoPython)?;
    let mut remove: Vec<&str> = EXTRA_MARKERS
        .iter()
        .filter(|(extra, _)| requested.contains(extra))
        .flat_map(|(_, markers)| markers.iter().copied())
        .collect();
    remove.sort_unstable();
    remove.dedup();
    if remove.is_empty() {
        return Err(HeadroomError::InvalidExtras);
    }
    let mut args: Vec<String> = ["-m", "pip", "uninstall", "-y"].map(str::to_owned).to_vec();
    args.extend(remove.iter().map(|name| (*name).to_owned()));
    let code = run_pip(data_dir, &python, &args).await?;
    if code != 0 {
        return Err(HeadroomError::UninstallFailed(format!(
            "exited with code={code} — see headroom/install.log"
        )));
    }
    let status = installed_extras(Some(&python)).await;
    Ok(json!({
        "success": true,
        "code": code,
        "removed": remove,
        "installed": status.installed,
        "version": status.version,
        "extras": extras_json(&status),
    }))
}

#[cfg(test)]
#[path = "headroom_lifecycle_test.rs"]
mod headroom_lifecycle_test;
