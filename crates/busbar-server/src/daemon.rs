//! Background daemon management (Go `internal/daemon`): pid-file claims, detached
//! start, graceful stop, restart and the bounded run log.

use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    net::{TcpStream, ToSocketAddrs},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use anyhow::Context;

use crate::proc;

/// How long [`start`] waits before it says why the daemon does not answer yet. A daemon that has not
/// opened its port is waited for as long as it lives.
pub const STARTUP_TIMEOUT: Duration = Duration::from_secs(20);
/// How long [`restart`] waits for the old daemon's port to be released.
pub const STOP_TIMEOUT: Duration = Duration::from_secs(10);
const STOP_GRACE_MS: u64 = 5000;
const SHUTDOWN_API: &str = "/api/version/shutdown";
/// Marks a process started as a background daemon.
pub const ENV_BACKGROUND: &str = "BUSBAR_BACKGROUND";
pub const HEALTH_PATH: &str = "/health";
/// The run log is trimmed to this many bytes when it is opened.
pub const RUN_LOG_MAX_BYTES: u64 = 16 << 20;
/// Most of the log tail a [`log_tail`] call reads.
pub const LOG_TAIL_MAX_BYTES: u64 = 256 << 10;
/// What one bind-failure poll reads off the end of the log.
pub const STARTUP_LOG_SCAN_BYTES: u64 = 32 << 10;
pub const BIND_FAILURE_MARKERS: [&str; 2] = [
    "bind: Only one usage of each socket address",
    "address already in use",
];
const PID_FIELD_SEP: &str = " ";

/// Pid file and run log locations under `DATA_DIR/run`.
#[derive(Clone, Debug)]
pub struct Paths {
    pub data_dir: PathBuf,
    pub dir: PathBuf,
    pub pid: PathBuf,
    pub port: PathBuf,
    pub log: PathBuf,
}

impl Paths {
    pub fn new(data_dir: &Path) -> Self {
        let dir = data_dir.join("run");
        Self {
            data_dir: data_dir.to_owned(),
            pid: dir.join("gateway.pid"),
            port: dir.join("gateway.port"),
            log: dir.join("gateway.log"),
            dir,
        }
    }

    /// Paths for the data dir the environment (or `.env`) resolves to.
    pub fn resolve() -> Self {
        Self::new(&busbar_core::config::resolve_data_dir())
    }
}

/// What the pid file asserts. A missing `exe_path` is a bare number: it cannot
/// be verified, so nothing may be signalled on its word.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Claim {
    pub pid: i64,
    pub exe_path: Option<String>,
}

/// Parses the pid file line: PID, then optionally the executable (which may
/// contain spaces).
pub fn parse_claim(raw: &str) -> Claim {
    let trimmed = raw.trim();
    let trimmed = match trimmed.find(['\r', '\n']) {
        Some(i) => trimmed[..i].trim(),
        None => trimmed,
    };
    if trimmed.is_empty() {
        return Claim::default();
    }
    let (pid_str, exe) = match trimmed.find([' ', '\t']) {
        Some(i) => (&trimmed[..i], Some(trimmed[i + 1..].trim())),
        None => (trimmed, None),
    };
    match pid_str.parse::<i64>() {
        Ok(pid) if pid > 0 => Claim {
            pid,
            exe_path: exe.filter(|e| !e.is_empty()).map(str::to_owned),
        },
        _ => Claim::default(),
    }
}

impl Claim {
    /// Alive and still running the executable the claim recorded.
    pub fn owner(&self) -> bool {
        let Some(exe_path) = self.exe_path.as_deref() else {
            return false;
        };
        if self.pid <= 0 || !proc::alive(self.pid) {
            return false;
        }
        proc::executable(self.pid).is_ok_and(|exe| proc::same_executable(&exe, Path::new(exe_path)))
    }
}

