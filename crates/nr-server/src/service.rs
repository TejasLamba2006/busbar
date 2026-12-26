//! Autostart service install/uninstall/status/control (Go `internal/service`):
//! a systemd user unit, a launchd agent, OpenRC/runit services, a cron `@reboot`
//! entry, and a Windows scheduled task or per-user Run key.
//!
//! Every host fact (OS, home, uid, `PATH`, init dirs, the supervisor commands,
//! crontab, the Windows registry) is read through [`Host`], so tests drive all
//! backends from one runner.

use nr_core::config::is_busbar;
use std::{
    fmt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

pub const BACKEND_OVERRIDE_ENV: &str = "9ROUTER_SERVICE_BACKEND";
pub const UNIT_NAME: &str = "rs-router.service";
pub const LAUNCHD_LABEL: &str = "com.9router.gateway";
pub const WINDOWS_TASK_NAME: &str = "9router-go";
pub const CRON_MARKER: &str = "# 9router-go-autostart";

fn unit_name() -> &'static str {
    if is_busbar() { "busbar.service" } else { UNIT_NAME }
}

fn launchd_label() -> &'static str {
    if is_busbar() { "com.busbar.gateway" } else { LAUNCHD_LABEL }
}

/// The OpenRC, runit, desktop-entry and Windows name.
fn service_name() -> &'static str {
    if is_busbar() { "busbar" } else { WINDOWS_TASK_NAME }
}

fn cron_marker() -> &'static str {
    if is_busbar() { "# busbar-autostart" } else { CRON_MARKER }
}
const CONTROL_TIMEOUT: Duration = Duration::from_secs(10);

/// The init/autostart system an install targets.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Backend {
    None,
    SystemdUser,
    Launchd,
    OpenRc,
    Runit,
    Cron,
    WindowsTask,
    WindowsRun,
}

impl fmt::Display for Backend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Backend::None => "none",
            Backend::SystemdUser => "systemd-user",
            Backend::Launchd => "launchd",
            Backend::OpenRc => "openrc",
            Backend::Runit => "runit",
            Backend::Cron => "cron",
            Backend::WindowsTask => "windows-task",
            Backend::WindowsRun => "windows-run",
        })
    }
}

impl Backend {
    /// Go `forcedBackend`: exact names plus the systemd aliases (the system
    /// scope is retired, so they all mean the user unit).
    pub fn parse(value: &str) -> Option<Backend> {
        match value.trim() {
            "systemd-user" | "systemd" | "system" | "systemd-system" => Some(Backend::SystemdUser),
            "launchd" => Some(Backend::Launchd),
            "openrc" => Some(Backend::OpenRc),
            "runit" => Some(Backend::Runit),
            "cron" => Some(Backend::Cron),
            "windows-task" => Some(Backend::WindowsTask),
            "windows-run" => Some(Backend::WindowsRun),
            _ => None,
        }
    }

    /// The native command that introspects the backend entry (Go `inspectHint`).
    pub fn inspect_hint(self) -> &'static str {
        if is_busbar() {
            return match self {
                Backend::SystemdUser => "systemctl --user status busbar.service",
                Backend::Launchd => "launchctl list com.busbar.gateway",
                Backend::OpenRc => "rc-service busbar status",
                Backend::Runit => "sv status busbar",
                Backend::Cron => "crontab -l | grep busbar",
                Backend::WindowsTask => "schtasks /query /tn busbar",
                Backend::WindowsRun => r"reg query HKCU\Software\Microsoft\Windows\CurrentVersion\Run /v busbar",
                Backend::None => "",
            };
        }
        match self {
            Backend::SystemdUser => "systemctl --user status rs-router.service",
            Backend::Launchd => "launchctl list com.9router.gateway",
            Backend::OpenRc => "rc-service 9router-go status",
            Backend::Runit => "sv status 9router-go",
            Backend::Cron => "crontab -l | grep 9router-go",
            Backend::WindowsTask => "schtasks /query /tn 9router-go",
            Backend::WindowsRun => {
                r"reg query HKCU\Software\Microsoft\Windows\CurrentVersion\Run /v 9router-go"
            }
            Backend::None => "",
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ServiceError {
    #[error("{} autostart is not installed", crate::cmd::binary_name())]
    NotInstalled,
    #[error("service: autostart backend has no supervisor, manage the process directly")]
    NoSupervisor,
    #[error("{0}")]
    Other(String),
}

fn other<T>(message: impl Into<String>) -> Result<T, ServiceError> {
    Err(ServiceError::Other(message.into()))
}

/// An installed (or just-installed) autostart entry.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Info {
    pub backend: Backend,
    pub path: String,
    pub exec: String,
    pub enabled: bool,
    pub active: bool,
    /// The backend could not be interrogated, so `active` carries no information.
    pub active_unknown: bool,
}

impl Info {
    fn new(backend: Backend, path: impl Into<String>) -> Self {
        Info {
            backend,
            path: path.into(),
            exec: String::new(),
            enabled: false,
            active: false,
            active_unknown: false,
        }
    }
}

type RunFn = dyn Fn(&str, &[&str]) -> Result<String, String> + Send + Sync;
type WindowsIsElevatedFn = Box<dyn Fn() -> bool + Send + Sync>;
type WindowsReadFn = Box<dyn Fn(&str) -> Result<Option<String>, String> + Send + Sync>;
type WindowsWriteFn = Box<dyn Fn(&str, &str) -> Result<(), String> + Send + Sync>;
type WindowsDeleteFn = Box<dyn Fn(&str) -> Result<bool, String> + Send + Sync>;
type WindowsApprovedFn = Box<dyn Fn(&str) -> Result<bool, String> + Send + Sync>;
type WindowsClearApprovedFn = Box<dyn Fn(&str) -> Result<(), String> + Send + Sync>;
type EnvFn = Box<dyn Fn(&str) -> Option<String> + Send + Sync>;
type LookPathFn = Box<dyn Fn(&str) -> bool + Send + Sync>;
type IsDirFn = Box<dyn Fn(&Path) -> bool + Send + Sync>;
type ReadCrontabFn = Box<dyn Fn() -> String + Send + Sync>;
type WriteCrontabFn = Box<dyn Fn(&str) -> Result<(), String> + Send + Sync>;
type SymlinkFn = Box<dyn Fn(&Path, &Path) -> std::io::Result<()> + Send + Sync>;
type RemoveFn = Box<dyn Fn(&Path) -> std::io::Result<()> + Send + Sync>;
type WindowsTaskUserFn = Box<dyn Fn() -> String + Send + Sync>;

/// Windows registry seams (Go `windowsRun*`).
pub struct WindowsRun {
    pub is_elevated: WindowsIsElevatedFn,
    pub read: WindowsReadFn,
    pub write: WindowsWriteFn,
    pub delete: WindowsDeleteFn,
    pub approved: WindowsApprovedFn,
    pub clear_approved: WindowsClearApprovedFn,
}

/// Every external fact the backends depend on.
pub struct Host {
    pub goos: String,
    pub home: Option<PathBuf>,
    pub euid: u32,
    pub env: EnvFn,
    pub look_path: LookPathFn,
    pub is_dir: IsDirFn,
    pub run: Arc<RunFn>,
    pub read_crontab: ReadCrontabFn,
    pub write_crontab: WriteCrontabFn,
    pub symlink: SymlinkFn,
    pub remove: RemoveFn,
    pub openrc_service_path: PathBuf,
    pub runit_system_dir: PathBuf,
    pub runit_system_link: PathBuf,
    pub windows_task_user: WindowsTaskUserFn,
    pub windows: WindowsRun,
}

impl Host {
    /// The machine this process runs on.
    pub fn real() -> Host {
        Host {
            goos: std::env::consts::OS.replace("macos", "darwin"),
            home: std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .map(PathBuf::from),
            euid: effective_uid(),
            env: Box::new(|k| std::env::var(k).ok()),
            look_path: Box::new(|name| find_in_path(name).is_some()),
            is_dir: Box::new(|p| p.is_dir()),
            run: Arc::new(run_command),
            read_crontab: Box::new(|| {
                Command::new("crontab")
                    .arg("-l")
                    .output()
                    .ok()
                    .filter(|o| o.status.success())
                    .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                    .unwrap_or_default()
            }),
            write_crontab: Box::new(write_crontab_real),
            symlink: Box::new(symlink_real),
            remove: Box::new(|p| std::fs::remove_file(p).or_else(|_| std::fs::remove_dir(p))),
            openrc_service_path: PathBuf::from(format!("/etc/init.d/{}", service_name())),
            runit_system_dir: PathBuf::from(format!("/etc/sv/{}", service_name())),
            runit_system_link: PathBuf::from(format!("/var/service/{}", service_name())),
            windows_task_user: Box::new(|| {
                ["USERNAME", "USER"]
                    .iter()
                    .filter_map(|k| std::env::var(k).ok())
                    .map(|v| v.trim().to_owned())
                    .find(|v| !v.is_empty())
                    .unwrap_or_default()
            }),
            windows: real_windows_run(),
        }
    }

