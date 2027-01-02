//! Daemon-facing CLI commands: start/stop/restart/status/logs, service, bench.

use std::io::Write;

use busbar_core::config::Config;

use crate::{
    daemon::{self, Paths, StartError, StartResult},
    service::{self, Backend, Host, Info, ServiceError},
};

pub fn binary_name() -> &'static str {
    "busbar"
}

/// Address the background daemon is expected to answer on. A wildcard bind host
/// is not dialable, so only an explicit address is used.
pub fn daemon_url(cfg: &Config) -> String {
    url_for_port(cfg, i64::from(cfg.port))
}

pub fn url_for_port(cfg: &Config, port: i64) -> String {
    if port <= 0 {
        return if cfg.port == 0 {
            format!("http://127.0.0.1:{}", busbar_core::config::DEFAULT_PORT)
        } else {
            daemon_url(cfg)
        };
    }
    let host = cfg.host.trim();
    if !host.is_empty() && !is_wildcard_host(host) {
        return format!("http://{}", join_host_port(host, &port.to_string()));
    }
    format!("http://127.0.0.1:{port}")
}

pub fn is_wildcard_host(host: &str) -> bool {
    matches!(host, "0.0.0.0" | "::" | "[::]" | "*")
}

pub fn join_host_port(host: &str, port: &str) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

/// The root flags forwarded to the background child as `--name=value`, so an
/// explicit false survives the hand-off.
pub fn forward_args(
    cli: &busbar_core::config::CliParams,
    auto_update_set: bool,
    guard_set: bool,
) -> Vec<String> {
    let mut args = Vec::new();
    for (name, value) in [
        ("rtk", cli.rtk),
        ("caveman", cli.caveman),
        ("ponytail", cli.ponytail),
        ("adhd", cli.adhd),
    ] {
        if let Some(v) = value {
            args.push(format!("--{name}={v}"));
        }
    }
    if auto_update_set {
        args.push(format!("--auto-update={}", cli.auto_update));
    }
    if guard_set {
        args.push(format!("--no-injection-guard={}", cli.no_injection_guard));
    }
    args
}

pub type StartFn<'a> = &'a dyn Fn(&Paths, &str, &[String]) -> Result<StartResult, StartError>;

/// Runs the server as a background daemon and returns.
pub fn start_detached(
    out: &mut dyn Write,
    paths: &Paths,
    url: &str,
    forward: &[String],
    start: StartFn<'_>,
) -> anyhow::Result<()> {
    match start(paths, url, forward) {
        // The sentinel wrapped with the port owner (no pid file names it) is the same answer.
        Err(StartError::AlreadyRunning { pid, url }) => {
            writeln!(out, "{} already running (pid {pid}) → {url}", binary_name())?;
            Ok(())
        }
        // A Busbar no pid file names, such as a service. Anything else on the port is an error.
        Err(StartError::PortHeld { url, .. }) if daemon::is_busbar(&url) => {
            writeln!(out, "{} already running → {url}", binary_name())?;
            Ok(())
        }
        Err(e) => Err(e.into()),
        Ok(res) => {
            writeln!(
                out,
                "{} started in background (pid {})",
                binary_name(),
                res.pid
            )?;
            writeln!(out, "  Dashboard: {}", res.url)?;
            writeln!(out, "  Log:       {}", paths.log.display())?;
            writeln!(out, "  Stop with: {} stop", binary_name())?;
            Ok(())
        }
    }
}

pub fn stop_detached(out: &mut dyn Write, paths: &Paths, port: u16) -> anyhow::Result<()> {
    let res = daemon::stop(paths, port)?;
    if !res.stopped {
        writeln!(out, "{} is not running in background.", binary_name())?;
    } else {
        writeln!(out, "{} stopped (pid {}).", binary_name(), res.pid)?;
    }
    Ok(())
}

pub fn restart_detached(
    out: &mut dyn Write,
    paths: &Paths,
    url: &str,
    port: u16,
    forward: &[String],
) -> anyhow::Result<()> {
    let res = daemon::restart(paths, url, port, forward)?;
    writeln!(
        out,
        "{} restarted in background (pid {})",
        binary_name(),
        res.pid
    )?;
    writeln!(out, "  Dashboard: {}", res.url)?;
    writeln!(out, "  Log:       {}", paths.log.display())?;
    Ok(())
}

pub fn status_detached(out: &mut dyn Write, paths: &Paths, url: &str) -> anyhow::Result<()> {
    match daemon::running_pid(paths) {
        None => writeln!(out, "{} is not running in background.", binary_name())?,
        Some(pid) => {
            writeln!(
                out,
                "{} is running in background (pid {pid})",
                binary_name()
            )?;
            writeln!(out, "  Dashboard: {url}")?;
            writeln!(out, "  Log:       {}", paths.log.display())?;
        }
    }
    Ok(())
}

