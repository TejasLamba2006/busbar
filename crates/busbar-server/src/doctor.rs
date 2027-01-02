//! `doctor`: report why the gateway is not reachable, with a platform-aware fix.

use std::{io::Write, path::Path};

use busbar_core::config::{Config, is_postgres_dsn};

use crate::{
    cmd::{binary_name, url_for_port},
    daemon::{self, Paths},
};

/// One diagnosis line: what was observed, whether it is wrong, and what to run next.
#[derive(Clone, Debug)]
pub struct DoctorCheck {
    pub name: &'static str,
    pub ok: bool,
    pub detail: String,
    pub fix: String,
}

impl DoctorCheck {
    fn new(name: &'static str) -> Self {
        DoctorCheck {
            name,
            ok: false,
            detail: String::new(),
            fix: String::new(),
        }
    }

    /// The aligned status line plus an indented fix when failing.
    pub fn format(&self) -> String {
        let mark = if self.ok { "ok  " } else { "FAIL" };
        let mut out = format!("  [{mark}] {:<14} {}", self.name, self.detail);
        if !self.ok && !self.fix.is_empty() {
            out.push_str("\n         fix: ");
            out.push_str(&self.fix);
        }
        out
    }
}

/// The probes the port/daemon checks read; swapped in tests to reach the wedged
/// branch, which needs a live pid claim with a silent listener.
type PortStatusProbe = Box<dyn Fn(&str) -> Option<String>>;

pub struct Probes {
    pub running_pid: Box<dyn Fn() -> Option<u32>>,
    pub port_status: PortStatusProbe,
    pub healthy_at: Box<dyn Fn(&str) -> bool>,
    pub is_windows: bool,
    pub log_path: std::path::PathBuf,
    pub bind_failure_logged: Box<dyn Fn() -> bool>,
}

impl Probes {
    pub fn real(paths: &Paths) -> Probes {
        let (p1, p2, p3) = (paths.clone(), paths.clone(), paths.clone());
        Probes {
            running_pid: Box::new(move || daemon::running_pid(&p1)),
            port_status: Box::new(move |url| daemon::port_busy(&p2, url)),
            healthy_at: Box::new(daemon::healthy),
            is_windows: cfg!(windows),
            log_path: paths.log.clone(),
            bind_failure_logged: Box::new(move || daemon::bind_failure_seen(&p3)),
        }
    }
}

/// Prints every check; `Err` when any failed so `doctor` exits non-zero in scripts.
pub fn run_doctor(
    out: &mut dyn Write,
    cfg: &Config,
    paths: &Paths,
    port_override: Option<i64>,
) -> anyhow::Result<()> {
    run_doctor_with(out, cfg, &Probes::real(paths), port_override)
}

pub fn run_doctor_with(
    out: &mut dyn Write,
    cfg: &Config,
    probes: &Probes,
    port_override: Option<i64>,
) -> anyhow::Result<()> {
    let probe_port = port_override.unwrap_or(i64::from(cfg.port));
    let url = url_for_port(cfg, probe_port);
    let checks = [
        check_config(probe_port, &url),
        check_daemon(probes, &url),
        check_port(probes, &url),
        check_data_dir(&cfg.data_dir),
        check_database(&cfg.database_path()),
        check_log(probes),
    ];
    write!(out, "{} doctor\n  probe: {url}\n\n", binary_name())?;
    let mut failed = 0;
    for check in &checks {
        writeln!(out, "{}", check.format())?;
        if !check.ok {
            failed += 1;
        }
    }
    if failed == 0 {
        write!(out, "\nAll {} checks passed.\n", checks.len())?;
        return Ok(());
    }
    write!(out, "\n{failed} of {} checks failed.\n", checks.len())?;
    anyhow::bail!("doctor: {failed} check(s) failed")
}

/// The resolved port and the URL it probes; an out-of-range port fails.
pub fn check_config(port: i64, url: &str) -> DoctorCheck {
    let mut c = DoctorCheck::new("config");
    c.ok = true;
    c.detail = format!("port {port} → {url}");
    if port <= 0 || port > 65535 {
        c.ok = false;
        c.detail = format!("port {port} is out of range");
        c.fix = "set PORT to a value between 1 and 65535 (environment or DATA_DIR/.env), or pass --port".into();
    }
    c
}