fn read_claim(paths: &Paths) -> Claim {
    fs::read_to_string(&paths.pid)
        .map(|raw| parse_claim(&raw))
        .unwrap_or_default()
}

fn write_pid(paths: &Paths, pid: u32) -> std::io::Result<()> {
    fs::create_dir_all(&paths.dir)?;
    let line = match proc::self_executable() {
        Ok(exe) => format!("{pid}{PID_FIELD_SEP}{}", exe.display()),
        Err(_) => pid.to_string(),
    };
    fs::write(&paths.pid, line)
}

fn clear_pid(paths: &Paths) {
    let _ = fs::remove_file(&paths.pid);
    let _ = fs::remove_file(&paths.port);
}

/// Records where this process listens. The pid file keeps the Go build's format, so the port has its
/// own file, with the pid it belongs to.
pub fn record_port(paths: &Paths, port: u16) -> std::io::Result<()> {
    fs::write(&paths.port, format!("{} {port}", std::process::id()))
}

/// Port of the daemon running right now, which `--port` or `PORT` may have moved away from the
/// configured one. `None` when none runs or it recorded no port.
pub fn running_port(paths: &Paths) -> Option<u16> {
    let pid = running_pid(paths)?;
    let raw = fs::read_to_string(&paths.port).ok()?;
    let (owner, port) = raw.trim().split_once(' ')?;
    (owner.parse() == Ok(pid)).then(|| port.parse().ok()).flatten()
}

/// PID of the daemon running right now. A stale, recycled or unverifiable claim
/// reads as `None` and the file is removed.
pub fn running_pid(paths: &Paths) -> Option<u32> {
    let claim = read_claim(paths);
    if claim.pid == 0 {
        return None;
    }
    if !claim.owner() {
        clear_pid(paths);
        return None;
    }
    u32::try_from(claim.pid).ok()
}

/// Records this process as the daemon so `stop`/`status`/`restart` find it.
pub fn register(paths: &Paths) -> std::io::Result<()> {
    write_pid(paths, std::process::id())
}

/// Removes the pid file only when it still names this process: an updater's
/// replacement claims it before the old instance exits.
pub fn unregister(paths: &Paths) {
    if read_claim(paths).pid == i64::from(std::process::id()) {
        clear_pid(paths);
    }
}

pub fn is_background_process() -> bool {
    std::env::var(ENV_BACKGROUND).is_ok_and(|v| v == "1")
}

/// Drops the background flag from forwarded args: the child runs the server and
/// must never spawn another daemon.
pub fn child_args(args: &[String]) -> Vec<String> {
    args.iter()
        .filter(|a| {
            !matches!(a.as_str(), "--background" | "-d")
                && !a.starts_with("--background=")
                && !a.starts_with("-d=")
        })
        .cloned()
        .collect()
}

#[derive(Debug, Clone)]
pub struct StartResult {
    pub pid: u32,
    pub url: String,
    pub existing: bool,
}

#[derive(Debug, Clone, Default)]
pub struct StopResult {
    pub stopped: bool,
    pub pid: u32,
    pub reason: &'static str,
}

#[derive(Debug, thiserror::Error)]
pub enum StartError {
    #[error("{} is already running", crate::cmd::binary_name())]
    AlreadyRunning { pid: u32, url: String },
    #[error(
        "{url} is already in use ({who}) — stop what listens there, or choose another port: {} --port <port> start",
        crate::cmd::binary_name()
    )]
    PortHeld { url: String, who: String },
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

/// What the launcher of Busbar 1.x (Node) records about itself, in `~/.9router/launcher.pid`.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct NodeLauncher {
    cli_pid: i64,
    server_pid: Option<i64>,
    port: Option<u16>,
    exe: String,
}