/// `stop`, `restart` or `status` for a gateway the init system runs. `false`: a `busbar start`
/// daemon of this data directory runs, or no service does, and the caller handles the daemon.
pub fn control_service(
    out: &mut dyn Write,
    host: &Host,
    paths: &Paths,
    url: &str,
    verb: &str,
) -> anyhow::Result<bool> {
    if daemon::running_pid(paths).is_some() {
        return Ok(false);
    }
    let Some(info) = host.status().filter(|info| info.active) else {
        return Ok(false);
    };
    if verb == "status" {
        writeln!(out, "{} is running as a service ({})", binary_name(), info.backend)?;
        writeln!(out, "  Dashboard: {url}")?;
        writeln!(out, "  Inspect:   {}", info.backend.inspect_hint())?;
    } else {
        let info = host.control(verb)?;
        print_supervised(out, verb, &info)?;
    }
    Ok(true)
}

pub fn logs_detached(out: &mut dyn Write, paths: &Paths, lines: Option<i64>) -> anyhow::Result<()> {
    let lines = lines.filter(|n| *n > 0).unwrap_or(40) as usize;
    let tail = daemon::log_tail(paths, lines);
    if tail.is_empty() {
        writeln!(out, "No background log yet at {}", paths.log.display())?;
    } else {
        writeln!(out, "{tail}")?;
    }
    Ok(())
}

// ---- service -------------------------------------------------------------

pub fn service_install(
    out: &mut dyn Write,
    host: &Host,
    exe: &std::path::Path,
    paths: &Paths,
    port: u16,
    forward: &[String],
) -> anyhow::Result<()> {
    // The service starts without this shell's environment, so the entry carries both.
    let data_dir = std::path::absolute(&paths.data_dir)?;
    let mut args: Vec<String> = forward.iter().filter(|a| !a.starts_with("--port=")).cloned().collect();
    args.push(format!("--port={port}"));
    args.push(format!("--data-dir={}", data_dir.display()));
    let info = host.install(exe, &args)?;
    warn_pid_conflict(out, paths)?;
    writeln!(out, "Autostart installed via {}", info.backend)?;
    writeln!(out, "  Entry:   {}", info.path)?;
    writeln!(out, "  Command: {}", info.exec)?;
    if info.active_unknown {
        writeln!(
            out,
            "  State:   enabled — its current state could not be read on this system."
        )?;
    } else if info.active {
        writeln!(
            out,
            "  State:   enabled and running — it will start automatically on boot."
        )?;
    } else if info.enabled {
        writeln!(
            out,
            "  State:   enabled — it will start automatically on next boot."
        )?;
        writeln!(
            out,
            "  Note:    the current gateway (if any) keeps running; reboot or run `{} service restart` to hand over.",
            binary_name()
        )?;
    }
    if info.backend == Backend::SystemdUser {
        writeln!(
            out,
            "  Tip:     run `loginctl enable-linger $USER` to keep it alive after logout."
        )?;
    }
    let hint = info.backend.inspect_hint();
    if !hint.is_empty() {
        writeln!(out, "  Inspect: {hint}")?;
    }
    Ok(())
}

pub fn service_uninstall(out: &mut dyn Write, host: &Host) -> anyhow::Result<()> {
    match host.uninstall() {
        Err(_) => {
            // Nothing removed: genuinely not installed, or every removal failed.
            if let Some(info) = host.status() {
                anyhow::bail!(
                    "failed to remove {} entry {} — check permissions and retry",
                    info.backend,
                    info.path
                );
            }
            writeln!(out, "{} autostart is not installed.", binary_name())?;
        }
        Ok(removed) => {
            for info in removed {
                writeln!(out, "Removed {} entry: {}", info.backend, info.path)?;
            }
            writeln!(
                out,
                "Autostart uninstalled — the gateway will no longer start on boot."
            )?;
        }
    }
    Ok(())
}

fn warn_pid_conflict(out: &mut dyn Write, paths: &Paths) -> std::io::Result<()> {
    if let Some(pid) = daemon::running_pid(paths) {
        writeln!(
            out,
            "  Warning: background daemon (pid {pid}) from `{n} start` is also running — both bind the same port. Keep one: `{n} stop` or `{n} service stop`.",
            n = binary_name()
        )?;
    }
    Ok(())
}

fn active_state(info: &Info) -> String {
    if info.active_unknown {
        "active: unknown".into()
    } else {
        format!("active: {}", info.active)
    }
}