    pub fn env_trimmed(&self, key: &str) -> String {
        (self.env)(key)
            .map(|v| v.trim().to_owned())
            .unwrap_or_default()
    }

    pub fn run(&self, name: &str, args: &[&str]) -> Result<String, String> {
        (self.run)(name, args)
    }

    pub fn forced_backend(&self) -> Option<Backend> {
        Backend::parse(&self.env_trimmed(BACKEND_OVERRIDE_ENV))
    }

    /// Picks the backend [`Host::install`] will use; the override env var wins everywhere.
    pub fn detect(&self) -> Backend {
        if let Some(forced) = self.forced_backend() {
            return forced;
        }
        match self.goos.as_str() {
            "windows" => {
                if (self.look_path)("schtasks.exe") {
                    Backend::WindowsTask
                } else {
                    Backend::None
                }
            }
            "darwin" => Backend::Launchd,
            "linux" => {
                if self.has_systemd() {
                    Backend::SystemdUser
                } else if (self.look_path)("openrc-run") || (self.look_path)("rc-service") {
                    Backend::OpenRc
                } else if self.has_runit() {
                    Backend::Runit
                } else if (self.look_path)("crontab") {
                    Backend::Cron
                } else {
                    Backend::None
                }
            }
            _ if (self.look_path)("crontab") => Backend::Cron,
            _ => Backend::None,
        }
    }

    /// The `/run/systemd/system` directory is the authority: a stray `systemctl`
    /// shim elsewhere must not select this backend.
    pub fn has_systemd(&self) -> bool {
        (self.look_path)("systemctl") && (self.is_dir)(Path::new("/run/systemd/system"))
    }

    pub fn has_runit(&self) -> bool {
        (self.look_path)("sv") || (self.is_dir)(Path::new("/run/runit"))
    }

    /// Writes the autostart entry for this machine's init system and enables it.
    pub fn install(&self, exe: &Path, extra_args: &[String]) -> Result<Info, ServiceError> {
        let exe = exe.to_string_lossy().into_owned();
        match self.detect() {
            Backend::SystemdUser => self.install_systemd(&exe, extra_args),
            Backend::Launchd => self.install_launchd(&exe, extra_args),
            Backend::OpenRc => self.install_openrc(&exe, extra_args),
            Backend::Runit => self.install_runit(&exe, extra_args),
            Backend::Cron => self.install_cron(&exe, extra_args),
            Backend::WindowsTask => {
                if self.forced_backend() == Some(Backend::WindowsTask) {
                    self.install_windows_task(&exe, extra_args)
                } else {
                    self.install_windows_auto(&exe, extra_args)
                }
            }
            Backend::WindowsRun => self.install_windows_run(&exe, extra_args),
            Backend::None => other(format!(
                "service.Install: no supported autostart backend found on {}",
                self.goos
            )),
        }
    }