/// Stops a Busbar 1.x that listens on `port`, as its own launcher does on every start: after an
/// npm update it still runs, holds the port and writes to the same database. `None`: there is none.
pub fn stop_node_version(port: u16) -> anyhow::Result<Option<u32>> {
    let record = busbar_core::config::legacy_data_dir().join("launcher.pid");
    let Some(node) = fs::read(&record)
        .ok()
        .and_then(|raw| serde_json::from_slice::<NodeLauncher>(&raw).ok())
        .filter(|node| node.port == Some(port))
    else {
        return Ok(None);
    };
    let program = |name: &str| name.trim_end_matches(".exe").to_owned();
    // A recycled pid must not cost another program its life.
    let runs = |pid: i64| {
        proc::alive(pid)
            && proc::executable(pid).is_ok_and(|exe| {
                exe.file_name().is_some_and(|name| program(&name.to_string_lossy().to_lowercase()) == program(&node.exe.to_lowercase()))
            })
    };
    // The launcher first: it would start its server again.
    let running: Vec<i64> = [Some(node.cli_pid), node.server_pid].into_iter().flatten().filter(|pid| runs(*pid)).collect();
    let listens = TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_millis(1500)).is_ok();
    let (true, Some(first)) = (listens, running.first()) else {
        return Ok(None);
    };
    for pid in &running {
        if !proc::terminate(*pid, STOP_GRACE_MS) {
            anyhow::bail!("Busbar 1.x (pid {pid}) holds port {port} and could not be stopped");
        }
    }
    let _ = fs::remove_file(&record);
    Ok(u32::try_from(*first).ok())
}

/// Spawns a detached daemon, records its PID and waits for it to become healthy.
pub fn start(paths: &Paths, url: &str, extra_args: &[String]) -> Result<StartResult, StartError> {
    if running_pid(paths).is_none()
        && let Some(port) = split_host_port(url).and_then(|(_, port)| port.parse().ok())
        && stop_node_version(port)?.is_some()
    {
        wait_port_free(paths, url)?;
    }
    if let Some(who) = port_busy(paths, url) {
        return Err(match running_pid(paths) {
            Some(pid) => StartError::AlreadyRunning {
                pid,
                url: url.to_owned(),
            },
            None => StartError::PortHeld {
                url: url.to_owned(),
                who,
            },
        });
    }
    // A live daemon with a closed port still prepares its database: a second one would fight it.
    if let Some(pid) = running_pid(paths) {
        if running_port(paths).is_none() {
            wait_healthy(paths, url, pid, STARTUP_TIMEOUT)?;
        }
        return Err(StartError::AlreadyRunning {
            pid,
            url: url.to_owned(),
        });
    }
    let exec_path = proc::self_executable().context("daemon.Start: locate binary")?;
    fs::create_dir_all(&paths.dir).context("daemon.Start: create run dir")?;
    let log = open_run_log(paths).map_err(|e| anyhow::anyhow!("daemon.Start: {e}"))?;
    let mut command = Command::new(exec_path);
    command
        .args(child_args(extra_args))
        .env(ENV_BACKGROUND, "1")
        .stdin(Stdio::null())
        .stdout(Stdio::from(
            log.try_clone().context("daemon.Start: clone log handle")?,
        ))
        .stderr(Stdio::from(log));
    let pid = spawn_detached(&mut command).context("daemon.Start: spawn background process")?;
    if let Err(e) = write_pid(paths, pid) {
        let _ = proc::force_kill(i64::from(pid));
        return Err(anyhow::anyhow!("daemon.Start: write pid file: {e}").into());
    }
    if let Err(e) = wait_healthy(paths, url, pid, STARTUP_TIMEOUT) {
        if !proc::alive(i64::from(pid)) {
            clear_pid(paths);
        }
        return Err(e.into());
    }
    Ok(StartResult {
        pid,
        url: url.to_owned(),
        existing: false,
    })
}

/// Spawns `command` so it outlives this terminal (own process group on POSIX, no
/// console on Windows) and releases the handle so it is never a zombie of ours.
pub fn spawn_detached(command: &mut Command) -> std::io::Result<u32> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP
        command.creation_flags(0x0800_0000 | 0x0000_0200);
        busbar_core::platform::stop_std_handle_inheritance();
    }
    let mut child = command.spawn()?;
    let pid = child.id();
    // Reap in the background so the exited daemon does not linger as a zombie.
    thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(pid)
}