/// What a supervised start/stop/restart should fall back to.
pub enum Fallback {
    /// Not installed, or the backend has no supervisor: use the pid-file daemon.
    Daemon,
}

pub fn service_status(out: &mut dyn Write, host: &Host) -> anyhow::Result<()> {
    let Some(info) = host.status() else {
        writeln!(out, "{} autostart is not installed.", binary_name())?;
        writeln!(out, "  Install with: {} service install", binary_name())?;
        return Ok(());
    };
    writeln!(out, "Autostart backend: {}", info.backend)?;
    writeln!(out, "  Entry:   {}", info.path)?;
    if !info.exec.is_empty() {
        writeln!(out, "  Command: {}", info.exec)?;
    }
    writeln!(out, "  Enabled: {}", info.enabled)?;
    if info.active_unknown {
        writeln!(
            out,
            "  Active:  unknown (this backend could not be interrogated)"
        )?;
    } else {
        writeln!(out, "  Active:  {}", info.active)?;
    }
    let hint = info.backend.inspect_hint();
    if !hint.is_empty() {
        writeln!(out, "  Inspect: {hint}")?;
    }
    Ok(())
}

/// `Ok(Some(info))` = handled by the supervisor; `Ok(None)` = fall back to the daemon.
pub fn supervised(result: Result<Info, ServiceError>) -> anyhow::Result<Option<Info>> {
    match result {
        Ok(info) => Ok(Some(info)),
        Err(ServiceError::NotInstalled | ServiceError::NoSupervisor) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub fn print_supervised(out: &mut dyn Write, verb: &str, info: &Info) -> std::io::Result<()> {
    match verb {
        "start" => writeln!(
            out,
            "{} started via {} ({}, starts on boot)",
            binary_name(),
            info.backend,
            active_state(info)
        ),
        "stop" => writeln!(
            out,
            "{} stopped via {} (still enabled for boot)",
            binary_name(),
            info.backend
        ),
        _ => writeln!(
            out,
            "{} restarted via {} ({})",
            binary_name(),
            info.backend,
            active_state(info)
        ),
    }
}

// ---- bench ---------------------------------------------------------------

/// Resolved `bench` options.
pub struct BenchArgs {
    pub target: Option<String>,
    pub path: String,
    pub method: Option<String>,
    pub body: Option<String>,
    pub api_key: Option<String>,
    pub concurrency: i64,
    pub requests: i64,
    pub timeout: std::time::Duration,
}

pub async fn bench_run(out: &mut dyn Write, cfg: &Config, args: BenchArgs) -> anyhow::Result<()> {
    let target = args
        .target
        .clone()
        .unwrap_or_else(|| format!("{}{}", daemon_url(cfg), args.path));
    let mut method = args.method.clone().unwrap_or_else(|| "GET".into());
    if args.body.as_deref().is_some_and(|b| !b.is_empty()) && args.method.is_none() {
        method = "POST".into();
    }
    if args.concurrency <= 0 || args.requests <= 0 {
        anyhow::bail!(
            "bench: --concurrency and --requests must be > 0 (got {} and {})",
            args.concurrency,
            args.requests
        );
    }
    writeln!(
        out,
        "bench {method} {target}  c={} n={}",
        args.concurrency, args.requests
    )?;
    let result = crate::bench::run(&crate::bench::Config {
        url: target,
        method,
        body: args.body.filter(|b| !b.is_empty()).map(String::into_bytes),
        headers: args
            .api_key
            .filter(|k| !k.is_empty())
            .map(|k| vec![("Authorization".to_owned(), format!("Bearer {k}"))])
            .unwrap_or_default(),
        concurrency: args.concurrency as usize,
        requests: args.requests as usize,
        timeout: args.timeout,
    })
    .await
    .map_err(|e| anyhow::anyhow!("bench: {e}"))?;
    write!(out, "{}", crate::bench::report(&result))?;
    if result.failed > 0 {
        anyhow::bail!(
            "bench: {} of {} requests failed",
            result.failed,
            result.total
        );
    }
    Ok(())
}

/// Backend chosen for `service install --backend`: sets the override the host reads.
pub fn service_host(backend: Option<&str>) -> Host {
    let mut host = Host::real();
    if let Some(b) = backend.filter(|b| !b.is_empty()) {
        let forced = b.to_owned();
        let inner = std::mem::replace(&mut host.env, Box::new(|_| None));
        host.env = Box::new(move |k| {
            if k == service::BACKEND_OVERRIDE_ENV {
                Some(forced.clone())
            } else {
                inner(k)
            }
        });
    }
    host
}