    /// Removes every autostart entry this module could have created.
    pub fn uninstall(&self) -> Result<Vec<Info>, ServiceError> {
        let removed: Vec<Info> = [
            self.uninstall_systemd(),
            self.uninstall_launchd(),
            self.uninstall_openrc(),
            self.uninstall_runit(),
            self.uninstall_cron(),
            self.uninstall_windows_task(),
            self.uninstall_windows_run(),
        ]
        .into_iter()
        .flatten()
        .collect();
        if removed.is_empty() {
            return Err(ServiceError::NotInstalled);
        }
        Ok(removed)
    }

    /// The autostart entry in effect, if any.
    pub fn status(&self) -> Option<Info> {
        self.status_systemd()
            .or_else(|| self.status_launchd())
            .or_else(|| self.status_openrc())
            .or_else(|| self.status_runit())
            .or_else(|| self.status_cron())
            .or_else(|| self.status_windows_task())
            .or_else(|| self.status_windows_run())
    }

    pub fn start(&self) -> Result<Info, ServiceError> {
        self.control("start")
    }

    pub fn stop(&self) -> Result<Info, ServiceError> {
        self.control("stop")
    }

    pub fn restart(&self) -> Result<Info, ServiceError> {
        self.control("restart")
    }

    pub fn control(&self, op: &str) -> Result<Info, ServiceError> {
        let info = self.status().ok_or(ServiceError::NotInstalled)?;
        match info.backend {
            Backend::SystemdUser => self.control_systemd(op)?,
            Backend::Launchd => self.control_launchd(op)?,
            Backend::OpenRc => self
                .run("rc-service", &[service_name(), op])
                .map(drop)
                .map_err(ServiceError::Other)?,
            Backend::Runit => {
                let target = self.runit_target();
                self.run("sv", &[op, &target])
                    .map(drop)
                    .map_err(ServiceError::Other)?;
            }
            Backend::WindowsTask => self.control_windows_task(op)?,
            Backend::Cron | Backend::WindowsRun => return Err(ServiceError::NoSupervisor),
            Backend::None => return Err(ServiceError::NotInstalled),
        }
        Ok(self.status().unwrap_or(info))
    }

    // ---- systemd -------------------------------------------------------

    pub fn user_unit_path(&self) -> Option<PathBuf> {
        Some(
            self.home
                .as_ref()?
                .join(".config/systemd/user")
                .join(unit_name()),
        )
    }

    /// Every systemctl call goes through here so `--user` can never be dropped.
    pub fn systemctl(&self, op_args: &[&str]) -> Result<String, String> {
        let mut full = vec!["--user"];
        full.extend_from_slice(op_args);
        self.run("systemctl", &full)
    }

    pub fn render_systemd_unit(&self, exe: &str, args: &[String]) -> String {
        let mut unit = format!(
            "[Unit]\nDescription={} AI API gateway\nAfter=network-online.target\nWants=network-online.target\n\n[Service]\nType=simple\nEnvironment=HOST=127.0.0.1\n",
            crate::cmd::binary_name()
        );
        unit.push_str(&format!("ExecStart={}\n", command_line(exe, args)));
        if let Some(dir) = Path::new(exe)
            .parent()
            .filter(|d| !d.as_os_str().is_empty())
        {
            unit.push_str(&format!(
                "WorkingDirectory={}\n",
                escape_systemd_path(&dir.to_string_lossy().replace('\\', "/"))
            ));
        }
        let data_dir = self.env_trimmed("DATA_DIR");
        if !data_dir.is_empty() {
            unit.push_str(&format!(
                "Environment={}\n",
                quote_arg(&format!("DATA_DIR={data_dir}"))
            ));
        }
        unit.push_str("Restart=always\nRestartSec=3\n\n[Install]\nWantedBy=default.target\n");
        unit
    }

    pub fn install_systemd(&self, exe: &str, args: &[String]) -> Result<Info, ServiceError> {
        let Some(path) = self.user_unit_path() else {
            return other("service.Install: cannot resolve home directory for user unit");
        };
        write_entry(
            &path,
            self.render_systemd_unit(exe, args).as_bytes(),
            0o644,
            "unit",
        )?;
        let mut info = Info::new(Backend::SystemdUser, path.to_string_lossy());
        info.exec = command_line(exe, args);
        self.systemctl(&["daemon-reload"])
            .map_err(ServiceError::Other)?;
        self.systemctl(&["enable", unit_name()])
            .map_err(ServiceError::Other)?;
        info.enabled = true;
        // Starting now is best-effort: the port may be held by `start`, and the unit
        // still comes up on the next boot.
        info.active = if self.systemctl(&["start", unit_name()]).is_ok() {
            self.wait_systemd(true, Duration::from_secs(3))
        } else {
            self.systemctl_active()
        };
        self.try_enable_linger();
        Ok(info)
    }

    pub fn systemctl_active(&self) -> bool {
        self.systemctl(&["is-active", "--quiet", unit_name()]).is_ok()
    }

    pub fn systemctl_enabled(&self) -> bool {
        self.systemctl(&["is-enabled", "--quiet", unit_name()])
            .is_ok()
    }

