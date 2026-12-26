//! Spawning and watching cloudflared (Go `cloudflared_spawn.go`, `cloudflared_process.go`,
//! `cloudflared_unix.go`, `cloudflared_windows.go`).

use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};

use parking_lot::Mutex;
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::Command,
    sync::{mpsc, watch},
};

use super::pid::{clear_pid, kill_process, save_pid};
use super::state::Paths;

/// The upstream Node implementation waits 90s for the URL; so does this.
const QUICK_TUNNEL_TIMEOUT: Duration = Duration::from_secs(90);
const TAIL_LIMIT: usize = 32 * 1024;

pub type OnUrl = Arc<dyn Fn(String) + Send + Sync>;

/// One cloudflared invocation.
#[derive(Clone, Default)]
pub struct SpawnOptions {
    /// `tunnel --url <origin>` with no account; otherwise `tunnel run --token <token>`.
    pub quick_tunnel: bool,
    pub token: String,
    /// `http://127.0.0.1:<port>` for quick tunnels.
    pub origin: String,
    /// http2 | quic | auto.
    pub protocol: String,
    /// Quick-tunnel config placeholder.
    pub config_path: Option<PathBuf>,
    /// Called for a rotated quick-tunnel URL (every URL after the first).
    pub on_url: Option<OnUrl>,
}

/// The detached child and, for a quick tunnel, the URL it was assigned. A named tunnel has no
/// URL to discover: the operator's DNS already points at it.
#[derive(Clone, Debug, Default)]
pub struct SpawnResult {
    pub pid: u32,
    pub tunnel_url: String,
}

/// Recent connector output for the whole service. It outlives a spawn because the failure
/// worth diagnosing (an origin on the wrong port) shows up after the spawn has returned.
pub struct OutputTail {
    buf: Mutex<Vec<u8>>,
}

impl OutputTail {
    pub fn new() -> Self {
        Self {
            buf: Mutex::new(Vec::new()),
        }
    }

    pub fn write(&self, chunk: &[u8]) {
        let mut buf = self.buf.lock();
        buf.extend_from_slice(chunk);
        if buf.len() > TAIL_LIMIT {
            let excess = buf.len() - TAIL_LIMIT;
            buf.drain(..excess);
        }
    }

    pub fn snapshot(&self) -> String {
        String::from_utf8_lossy(&self.buf.lock()).into_owned()
    }

    pub fn reset(&self) {
        self.buf.lock().clear();
    }
}

impl Default for OutputTail {
    fn default() -> Self {
        Self::new()
    }
}

/// What a spawn needs from its service.
#[derive(Clone)]
pub struct SpawnEnv {
    pub paths: Paths,
    pub tail: Arc<OutputTail>,
}

/// An origin that does not match this gateway's port: the failure a health-check timeout cannot
/// distinguish from a dead tunnel.
#[derive(Debug, PartialEq, Eq)]
pub struct OriginMismatch {
    pub configured: String,
    pub expected: u16,
}

/// Reads the connector's output for `originService=<url>` naming a port other than the
/// gateway's. A connector that reaches its origin does not print it.
pub fn detect_origin_mismatch(output: &str, expected_port: u16) -> Option<OriginMismatch> {
    if output.is_empty() || expected_port == 0 {
        return None;
    }
    for line in output.split('\n') {
        let Some(idx) = line.find("originService=") else {
            continue;
        };
        let field = &line[idx + "originService=".len()..];
        let field = field
            .find([' ', '\t', '\r'])
            .map_or(field, |end| &field[..end])
            .trim();
        if field.is_empty() {
            continue;
        }
        let Ok(url) = url::Url::parse(field) else {
            continue;
        };
        // An origin with no port is 80 or 443, neither of which is this gateway's default.
        let Some(port) = url.port() else { continue };
        if port != expected_port {
            return Some(OriginMismatch {
                configured: field.to_owned(),
                expected: expected_port,
            });
        }
    }
    None
}