/// Waits until process `pid` answers `/health` on `url`. After `limit`, a closed port means it is
/// still preparing its database: say so once and go on waiting while it lives.
pub fn wait_healthy(paths: &Paths, url: &str, pid: u32, limit: Duration) -> anyhow::Result<()> {
    let deadline = Instant::now() + limit;
    let mut told = false;
    loop {
        if !proc::alive(i64::from(pid)) {
            anyhow::bail!(
                "daemon.Start: process {pid} exited before becoming ready — see {}",
                paths.log.display()
            );
        }
        if healthy(url) {
            return Ok(());
        }
        if bind_failure_seen(paths) {
            anyhow::bail!(
                "daemon.Start: the daemon could not bind its port — see {}",
                paths.log.display()
            );
        }
        if Instant::now() >= deadline {
            if port_busy(paths, url).is_some() {
                anyhow::bail!(
                    "daemon.Start: no response from {}{HEALTH_PATH} within {}s — see {}",
                    url.trim_end_matches('/'),
                    limit.as_secs(),
                    paths.log.display()
                );
            }
            if !told {
                told = true;
                eprintln!(
                    "{} is still starting: the database is being prepared, which takes a while for a large one. Waiting (pid {pid}, log {}).",
                    crate::cmd::binary_name(),
                    paths.log.display()
                );
            }
        }
        thread::sleep(Duration::from_millis(150));
    }
}

/// Terminates the daemon: graceful shutdown endpoint first, then signals, then kill.
pub fn stop(paths: &Paths, port: u16) -> anyhow::Result<StopResult> {
    let Some(pid) = running_pid(paths) else {
        let node = stop_node_version(port)?;
        return Ok(StopResult {
            stopped: node.is_some(),
            pid: node.unwrap_or_default(),
            reason: if node.is_some() { "" } else { "not_running" },
        });
    };
    let port = running_port(paths).unwrap_or(port);
    if request_graceful_stop(paths, port) && proc::wait_exit(i64::from(pid), STOP_GRACE_MS) {
        clear_pid(paths);
        return Ok(StopResult {
            stopped: true,
            pid,
            reason: "",
        });
    }
    if !proc::terminate(i64::from(pid), STOP_GRACE_MS) {
        anyhow::bail!("daemon.Stop: pid {pid} ignored the stop request and could not be killed");
    }
    clear_pid(paths);
    Ok(StopResult {
        stopped: true,
        pid,
        reason: "",
    })
}

/// POSTs to the loopback shutdown endpoint with this machine's CLI token.
fn request_graceful_stop(paths: &Paths, port: u16) -> bool {
    let Some(token) = busbar_auth::cli_token_for_data_dir(&paths.data_dir).ok() else {
        return false;
    };
    let headers = [("x-9r-cli-token", token.as_str())];
    http_status(
        "POST",
        &format!("http://127.0.0.1:{port}{SHUTDOWN_API}"),
        &headers,
        "{}",
    ) == Some(200)
}

/// Replaces the daemon with a fresh one. Stops first, then waits for the port.
pub fn restart(
    paths: &Paths,
    url: &str,
    port: u16,
    extra_args: &[String],
) -> Result<StartResult, StartError> {
    if running_pid(paths).is_some() {
        stop(paths, port)?;
        wait_port_free(paths, url)?;
    }
    start(paths, url, extra_args)
}

fn wait_port_free(paths: &Paths, url: &str) -> anyhow::Result<()> {
    let deadline = Instant::now() + STOP_TIMEOUT;
    loop {
        if port_busy(paths, url).is_none() {
            return Ok(());
        }
        if Instant::now() >= deadline {
            anyhow::bail!(
                "daemon.Restart: {url} is still in use after stopping the daemon — is something else listening there?"
            );
        }
        thread::sleep(Duration::from_millis(150));
    }
}