    /// Polls until the unit is (in)active or the budget runs out.
    pub fn wait_systemd(&self, want_active: bool, budget: Duration) -> bool {
        let deadline = Instant::now() + budget;
        loop {
            if self.systemctl_active() == want_active {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            thread::sleep(Duration::from_millis(200));
        }
    }

    pub fn try_enable_linger(&self) {
        for key in ["SUDO_USER", "USER"] {
            let user = self.env_trimmed(key);
            if !user.is_empty() {
                let _ = self.run("loginctl", &["enable-linger", &user]);
                return;
            }
        }
    }

    pub fn uninstall_systemd(&self) -> Option<Info> {
        let path = self.user_unit_path().filter(|p| p.exists())?;
        let _ = self.systemctl(&["disable", "--now", unit_name()]);
        // A failed removal must not report success: status still shows the entry.
        (self.remove)(&path).ok()?;
        let _ = self.systemctl(&["daemon-reload"]);
        let _ = self.systemctl(&["stop", unit_name()]);
        let _ = self.systemctl(&["reset-failed", unit_name()]);
        Some(Info::new(Backend::SystemdUser, path.to_string_lossy()))
    }

    pub fn status_systemd(&self) -> Option<Info> {
        let path = self.user_unit_path().filter(|p| p.exists())?;
        let mut info = Info::new(Backend::SystemdUser, path.to_string_lossy());
        info.enabled = self.systemctl_enabled();
        info.active = self.systemctl_active();
        Some(info)
    }

    pub fn control_systemd(&self, op: &str) -> Result<(), ServiceError> {
        self.systemctl(&[op, unit_name()])
            .map_err(ServiceError::Other)?;
        match op {
            "start" | "restart" => {
                if !self.wait_systemd(true, CONTROL_TIMEOUT) {
                    return other(format!(
                        "service: {unit} did not become active after {op} (logs: journalctl --user -u {unit})",
                        unit = unit_name()
                    ));
                }
            }
            "stop" => {
                if !self.wait_systemd(false, CONTROL_TIMEOUT) {
                    return other(format!("service: {unit} did not stop after {op}", unit = unit_name()));
                }
            }
            _ => return other(format!("service: unknown operation {op:?}")),
        }
        Ok(())
    }

    // ---- launchd -------------------------------------------------------

    pub fn launchd_plist_path(&self) -> Option<PathBuf> {
        Some(
            self.home
                .as_ref()?
                .join("Library/LaunchAgents")
                .join(format!("{}.plist", launchd_label())),
        )
    }

    pub fn install_launchd(&self, exe: &str, args: &[String]) -> Result<Info, ServiceError> {
        let Some(path) = self.launchd_plist_path() else {
            return other("service.Install: cannot resolve home directory for launchd agent");
        };
        write_entry(
            &path,
            render_launchd_plist(exe, args).as_bytes(),
            0o644,
            "LaunchAgents",
        )?;
        let p = path.to_string_lossy().into_owned();
        // Unload-then-load keeps reinstalls idempotent across flag changes.
        let _ = self.run("launchctl", &["unload", "-w", &p]);
        self.run("launchctl", &["load", "-w", &p])
            .map_err(ServiceError::Other)?;
        let mut info = Info::new(Backend::Launchd, p);
        info.exec = command_line(exe, args);
        info.enabled = true;
        info.active = true;
        Ok(info)
    }

    pub fn uninstall_launchd(&self) -> Option<Info> {
        let path = self.launchd_plist_path().filter(|p| p.exists())?;
        let p = path.to_string_lossy().into_owned();
        let _ = self.run("launchctl", &["unload", "-w", &p]);
        (self.remove)(&path).ok()?;
        Some(Info::new(Backend::Launchd, p))
    }

    pub fn status_launchd(&self) -> Option<Info> {
        let path = self.launchd_plist_path().filter(|p| p.exists())?;
        let out = self
            .run("launchctl", &["list", launchd_label()])
            .unwrap_or_default();
        let mut info = Info::new(Backend::Launchd, path.to_string_lossy());
        info.enabled = true;
        info.active = out.contains(launchd_label());
        Some(info)
    }

    pub fn control_launchd(&self, op: &str) -> Result<(), ServiceError> {
        let Some(path) = self.launchd_plist_path() else {
            return other("service: cannot resolve home directory for launchd agent");
        };
        let p = path.to_string_lossy().into_owned();
        match op {
            "start" => match self.run("launchctl", &["load", "-w", &p]) {
                Ok(_) => Ok(()),
                Err(out) => {
                    if !out.contains("already loaded") && !out.contains("already bootstrapped") {
                        return other(out);
                    }
                    self.run("launchctl", &["start", launchd_label()])
                        .map(drop)
                        .map_err(ServiceError::Other)
                }
            },
            // Unload without -w stops the job now but keeps it enabled for next login.
            "stop" => self
                .run("launchctl", &["unload", &p])
                .map(drop)
                .map_err(ServiceError::Other),
            "restart" => {
                let _ = self.run("launchctl", &["unload", &p]);
                self.run("launchctl", &["load", "-w", &p])
                    .map(drop)
                    .map_err(ServiceError::Other)
            }
            _ => other(format!("service: unknown operation {op:?}")),
        }
    }

    // ---- OpenRC / runit ------------------------------------------------

    pub fn install_openrc(&self, exe: &str, args: &[String]) -> Result<Info, ServiceError> {
        if self.euid != 0 {
            // OpenRC is a system service with no per-user scope: refuse rather than
            // silently installing a different backend.
            return other(
                "service.Install: openrc is a system service and needs root — re-run with sudo, or use a user-level backend with --backend cron",
            );
        }
        let path = &self.openrc_service_path;
        std::fs::write(path, render_openrc_script(exe, args)).map_err(|e| {
            ServiceError::Other(format!("service.Install: write {}: {e}", path.display()))
        })?;
        set_mode(path, 0o755);
        let mut info = Info::new(Backend::OpenRc, path.to_string_lossy());
        info.exec = command_line(exe, args);
        self.run("rc-update", &["add", service_name(), "default"])
            .map_err(ServiceError::Other)?;
        info.enabled = true;
        info.active = self.run("rc-service", &[service_name(), "start"]).is_ok();
        Ok(info)
    }

    pub fn uninstall_openrc(&self) -> Option<Info> {
        let path = &self.openrc_service_path;
        if !path.exists() {
            return None;
        }
        let _ = self.run("rc-service", &[service_name(), "stop"]);
        let _ = self.run("rc-update", &["del", service_name(), "default"]);
        std::fs::remove_file(path).ok()?;
        Some(Info::new(Backend::OpenRc, path.to_string_lossy()))
    }

    pub fn status_openrc(&self) -> Option<Info> {
        let path = &self.openrc_service_path;
        if !path.exists() {
            return None;
        }
        let out = self
            .run("rc-service", &[service_name(), "status"])
            .unwrap_or_default();
        let mut info = Info::new(Backend::OpenRc, path.to_string_lossy());
        info.enabled = true;
        info.active = out.contains("started");
        Some(info)
    }

    /// System tree when root, `~/service/9router-go` otherwise.
    pub fn runit_service_dir(&self) -> Option<PathBuf> {
        if self.euid == 0 {
            return Some(self.runit_system_dir.clone());
        }
        Some(self.home.as_ref()?.join("service").join(service_name()))
    }

    /// The argument `sv` takes: the service name under the system supervisor, the
    /// directory under a user's own runsvdir.
    pub fn runit_target(&self) -> String {
        if self.euid == 0 {
            service_name().into()
        } else {
            self.runit_service_dir()
                .map(|d| d.to_string_lossy().into_owned())
                .unwrap_or_default()
        }
    }

    pub fn install_runit(&self, exe: &str, args: &[String]) -> Result<Info, ServiceError> {
        let Some(dir) = self.runit_service_dir() else {
            return other("service.Install: cannot resolve home directory for runit service");
        };
        let run_path = dir.join("run");
        write_entry(
            &run_path,
            render_runit_run(exe, args).as_bytes(),
            0o755,
            "service dir",
        )?;
        let mut info = Info::new(Backend::Runit, run_path.to_string_lossy());
        info.exec = command_line(exe, args);
        info.enabled = true;
        if self.euid == 0 {
            let _ = (self.symlink)(&dir, &self.runit_system_link);
            info.active = self.run("sv", &["start", service_name()]).is_ok();
        } else {
            info.active = self.run("sv", &["start", &dir.to_string_lossy()]).is_ok();
        }
        Ok(info)
    }

    pub fn uninstall_runit(&self) -> Option<Info> {
        let dir = self.runit_service_dir()?;
        let run_path = dir.join("run");
        if !run_path.exists() {
            return None;
        }
        if self.euid == 0 {
            let _ = self.run("sv", &["stop", service_name()]);
            let _ = (self.remove)(&self.runit_system_link);
        } else {
            let _ = self.run("sv", &["stop", &dir.to_string_lossy()]);
        }
        (self.remove)(&run_path).ok()?;
        let _ = (self.remove)(&dir);
        Some(Info::new(Backend::Runit, run_path.to_string_lossy()))
    }

    pub fn status_runit(&self) -> Option<Info> {
        let dir = self.runit_service_dir()?;
        let run_path = dir.join("run");
        if !run_path.exists() {
            return None;
        }
        let out = self
            .run("sv", &["status", &dir.to_string_lossy()])
            .unwrap_or_default();
        let mut info = Info::new(Backend::Runit, run_path.to_string_lossy());
        info.enabled = true;
        info.active = out.contains("run:");
        Some(info)
    }

    // ---- cron ----------------------------------------------------------

    pub fn autostart_desktop_path(&self) -> Option<PathBuf> {
        Some(
            self.home
                .as_ref()?
                .join(format!(".config/autostart/{}.desktop", service_name())),
        )
    }

    pub fn install_cron(&self, exe: &str, args: &[String]) -> Result<Info, ServiceError> {
        let line = render_cron_line(exe, args);
        let existing = (self.read_crontab)();
        let (merged, already) = merge_cron_entry(&existing, &line);
        if !already {
            (self.write_crontab)(&merged).map_err(ServiceError::Other)?;
        }
        if let Some(path) = self.autostart_desktop_path() {
            // Best effort: a companion entry for graphical logins.
            let _ = write_entry(
                &path,
                render_autostart_desktop(exe, args).as_bytes(),
                0o644,
                "autostart",
            );
        }
        let mut info = Info::new(Backend::Cron, "crontab (@reboot)");
        info.exec = command_line(exe, args);
        info.enabled = true;
        Ok(info)
    }

    pub fn uninstall_cron(&self) -> Option<Info> {
        let removed_crontab = self.remove_cron_entry();
        let desktop_removed = self.remove_owned_desktop_entry();
        (removed_crontab || desktop_removed).then(|| Info::new(Backend::Cron, "crontab (@reboot)"))
    }

    pub fn remove_cron_entry(&self) -> bool {
        let existing = (self.read_crontab)();
        if existing.is_empty() {
            return false;
        }
        let (content, removed) = strip_cron_entries(&existing);
        removed && (self.write_crontab)(&content).is_ok()
    }

    /// Deletes the autostart `.desktop` file only when this module wrote it.
    pub fn remove_owned_desktop_entry(&self) -> bool {
        let Some(path) = self.autostart_desktop_path().filter(|p| p.exists()) else {
            return false;
        };
        match std::fs::read_to_string(&path) {
            Ok(data) if data.contains(cron_marker()) => (self.remove)(&path).is_ok(),
            _ => false,
        }
    }

    pub fn status_cron(&self) -> Option<Info> {
        let present = (self.read_crontab)()
            .lines()
            .any(|l| l.contains(cron_marker()));
        if present {
            let mut info = Info::new(Backend::Cron, "crontab (@reboot)");
            info.enabled = true;
            return Some(info);
        }
        let path = self.autostart_desktop_path().filter(|p| p.exists())?;
        let mut info = Info::new(Backend::Cron, path.to_string_lossy());
        info.enabled = true;
        Some(info)
    }

    // ---- Windows -------------------------------------------------------

    pub fn install_windows_auto(&self, exe: &str, args: &[String]) -> Result<Info, ServiceError> {
        if !(self.windows.is_elevated)() {
            return self.install_windows_run(exe, args);
        }
        match self.install_windows_task(exe, args) {
            Ok(info) => Ok(info),
            Err(ServiceError::Other(message)) if message.contains("exit status") => {
                match self.install_windows_run(exe, args) {
                    Ok(info) => Ok(info),
                    Err(run_err) => other(format!(
                        "{message} (fallback {} failed: {run_err})",
                        Backend::WindowsRun
                    )),
                }
            }
            Err(e) => Err(e),
        }
    }

    pub fn install_windows_task(&self, exe: &str, args: &[String]) -> Result<Info, ServiceError> {
        if self.goos != "windows" {
            return other("service.Install: windows-task backend only runs on windows");
        }
        // `serve` explicitly so an interactive-logon console session starts the
        // gateway instead of blocking on the CLI menu.
        let task_cmd = windows_command_line(exe, &append_subcommand(args, "serve"));
        let mut create: Vec<String> = [
            "/create",
            "/tn",
            service_name(),
            "/tr",
            &task_cmd,
            "/sc",
            "onlogon",
            "/it",
        ]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
        let user = (self.windows_task_user)();
        if !user.is_empty() {
            create.push("/ru".into());
            create.push(user);
        }
        create.push("/f".into());
        let create_refs: Vec<&str> = create.iter().map(String::as_str).collect();
        let mut info = Info::new(Backend::WindowsTask, "");
        info.exec = task_cmd;
        self.run("schtasks.exe", &create_refs)
            .map_err(ServiceError::Other)?;
        info.path = service_name().into();
        info.enabled = true;
        info.active = self
            .run("schtasks.exe", &["/run", "/tn", service_name()])
            .is_ok();
        Ok(info)
    }

    pub fn windows_task_exists(&self) -> bool {
        self.goos == "windows"
            && self
                .run("schtasks.exe", &["/query", "/tn", service_name()])
                .is_ok_and(|out| out.contains(service_name()))
    }

    pub fn uninstall_windows_task(&self) -> Option<Info> {
        if !self.windows_task_exists() {
            return None;
        }
        let _ = self.run("schtasks.exe", &["/end", "/tn", service_name()]);
        let _ = self.run("schtasks.exe", &["/delete", "/tn", service_name(), "/f"]);
        Some(Info::new(Backend::WindowsTask, service_name()))
    }

    pub fn status_windows_task(&self) -> Option<Info> {
        if !self.windows_task_exists() {
            return None;
        }
        let (active, known) = self.windows_task_running(service_name());
        let mut info = Info::new(Backend::WindowsTask, service_name());
        info.enabled = true;
        info.active = active;
        info.active_unknown = !known;
        Some(info)
    }

    /// Asks PowerShell for the TaskState as a number: schtasks output is localised,
    /// the CIM enum ordinal (Running = 4) is not.
    pub fn windows_task_running(&self, name: &str) -> (bool, bool) {
        let quoted = name.replace('\'', "''");
        let script = format!(
            "$s = (Get-ScheduledTask -TaskName '{quoted}' -ErrorAction SilentlyContinue).State; if ($null -eq $s) {{ '' }} else {{ [int]$s }}"
        );
        match self.run(
            "powershell.exe",
            &["-NoProfile", "-NonInteractive", "-Command", &script],
        ) {
            Err(_) => (false, false),
            Ok(out) => {
                let state = out.trim();
                if state.is_empty() {
                    (false, false)
                } else {
                    (state == "4", true)
                }
            }
        }
    }

    pub fn control_windows_task(&self, op: &str) -> Result<(), ServiceError> {
        let run = |sub: &str| {
            self.run("schtasks.exe", &[sub, "/tn", service_name()])
                .map(drop)
                .map_err(ServiceError::Other)
        };
        match op {
            "start" => run("/run"),
            "stop" => run("/end"),
            "restart" => {
                let _ = run("/end");
                run("/run")
            }
            _ => other(format!("service: unknown operation {op:?}")),
        }
    }

    pub fn windows_run_display_path() -> String {
        format!(r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run\{}", service_name())
    }

    pub fn install_windows_run(&self, exe: &str, args: &[String]) -> Result<Info, ServiceError> {
        if self.goos != "windows" {
            return other("service.Install: windows-run backend only runs on windows");
        }
        let cmd = windows_command_line(exe, &append_subcommand(args, "start"));
        let path = Self::windows_run_display_path();
        let mut info = Info::new(Backend::WindowsRun, path.clone());
        info.exec = cmd.clone();
        (self.windows.write)(service_name(), &cmd)
            .map_err(|e| ServiceError::Other(format!("service: write {path}: {e}")))?;
        (self.windows.clear_approved)(service_name()).map_err(|e| {
            ServiceError::Other(format!("service: clear StartupApproved for {path}: {e}"))
        })?;
        info.enabled = true;
        Ok(info)
    }

    pub fn uninstall_windows_run(&self) -> Option<Info> {
        if self.goos != "windows" {
            return None;
        }
        if !(self.windows.delete)(service_name()).ok()? {
            return None;
        }
        let _ = (self.windows.clear_approved)(service_name());
        Some(Info::new(
            Backend::WindowsRun,
            Self::windows_run_display_path(),
        ))
    }

    pub fn status_windows_run(&self) -> Option<Info> {
        if self.goos != "windows" {
            return None;
        }
        let cmd = (self.windows.read)(service_name()).ok()??;
        if cmd.trim().is_empty() {
            return None;
        }
        let mut info = Info::new(Backend::WindowsRun, Self::windows_run_display_path());
        info.exec = cmd;
        // Fail open when the StartupApproved read errors.
        info.enabled = (self.windows.approved)(service_name()).unwrap_or(true);
        Some(info)
    }
}

// ---- rendering -----------------------------------------------------------

/// Quotes one argv element for the POSIX-ish targets (Go `quoteArg`).
pub fn quote_arg(arg: &str) -> String {
    if arg.is_empty() {
        return "''".into();
    }
    if !arg.contains([' ', '\t', '\n', '"', '\'', '\\']) {
        return arg.into();
    }
    let mut out = String::from("\"");
    for c in arg.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                out.push_str(&format!("\\x{:02x}", c as u32))
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

pub fn command_line(exe: &str, args: &[String]) -> String {
    std::iter::once(quote_arg(exe))
        .chain(args.iter().map(|a| quote_arg(a)))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Global flags go before the subcommand so the CLI parser accepts them.
pub fn append_subcommand(args: &[String], sub: &str) -> Vec<String> {
    args.iter()
        .cloned()
        .chain(std::iter::once(sub.to_owned()))
        .collect()
}

/// cmd.exe quoting for `schtasks /tr` (backslashes stay literal).
fn windows_quote_arg(arg: &str) -> String {
    if arg.is_empty() {
        return "\"\"".into();
    }
    if !arg.contains([' ', '\t']) {
        return arg.into();
    }
    format!("\"{arg}\"")
}

pub fn windows_command_line(exe: &str, args: &[String]) -> String {
    std::iter::once(windows_quote_arg(exe))
        .chain(args.iter().map(|a| windows_quote_arg(a)))
        .collect::<Vec<_>>()
        .join(" ")
}

/// systemd reads `WorkingDirectory=` raw: only specifier expansion applies.
pub fn escape_systemd_path(value: &str) -> String {
    value.replace('%', "%%")
}

fn escape_xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

pub fn render_launchd_plist(exe: &str, args: &[String]) -> String {
    let mut out = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    out.push_str("<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n");
    out.push_str("<plist version=\"1.0\">\n<dict>\n");
    out.push_str(&format!(
        "\t<key>Label</key>\n\t<string>{}</string>\n",
        launchd_label()
    ));
    out.push_str("\t<key>ProgramArguments</key>\n\t<array>\n");
    for arg in std::iter::once(exe).chain(args.iter().map(String::as_str)) {
        out.push_str(&format!("\t\t<string>{}</string>\n", escape_xml(arg)));
    }
    out.push_str("\t</array>\n\t<key>RunAtLoad</key>\n\t<true/>\n\t<key>KeepAlive</key>\n\t<true/>\n</dict>\n</plist>\n");
    out
}

pub fn render_openrc_script(exe: &str, args: &[String]) -> String {
    let quoted: Vec<String> = args.iter().map(|a| quote_arg(a)).collect();
    format!(
        "#!/sbin/openrc-run\n# {name} gateway — managed by `{name} service install/uninstall`.\ndescription=\"{name} AI API gateway\"\ncommand={}\ncommand_args=\"{}\"\ncommand_background=\"yes\"\npidfile=\"/run/{name}.pid\"\ndepend() {{\n\tneed net\n\tafter firewall\n}}\n",
        quote_arg(exe),
        quoted.join(" "),
        name = crate::cmd::binary_name()
    )
}

pub fn render_runit_run(exe: &str, args: &[String]) -> String {
    format!(
        "#!/bin/sh\n# {name} gateway — managed by `{name} service install/uninstall`.\nexec {}\n",
        command_line(exe, args),
        name = crate::cmd::binary_name()
    )
}

/// The `@reboot` line: cron has no supervisor, so it launches the `start` daemon.
pub fn render_cron_line(exe: &str, args: &[String]) -> String {
    format!(
        "@reboot {} {}",
        command_line(exe, &append_subcommand(args, "start")),
        cron_marker()
    )
}

pub fn render_autostart_desktop(exe: &str, args: &[String]) -> String {
    format!(
        "[Desktop Entry]\nType=Application\nName={name} gateway\nComment={name} AI API gateway\nExec={}\nTerminal=false\nX-GNOME-Autostart-enabled=true\n{}\n",
        command_line(exe, &append_subcommand(args, "start")),
        cron_marker(),
        name = crate::cmd::binary_name()
    )
}

/// Appends `line` unless the exact line is already present; reports whether it was.
pub fn merge_cron_entry(existing: &str, line: &str) -> (String, bool) {
    if existing.split('\n').any(|l| l.trim() == line.trim()) {
        return (existing.to_owned(), true);
    }
    let mut content = existing.trim_end_matches('\n').to_owned();
    if !content.is_empty() {
        content.push('\n');
    }
    content.push_str(line);
    content.push('\n');
    (content, false)
}

/// Removes every line this module owns, keeping the user's entries byte for byte.
pub fn strip_cron_entries(existing: &str) -> (String, bool) {
    let kept: Vec<&str> = existing
        .split('\n')
        .filter(|l| !l.contains(cron_marker()))
        .collect();
    if kept.len() == existing.split('\n').count() {
        return (existing.to_owned(), false);
    }
    let mut content = kept.join("\n").trim_end_matches('\n').to_owned();
    if !content.is_empty() {
        content.push('\n');
    }
    (content, true)
}

// ---- real host plumbing --------------------------------------------------

fn write_entry(path: &Path, content: &[u8], mode: u32, what: &str) -> Result<(), ServiceError> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| ServiceError::Other(format!("service.Install: create {what} dir: {e}")))?;
    }
    std::fs::write(path, content).map_err(|e| {
        ServiceError::Other(format!("service.Install: write {}: {e}", path.display()))
    })?;
    set_mode(path, mode);
    Ok(())
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
}

#[cfg(not(unix))]
fn set_mode(_: &Path, _: u32) {}

fn find_in_path(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|d| d.join(name))
        .find(|p| p.is_file())
}

#[cfg(unix)]
fn effective_uid() -> u32 {
    use std::os::unix::fs::MetadataExt;
    if let Ok(meta) = std::fs::metadata("/proc/self") {
        return meta.uid();
    }
    Command::new("id")
        .arg("-u")
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(1000)
}

#[cfg(not(unix))]
fn effective_uid() -> u32 {
    1000
}

/// Runs a helper, returning combined output; the error carries the output too.
fn run_command(name: &str, args: &[&str]) -> Result<String, String> {
    let output = Command::new(name)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("service: {name} {}: {e}", args.join(" ")))?;
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    if output.status.success() {
        Ok(text)
    } else {
        Err(format!(
            "service: {name} {}: {}: {}",
            args.join(" "),
            output
                .status
                .code()
                .map_or_else(|| "signal".into(), |c| format!("exit status {c}")),
            text.trim()
        ))
    }
}

