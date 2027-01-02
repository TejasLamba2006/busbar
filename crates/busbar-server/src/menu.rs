//! The interactive interface picker shown by a bare invocation on a terminal.

use std::{
    io::{BufRead, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use busbar_core::config::Config;

use crate::{
    cmd::{
        binary_name, control_service, daemon_url, restart_detached, start_detached, status_detached,
        stop_detached,
    },
    daemon::{self, Paths, StartError, StartResult},
    proc,
    service::Host,
    updater,
};

/// Maps the typed line to a menu key. Enter takes the default (dashboard);
/// anything unrecognised exits rather than looping.
pub fn parse_choice(line: &str) -> &'static str {
    match line.trim() {
        "" => "1",
        "1" => "1",
        "2" => "2",
        "3" => "3",
        "4" => "4",
        "5" => "5",
        "6" => "6",
        _ => "0",
    }
}

/// One line, or `None` when the stream ended without yielding anything: that is
/// how "never was an operator" differs from "the operator pressed Ctrl+Z".
pub fn read_choice(input: &mut dyn BufRead) -> Option<String> {
    let mut line = String::new();
    match input.read_line(&mut line) {
        Err(_) => Some("0".into()),
        Ok(_) if line.is_empty() => None,
        Ok(_) => Some(line),
    }
}

/// Header, the live daemon state and the numbered items.
pub fn menu_text(cfg: &Config, paths: &Paths) -> String {
    let state = match daemon::running_pid(paths) {
        Some(pid) => format!("\x1b[32mrunning (pid {pid})\x1b[0m"),
        None => "stopped".into(),
    };
    format!(
        "\n  {} v{} ({}/{})\n  Server: {}  [{state}]\n\n  1) Open dashboard (Web UI)\n  2) Start in background\n  3) Start in this terminal (foreground)\n  4) Stop background server\n  5) Show status\n  6) Run in background with tray icon (frees the terminal)\n  0) Exit\n\n  Choose [1]: ",
        binary_name(),
        updater::CURRENT_VERSION,
        std::env::consts::OS.replace("macos", "darwin"),
        std::env::consts::ARCH,
        daemon_url(cfg),
    )
}

pub async fn run_menu(
    out: &mut dyn Write,
    input: &mut dyn BufRead,
    config: Config,
    forward: &[String],
) -> anyhow::Result<()> {
    let paths = Paths::new(&config.data_dir);
    let url = daemon_url(&config);
    let start = |p: &Paths, u: &str, a: &[String]| daemon::start(p, u, a);
    let mut first = true;
    loop {
        write!(out, "{}", menu_text(&config, &paths))?;
        out.flush()?;
        let Some(line) = read_choice(input) else {
            // EOF before a byte arrived: /dev/null and closed pipes are character
            // devices, so there is nobody behind it — boot the server as before.
            if first {
                return crate::cli::serve(config).await;
            }
            return Ok(());
        };
        first = false;
        match parse_choice(&line) {
            "1" => return open_dashboard(out, &paths, &url, forward),
            "2" => return start_detached(out, &paths, &url, forward, &start),
            "3" => return crate::cli::serve(config).await,
            "4" => {
                if !control_service(out, &Host::real(), &paths, &url, "stop")? {
                    stop_detached(out, &paths, config.port)?;
                }
            }
            "5" => {
                if !control_service(out, &Host::real(), &paths, &url, "status")? {
                    status_detached(out, &paths, &url)?;
                }
            }
            "6" => return start_tray(out, &TraySeams::real(), &paths, &config, forward),
            _ => return Ok(()),
        }
    }
}

/// The calls `start_tray` makes, swappable in tests.
type TraySpawn = dyn Fn(&Path, u16) -> anyhow::Result<()>;
type DaemonStart = Box<dyn Fn(&str, &[String]) -> Result<StartResult, StartError>>;

pub struct TraySeams {
    pub self_executable: Box<dyn Fn() -> std::io::Result<PathBuf>>,
    pub daemon_running: Box<dyn Fn() -> Option<u32>>,
    pub daemon_start: DaemonStart,
    pub spawn_tray: Box<TraySpawn>,
}

impl TraySeams {
    pub fn real() -> TraySeams {
        TraySeams {
            self_executable: Box::new(proc::self_executable),
            daemon_running: Box::new(|| daemon::running_pid(&Paths::resolve())),
            daemon_start: Box::new(|url, args| daemon::start(&Paths::resolve(), url, args)),
            spawn_tray: Box::new(spawn_tray_process),
        }
    }
}

pub fn tray_binary_name() -> String {
    format!("{}-tray", binary_name())
}

/// Hands the tray to its own binary and returns, leaving the terminal free. Only
/// the sibling binary is tried: a PATH lookup could pick up another install.
pub fn start_tray(
    out: &mut dyn Write,
    seams: &TraySeams,
    paths: &Paths,
    config: &Config,
    forward: &[String],
) -> anyhow::Result<()> {
    let self_path =
        (seams.self_executable)().map_err(|e| anyhow::anyhow!("tray: locate this binary: {e}"))?;
    let mut exe = self_path
        .parent()
        .unwrap_or(Path::new("."))
        .join(tray_binary_name());
    if cfg!(windows) {
        exe.set_extension("exe");
    }
    if !exe.exists() {
        writeln!(
            out,
            "tray companion {} not found next to {}; falling back to background server...",
            exe.file_name().unwrap_or_default().to_string_lossy(),
            self_path.file_name().unwrap_or_default().to_string_lossy()
        )?;
        let start = |p: &Paths, u: &str, a: &[String]| daemon::start(p, u, a);
        return start_detached(out, paths, &daemon_url(config), forward, &start);
    }
    if (seams.daemon_running)().is_none() {
        match (seams.daemon_start)(&daemon_url(config), forward) {
            Ok(_) | Err(StartError::AlreadyRunning { .. } | StartError::PortHeld { .. }) => {}
            Err(e) => return Err(e.into()),
        }
    }
    (seams.spawn_tray)(&exe, config.port)?;
    writeln!(
        out,
        "Tray started. Right-click the icon to open the dashboard or quit."
    )?;
    Ok(())
}

fn spawn_tray_process(exe: &Path, port: u16) -> anyhow::Result<()> {
    let mut command = Command::new(exe);
    command
        .args(["--port", &port.to_string()])
        .stdin(Stdio::null());
    daemon::spawn_detached(&mut command).map_err(|e| {
        anyhow::anyhow!(
            "tray: start {}: {e}",
            exe.file_name().unwrap_or_default().to_string_lossy()
        )
    })?;
    Ok(())
}

/// Makes sure the daemon is up, then hands the dashboard URL to the platform browser.
fn open_dashboard(
    out: &mut dyn Write,
    paths: &Paths,
    url: &str,
    forward: &[String],
) -> anyhow::Result<()> {
    let mut target = format!("{url}/dashboard");
    if daemon::running_pid(paths).is_none() {
        match daemon::start(paths, url, forward) {
            Ok(res) if !res.url.is_empty() => target = res.url,
            Ok(_) | Err(StartError::AlreadyRunning { .. }) => {}
            Err(e) => return Err(e.into()),
        }
    }
    writeln!(out, "Opening {target}")?;
    open_in_browser(&target)
}

/// The OS opener; the URL comes from the daemon's own listen address.
fn open_in_browser(target: &str) -> anyhow::Result<()> {
    let mut command = if cfg!(windows) {
        let mut c = Command::new("rundll32");
        c.args(["url.dll,FileProtocolHandler", target]);
        c
    } else if cfg!(target_os = "macos") {
        let mut c = Command::new("open");
        c.arg(target);
        c
    } else {
        let mut c = Command::new("xdg-open");
        c.arg(target);
        c
    };
    command.spawn()?;
    Ok(())
}

/// Used by the `restart` flow of the menu-less commands; kept here so the menu and
/// CLI share one restart helper.
pub fn restart(
    out: &mut dyn Write,
    paths: &Paths,
    config: &Config,
    forward: &[String],
) -> anyhow::Result<()> {
    restart_detached(out, paths, &daemon_url(config), config.port, forward)
}