/// `Some(owner)` when `url`'s port answers. The listening socket, not the pid
/// file, is the authority.
pub fn port_busy(paths: &Paths, url: &str) -> Option<String> {
    let (host, port) = split_host_port(url)?;
    let addr = (host.as_str(), port.parse::<u16>().ok()?)
        .to_socket_addrs()
        .ok()?
        .next()?;
    TcpStream::connect_timeout(&addr, Duration::from_millis(1500)).ok()?;
    Some(match running_pid(paths) {
        Some(pid) => format!("pid {pid} owns it"),
        None => "started outside this binary".into(),
    })
}

/// The dialable host and port of a dashboard URL.
pub fn split_host_port(url: &str) -> Option<(String, String)> {
    let rest = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
        .unwrap_or(url);
    let authority = rest
        .split('/')
        .next()
        .unwrap_or_default()
        .trim_end_matches('/');
    let (host, port) = authority.rsplit_once(':')?;
    if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let host = host.trim_start_matches('[').trim_end_matches(']');
    Some((
        (if host.is_empty() { "127.0.0.1" } else { host }).to_owned(),
        port.to_owned(),
    ))
}

/// Whether the gateway at `base_url` answers `/health` with 200.
pub fn healthy(base_url: &str) -> bool {
    http_status(
        "GET",
        &format!("{}{HEALTH_PATH}", base_url.trim_end_matches('/')),
        &[],
        "",
    ) == Some(200)
}

/// Whether the program at `base_url` is a Busbar: any server can answer 200, only ours reports stalls.
pub fn is_busbar(base_url: &str) -> bool {
    let url = format!("{}{HEALTH_PATH}", base_url.trim_end_matches('/'));
    http_exchange("GET", &url, &[], "", 16 << 10).is_some_and(|reply| {
        status_of(&reply) == Some(200) && String::from_utf8_lossy(&reply).contains("\"stall\":")
    })
}

fn http_status(method: &str, url: &str, headers: &[(&str, &str)], body: &str) -> Option<u16> {
    status_of(&http_exchange(method, url, headers, body, 16)?)
}

fn status_of(reply: &[u8]) -> Option<u16> {
    // The status line is ASCII; a cut through the body must not lose it.
    String::from_utf8_lossy(reply).split_whitespace().nth(1)?.parse().ok()
}

/// Minimal blocking HTTP/1.1 exchange, enough for loopback probes (2s budget). Returns up to `want`
/// bytes of the reply.
fn http_exchange(method: &str, url: &str, headers: &[(&str, &str)], body: &str, want: usize) -> Option<Vec<u8>> {
    let (host, port) = split_host_port(url)?;
    let path = url
        .strip_prefix("http://")
        .and_then(|r| r.find('/').map(|i| &r[i..]))
        .unwrap_or("/");
    let timeout = Duration::from_secs(2);
    let addr = (host.as_str(), port.parse::<u16>().ok()?)
        .to_socket_addrs()
        .ok()?
        .next()?;
    let mut stream = TcpStream::connect_timeout(&addr, timeout).ok()?;
    stream.set_read_timeout(Some(timeout)).ok()?;
    stream.set_write_timeout(Some(timeout)).ok()?;
    let mut request =
        format!("{method} {path} HTTP/1.1\r\nHost: {host}:{port}\r\nConnection: close\r\n");
    for (name, value) in headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    if !body.is_empty() {
        request.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            body.len()
        ));
    }
    request.push_str("\r\n");
    request.push_str(body);
    stream.write_all(request.as_bytes()).ok()?;
    let mut reply = vec![0u8; want];
    let mut read = 0;
    while read < want {
        match stream.read(&mut reply[read..]) {
            Ok(0) | Err(_) => break,
            Ok(n) => read += n,
        }
    }
    reply.truncate(read);
    Some(reply)
}