fn write_crontab_real(content: &str) -> Result<(), String> {
    use std::io::Write;
    let mut child = Command::new("crontab")
        .arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("service.Install: write crontab: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(content.as_bytes())
            .map_err(|e| format!("service.Install: write crontab: {e}"))?;
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("service.Install: write crontab: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!(
            "service.Install: write crontab: exit status {}: {}",
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

#[cfg(unix)]
fn symlink_real(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(not(unix))]
fn symlink_real(_: &Path, _: &Path) -> std::io::Result<()> {
    Err(std::io::Error::from(std::io::ErrorKind::Unsupported))
}

#[cfg(windows)]
fn windows_run_read_at(path: &str, name: &str) -> Result<Option<String>, String> {
    let out = run_command("reg", &["query", path, "/v", name]);
    match out {
        Err(_) => Ok(None),
        Ok(out) => Ok(out.lines().find_map(|line| {
            let line = line.trim();
            line.strip_prefix(name)
                .and_then(|rest| rest.trim_start().strip_prefix("REG_SZ"))
                .map(|value| value.trim().to_owned())
        })),
    }
}

#[cfg(windows)]
fn windows_run_write_at(path: &str, name: &str, value: &str) -> Result<(), String> {
    run_command(
        "reg",
        &["add", path, "/v", name, "/t", "REG_SZ", "/d", value, "/f"],
    )
    .map(drop)
}

#[cfg(windows)]
fn windows_run_delete_at(path: &str, name: &str) -> Result<bool, String> {
    Ok(run_command("reg", &["delete", path, "/v", name, "/f"]).is_ok())
}

#[cfg(windows)]
fn windows_run_approved_at(path: &str, name: &str) -> Result<bool, String> {
    let out = match run_command("reg", &["query", path, "/v", name]) {
        Err(_) => return Ok(true),
        Ok(out) => out,
    };
    // The first byte's low bit set means the user disabled the entry.
    let disabled = out
        .lines()
        .find_map(|line| {
            line.trim()
                .strip_prefix(name)
                .and_then(|rest| rest.trim_start().strip_prefix("REG_BINARY"))
        })
        .and_then(|hex| {
            hex.trim()
                .get(..2)
                .and_then(|byte| u8::from_str_radix(byte, 16).ok())
        })
        .is_some_and(|byte| byte & 1 != 0);
    Ok(!disabled)
}

#[cfg(windows)]
fn windows_run_clear_approved_at(path: &str, name: &str) -> Result<(), String> {
    let _ = run_command("reg", &["delete", path, "/v", name, "/f"]);
    Ok(())
}

#[cfg(windows)]
fn real_windows_run() -> WindowsRun {
    const RUN: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
    const APPROVED: &str =
        r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
    WindowsRun {
        is_elevated: Box::new(|| run_command("net", &["session"]).is_ok()),
        read: Box::new(|name| windows_run_read_at(RUN, name)),
        write: Box::new(|name, value| windows_run_write_at(RUN, name, value)),
        delete: Box::new(|name| windows_run_delete_at(RUN, name)),
        approved: Box::new(|name| windows_run_approved_at(APPROVED, name)),
        clear_approved: Box::new(|name| windows_run_clear_approved_at(APPROVED, name)),
    }
}

#[cfg(not(windows))]
fn real_windows_run() -> WindowsRun {
    WindowsRun {
        is_elevated: Box::new(|| false),
        read: Box::new(|_| Ok(None)),
        write: Box::new(|_, _| Err("windows-run backend only runs on windows".into())),
        delete: Box::new(|_| Ok(false)),
        approved: Box::new(|_| Ok(true)),
        clear_approved: Box::new(|_| Ok(())),
    }
}

#[cfg(all(test, windows))]
mod windows_run_registry_tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_registry_path(suffix: &str) -> String {
        format!(
            r"HKCU\Software\rs-router-{suffix}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("clock after Unix epoch")
                .as_nanos()
        )
    }

    fn delete_key(path: &str) {
        let _ = Command::new("reg")
            .args(["delete", path, "/f"])
            .output();
    }

    fn set_binary_value(path: &str, name: &str, value: &str) {
        let output = Command::new("reg")
            .args(["add", path, "/v", name, "/t", "REG_BINARY", "/d", value, "/f"])
            .output()
            .expect("run reg add");
        assert!(output.status.success(), "reg add: {}", String::from_utf8_lossy(&output.stderr));
    }

    struct Cleanup(Box<dyn FnOnce()>);

    impl Drop for Cleanup {
        fn drop(&mut self) {
            (self.0)();
        }
    }

    // go: internal/service/windows_run_windows_test.go::TestDefaultWindowsRunRegistryRoundTrip
    #[test]
    fn go_default_windows_run_registry_round_trip() {
        let path = unique_registry_path("run");
        let name = WINDOWS_TASK_NAME;
        let cleanup_path = path.clone();
        let _cleanup = Cleanup(Box::new(move || delete_key(&cleanup_path)));

        assert_eq!(windows_run_read_at(&path, name).expect("initial read"), None);

        let want_cmd = r#""C:\Program Files\9router-go\9router-go.exe" start"#;
        windows_run_write_at(&path, name, want_cmd).expect("write Run value");
        assert_eq!(windows_run_read_at(&path, name).expect("read after write").as_deref(), Some(want_cmd));

        assert!(windows_run_delete_at(&path, name).expect("first delete"));
        assert!(!windows_run_delete_at(&path, name).expect("second delete"));
        let _ = (real_windows_run().is_elevated)();
    }

    // go: internal/service/windows_run_windows_test.go::TestDefaultWindowsRunStartupApprovedRoundTrip
    #[test]
    fn go_default_windows_run_startup_approved_round_trip() {
        let path = unique_registry_path("approved");
        let name = WINDOWS_TASK_NAME;
        let cleanup_path = path.clone();
        let _cleanup = Cleanup(Box::new(move || delete_key(&cleanup_path)));

        assert!(windows_run_approved_at(&path, name).expect("absent StartupApproved"));

        set_binary_value(&path, name, "02000000");
        assert!(windows_run_approved_at(&path, name).expect("enabled StartupApproved"));

        set_binary_value(&path, name, "03000000");
        assert!(!windows_run_approved_at(&path, name).expect("disabled StartupApproved"));

        windows_run_clear_approved_at(&path, name).expect("clear StartupApproved");
        assert!(windows_run_approved_at(&path, name).expect("StartupApproved after clear"));
    }
}