/// Pulls a tunnel token out of whatever the operator pasted: the dashboard's install command
/// (`cloudflared service install eyJ...`) arrives as one string and `--token` would receive
/// all of it.
pub fn extract_connector_token(raw: &str) -> String {
    let raw = raw.trim();
    if raw.is_empty() || !raw.contains(char::is_whitespace) {
        return raw.to_owned();
    }
    raw.split_whitespace()
        .find(|field| is_connector_token(field))
        .unwrap_or(raw)
        .to_owned()
}

/// A base64url blob, long. Not necessarily a JWT: tokens of API-created tunnels carry no dots.
fn is_connector_token(s: &str) -> bool {
    s.len() >= 40
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

pub fn build_args(opts: &SpawnOptions) -> Vec<String> {
    let mut args: Vec<String> = if opts.quick_tunnel {
        [
            "tunnel",
            "--url",
            opts.origin.as_str(),
            "--no-autoupdate",
            "--retries",
            "99",
        ]
        .map(str::to_owned)
        .into()
    } else {
        return [
            "tunnel",
            "run",
            "--dns-resolver-addrs",
            "1.1.1.1:53",
            "--token",
            extract_connector_token(&opts.token).as_str(),
        ]
        .map(str::to_owned)
        .into();
    };
    if let Some(config) = &opts.config_path {
        args.push("--config".into());
        args.push(config.to_string_lossy().into_owned());
    }
    if !opts.protocol.is_empty() {
        args.push("--protocol".into());
        args.push(opts.protocol.clone());
    }
    args
}

/// The tunnel hostname in a chunk of output. `api.trycloudflare.com` is the control plane, not
/// the endpoint; the last other match wins because the candidate is printed before the
/// connection is confirmed.
pub fn extract_quick_tunnel_url(text: &str) -> String {
    let mut last = String::new();
    let mut rest = text;
    while let Some(idx) = rest.find("https://") {
        rest = &rest[idx + "https://".len()..];
        let end = rest
            .find([' ', '\t', '\r', '\n', '"', '\'', '`', ',', ';', ')'])
            .unwrap_or(rest.len());
        let host = &rest[..end];
        if host.ends_with(".trycloudflare.com") && host != "api.trycloudflare.com" {
            last = format!("https://{host}");
        }
    }
    last
}

/// Forwards a cloudflared pipe to the console log. It is a drain as well: a pipe nobody reads
/// fills its buffer and blocks the child. Only severity-bearing lines are logged above debug.
async fn drain_to_log(mut reader: impl AsyncRead + Unpin, tail: Option<Arc<OutputTail>>) {
    let mut chunk = vec![0u8; 8192];
    let mut pending: Vec<u8> = Vec::new();
    loop {
        let n = match reader.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        if let Some(tail) = &tail {
            tail.write(&chunk[..n]);
        }
        pending.extend_from_slice(&chunk[..n]);
        while let Some(pos) = pending.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = pending.drain(..=pos).collect();
            log_line(&String::from_utf8_lossy(&line));
        }
        if pending.len() > 1 << 20 {
            pending.clear();
        }
    }
    if !pending.is_empty() {
        log_line(&String::from_utf8_lossy(&pending));
    }
}

fn log_line(line: &str) {
    let line = line.trim();
    if line.is_empty() {
        return;
    }
    if line.contains("ERR") || line.contains("error") {
        tracing::error!(target: "cloudflared", "{line}");
    } else if line.contains("WRN") || line.contains("failed") {
        tracing::warn!(target: "cloudflared", "{line}");
    } else {
        tracing::debug!(target: "cloudflared", "{line}");
    }
}