fn log_size(paths: &Paths) -> std::io::Result<u64> {
    match fs::metadata(&paths.log) {
        Ok(m) => Ok(m.len()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(e) => Err(e),
    }
}

/// The last `n` bytes of the log (all of it when shorter).
fn read_tail(paths: &Paths, n: u64) -> std::io::Result<Vec<u8>> {
    let mut file = File::open(&paths.log)?;
    let size = log_size(paths)?;
    let offset = size.saturating_sub(n);
    file.seek(SeekFrom::Start(offset))?;
    let mut tail = Vec::with_capacity((size - offset) as usize);
    file.take(size - offset).read_to_end(&mut tail)?;
    Ok(tail)
}

/// Opens the run log for append after trimming it to [`RUN_LOG_MAX_BYTES`].
pub fn open_run_log(paths: &Paths) -> std::io::Result<File> {
    fs::create_dir_all(&paths.dir)?;
    trim_if_oversized(paths)?;
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(&paths.log)
}

/// Keeps the newest [`RUN_LOG_MAX_BYTES`] and moves the discarded head aside as
/// `gateway.log.1` (one generation, overwritten each time).
pub fn trim_if_oversized(paths: &Paths) -> std::io::Result<()> {
    let size = log_size(paths)?;
    if size <= RUN_LOG_MAX_BYTES {
        return Ok(());
    }
    move_head_aside(paths, size - RUN_LOG_MAX_BYTES)?;
    let keep = read_tail(paths, RUN_LOG_MAX_BYTES)?;
    busbar_core::atomicfile::write_file(&paths.log, &keep, 0o644)
        .map_err(|e| std::io::Error::other(format!("rewrite trimmed {}: {e}", paths.log.display())))
}

/// The same limit for the server that writes the log now. It keeps its open handle, so the file is
/// copied aside and emptied instead of replaced.
pub fn rotate_run_log(paths: &Paths) -> std::io::Result<()> {
    let size = log_size(paths)?;
    if size <= RUN_LOG_MAX_BYTES {
        return Ok(());
    }
    move_head_aside(paths, size)?;
    OpenOptions::new().write(true).open(&paths.log)?.set_len(0)
}

fn move_head_aside(paths: &Paths, head_bytes: u64) -> std::io::Result<()> {
    let src = File::open(&paths.log)?;
    let mut dst_path = paths.log.clone().into_os_string();
    dst_path.push(".1");
    let mut dst = File::create(dst_path)?;
    std::io::copy(&mut src.take(head_bytes), &mut dst)?;
    Ok(())
}

/// Last `max_lines` whole lines of the run log (`0` = everything in the window).
pub fn log_tail(paths: &Paths, max_lines: usize) -> String {
    let Ok(mut data) = read_tail(paths, LOG_TAIL_MAX_BYTES) else {
        return String::new();
    };
    // A full window lands mid-line: drop that fragment.
    if data.len() as u64 == LOG_TAIL_MAX_BYTES
        && let Some(nl) = data.iter().position(|b| *b == b'\n')
    {
        data.drain(..=nl);
    }
    if data.is_empty() {
        return String::new();
    }
    let text = String::from_utf8_lossy(&data);
    let lines: Vec<&str> = text.trim_end_matches(['\r', '\n']).split('\n').collect();
    let start = if max_lines > 0 {
        lines.len().saturating_sub(max_lines)
    } else {
        0
    };
    lines[start..].join("\n")
}

/// Whether the run log's tail carries a failed-listen marker.
pub fn bind_failure_seen(paths: &Paths) -> bool {
    let Ok(chunk) = read_tail(paths, STARTUP_LOG_SCAN_BYTES) else {
        return false;
    };
    let text = String::from_utf8_lossy(&chunk);
    BIND_FAILURE_MARKERS.iter().any(|m| text.contains(m))
}