/// A live claim is not a working gateway: the process can hold the port and never answer.
pub fn check_daemon(probes: &Probes, url: &str) -> DoctorCheck {
    let mut c = DoctorCheck::new("daemon");
    let pid = (probes.running_pid)();
    let healthy = (probes.healthy_at)(url);
    match pid {
        Some(pid) if !healthy => {
            c.detail = format!("pid {pid} is alive but /health does not answer: wedged");
            c.fix = format!("{} restart", binary_name());
        }
        Some(pid) => {
            c.ok = true;
            c.detail = format!("running (pid {pid}, log {})", probes.log_path.display());
        }
        None if healthy => {
            c.detail = "the port answers but no daemon owns it".into();
            c.fix = "started outside this binary; stop that process before running start".into();
        }
        None => {
            c.detail = "not running (no live pid claim)".into();
            c.fix = format!("{} start", binary_name());
        }
    }
    c
}

/// Four port states: free, served by the gateway, held by our own wedged daemon
/// (fix: restart, never kill it), or held by a foreign process.
pub fn check_port(probes: &Probes, url: &str) -> DoctorCheck {
    let mut c = DoctorCheck::new("port");
    let owner = (probes.port_status)(url);
    let pid = (probes.running_pid)();
    let busy = owner.is_some();
    let healthy = busy && (probes.healthy_at)(url);
    let owner_text = owner.unwrap_or_default();
    if !busy {
        c.ok = true;
        c.detail = "free".into();
    } else if healthy {
        c.ok = true;
        c.detail = format!("served by the gateway ({owner_text})");
    } else if let Some(pid) = pid {
        c.detail = format!(
            "held by this gateway's daemon (pid {pid}), but /health does not answer: the gateway is wedged"
        );
        c.fix = format!(
            "{} restart, then {} logs -n 40 if it wedges again",
            binary_name(),
            binary_name()
        );
    } else {
        c.detail = format!("held by another process ({owner_text}), /health does not answer");
        c.fix = port_release_hint(url, probes.is_windows);
    }
    c
}

/// Whether the data directory the daemon will use is writable.
pub fn check_data_dir(dir: &Path) -> DoctorCheck {
    let mut c = DoctorCheck::new("data-dir");
    c.detail = dir.display().to_string();
    if !dir.is_dir() {
        c.detail = format!("{} does not exist", dir.display());
        c.fix = "create it, or set DATA_DIR".into();
        return c;
    }
    let probe = dir.join(".doctor-write-probe");
    match std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&probe)
    {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            c.ok = true;
        }
        Err(_) => {
            c.detail = format!("{} is not writable", dir.display());
            c.fix = "fix the directory permissions, or point DATA_DIR somewhere writable".into();
        }
    }
    c
}

/// Whether the database file exists and opens. A postgres DSN fails here, as it does at startup.
pub fn check_database(database_path: &str) -> DoctorCheck {
    let mut c = DoctorCheck::new("database");
    if is_postgres_dsn(database_path) {
        c.detail = "postgres is not supported in this build; use a SQLite file".into();
        return c;
    }
    c.detail = database_path.to_owned();
    let meta = match std::fs::metadata(database_path) {
        Ok(m) => m,
        Err(_) => {
            c.detail.push_str(" does not exist");
            c.fix = format!(
                "the gateway creates it on first boot; run {} start",
                binary_name()
            );
            return c;
        }
    };
    if meta.is_dir() {
        c.detail.push_str(" is a directory");
        c.fix = "point SQLITE_PATH or DATA_DIR to a database file rather than a directory".into();
        return c;
    }
    if std::fs::File::open(database_path).is_err() {
        c.detail.push_str(" exists but cannot be opened");
        c.fix = "fix the file permissions".into();
        return c;
    }
    c.ok = true;
    c.detail = format!("{database_path} ({} bytes)", meta.len());
    c
}

/// Surfaces a failed-listen marker when the last start died before printing its own error.
pub fn check_log(probes: &Probes) -> DoctorCheck {
    let mut c = DoctorCheck::new("log");
    let path = probes.log_path.display().to_string();
    if !probes.log_path.exists() {
        c.ok = true;
        c.detail = format!("no log yet at {path}");
        return c;
    }
    if (probes.bind_failure_logged)() {
        c.detail = "the last start failed to bind its port".into();
        c.fix = format!(
            "something else owns the port; see the port check, then {} start",
            binary_name()
        );
        return c;
    }
    c.ok = true;
    c.detail = format!("{path} ({} logs -n 40)", binary_name());
    c
}

/// The platform command that frees a port.
pub fn port_release_hint(url: &str, windows: bool) -> String {
    let Some((_, port)) = daemon::split_host_port(url) else {
        return "find the process listening on the port and stop it".into();
    };
    if windows {
        format!("netstat -ano | findstr :{port}  then  taskkill /PID <pid> /F")
    } else {
        format!("lsof -i :{port}  then  kill <pid>")
    }
}