/// Starts cloudflared detached from the caller's request: the HTTP request finishes, the tab
/// closes, the dashboard restarts, and the tunnel must survive all three.
pub async fn spawn_cloudflared(
    env: &SpawnEnv,
    bin: &Path,
    opts: SpawnOptions,
) -> Result<SpawnResult, String> {
    // A mismatch detected later must belong to this connector, not to the previous one.
    env.tail.reset();
    let args = build_args(&opts);
    let mut cmd = Command::new(bin);
    cmd.args(&args)
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    configure_detached(&mut cmd);

    let mut child = cmd.spawn().map_err(|e| {
        tracing::error!(bin = %bin.display(), error = %e, "cloudflared failed to start");
        format!("tunnel.spawnCloudflared: start: {e}")
    })?;
    let pid = child.id().ok_or("tunnel.spawnCloudflared: child exited at once")?;
    tracing::info!(pid, args = %redacted(&args), "cloudflared started");
    if let Err(e) = save_pid(&env.paths, pid) {
        // A tunnel that is up but unrecorded cannot be found again.
        kill_process(pid);
        return Err(format!("tunnel.spawnCloudflared: record pid: {e}"));
    }
    let (Some(stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) else {
        kill_process(pid);
        return Err("tunnel.spawnCloudflared: output pipes unavailable".into());
    };
    // Reaps the child so it does not linger as a zombie, and lets the URL wait notice an exit.
    let (exited_tx, exited_rx) = watch::channel(false);
    tokio::spawn(async move {
        let _ = child.wait().await;
        let _ = exited_tx.send(true);
    });

    if opts.quick_tunnel {
        match await_quick_tunnel_url(pid, stdout, stderr, exited_rx, opts.on_url).await {
            Ok(url) => Ok(SpawnResult {
                pid,
                tunnel_url: url,
            }),
            Err(e) => {
                kill_process(pid);
                let _ = clear_pid(&env.paths, pid);
                Err(e)
            }
        }
    } else {
        // A named tunnel has no URL to discover, but its output is the only record of why a
        // connector failed (bad token, unrouted hostname, blocked port).
        tokio::spawn(drain_to_log(stdout, Some(env.tail.clone())));
        tokio::spawn(drain_to_log(stderr, Some(env.tail.clone())));
        Ok(SpawnResult {
            pid,
            tunnel_url: String::new(),
        })
    }
}

fn redacted(args: &[String]) -> String {
    let mut out = Vec::with_capacity(args.len());
    let mut hide = false;
    for arg in args {
        out.push(if std::mem::take(&mut hide) {
            "***"
        } else {
            hide = arg == "--token";
            arg.as_str()
        });
    }
    out.join(" ")
}

async fn scan(
    mut reader: impl AsyncRead + Unpin,
    urls: mpsc::Sender<String>,
    last_output: Arc<Mutex<String>>,
) {
    let mut buf = vec![0u8; 4096];
    loop {
        let n = match reader.read(&mut buf).await {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        let chunk = String::from_utf8_lossy(&buf[..n]).into_owned();
        {
            let mut keep = last_output.lock();
            keep.push_str(&chunk);
            if keep.len() > 4000 {
                let mut cut = keep.len() - 4000;
                while !keep.is_char_boundary(cut) {
                    cut += 1;
                }
                keep.drain(..cut);
            }
        }
        let url = extract_quick_tunnel_url(&chunk);
        if !url.is_empty() {
            // A full channel means a URL is already queued; drop this one.
            let _ = urls.try_send(url);
        }
    }
}

/// Reads cloudflared's output until the assigned trycloudflare.com hostname appears. Both pipes
/// are read concurrently: a pipe nobody drains blocks the child.
async fn await_quick_tunnel_url(
    pid: u32,
    stdout: impl AsyncRead + Unpin + Send + 'static,
    stderr: impl AsyncRead + Unpin + Send + 'static,
    mut exited: watch::Receiver<bool>,
    on_url: Option<OnUrl>,
) -> Result<String, String> {
    let (tx, mut rx) = mpsc::channel::<String>(1);
    let last_output = Arc::new(Mutex::new(String::new()));
    tokio::spawn(scan(stdout, tx.clone(), last_output.clone()));
    tokio::spawn(scan(stderr, tx, last_output.clone()));
    let tail = || {
        let out = last_output.lock();
        if out.is_empty() {
            "(no output)".to_owned()
        } else {
            out.clone()
        }
    };

    let first = tokio::select! {
        url = rx.recv() => url,
        () = tokio::time::sleep(QUICK_TUNNEL_TIMEOUT) => {
            kill_process(pid);
            let last = tail();
            tracing::error!(budget_sec = QUICK_TUNNEL_TIMEOUT.as_secs(), last_output = %last, "no tunnel URL assigned within budget");
            return Err(format!(
                "tunnel.awaitQuickTunnelURL: no tunnel URL within {}s. Last output: {last}",
                QUICK_TUNNEL_TIMEOUT.as_secs()
            ));
        }
        () = async { let _ = exited.wait_for(|gone| *gone).await; } => {
            // Let the readers flush what the child printed before it went.
            tokio::time::timeout(Duration::from_secs(1), rx.recv()).await.ok().flatten()
        }
    };
    let Some(url) = first else {
        let last = tail();
        tracing::error!(last_output = %last, "cloudflared exited before assigning a URL");
        return Err(format!(
            "tunnel.awaitQuickTunnelURL: cloudflared exited before assigning a URL. Last output: {last}"
        ));
    };
    tracing::info!(%url, "quick tunnel URL assigned");
    // The first URL resolves this call; later ones are reconnect notifications.
    tokio::spawn(async move {
        while let Some(url) = rx.recv().await {
            if let Some(on_url) = &on_url {
                on_url(url);
            }
        }
    });
    Ok(url)
}

/// Puts cloudflared in its own session so it survives the dashboard exiting and is never
/// signalled by a terminal the operator closed.
#[cfg(unix)]
fn configure_detached(cmd: &mut Command) {
    // SAFETY: setsid is async-signal-safe and the closure touches no other state.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

/// A new process group with no window, so a console close cannot take the tunnel down.
#[cfg(windows)]
fn configure_detached(cmd: &mut Command) {
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
}

/// Terminates every cloudflared whose command line targets `port`. The PID file only covers
/// the process this binary started; a tunnel left by the Node binary, or by a run whose PID
/// file was lost, still holds the origin. The boundary keeps :20130 from matching :201300.
#[cfg(unix)]
pub async fn kill_cloudflared_by_port(port: u16) {
    if port == 0 {
        return;
    }
    let pattern = format!("cloudflared.*:{port}([^0-9]|$)");
    // pkill exits non-zero when nothing matched, the normal case; the timeout bounds a pkill
    // that hangs on a signal it cannot deliver.
    let mut cmd = Command::new("pkill");
    cmd.args(["-f", &pattern])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let _ = tokio::time::timeout(Duration::from_secs(10), cmd.status()).await;
}

/// Win32_Process is queried rather than `taskkill /FI`, whose filter cannot express "command
/// line contains this port" portably across Windows versions and locales.
#[cfg(windows)]
pub async fn kill_cloudflared_by_port(port: u16) {
    if port == 0 {
        return;
    }
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let script = format!(
        "Get-CimInstance Win32_Process -Filter \"Name='cloudflared.exe'\" | \
         Where-Object {{ $_.CommandLine -match ':{port}(\\D|$)' }} | \
         ForEach-Object {{ Stop-Process -Id $_.ProcessId -Force }}"
    );
    let mut cmd = Command::new("powershell");
    cmd.args([
        "-NoProfile",
        "-NonInteractive",
        "-WindowStyle",
        "Hidden",
        "-Command",
        &script,
    ])
    .stdout(Stdio::null())
    .stderr(Stdio::null())
    .creation_flags(CREATE_NO_WINDOW)
    .kill_on_drop(true);
    let _ = tokio::time::timeout(Duration::from_secs(10), cmd.status()).await;
}
