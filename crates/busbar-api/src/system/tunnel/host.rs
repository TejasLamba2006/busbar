//! The machine the tunnel runs on, behind one seam.
//!
//! Go keeps these as package-level function variables so tests never download a real binary,
//! spawn a real process, or shell out to the developer's tailscale.

use std::path::{Path, PathBuf};

use async_trait::async_trait;

use super::process::{SpawnEnv, SpawnOptions, SpawnResult, kill_cloudflared_by_port, spawn_cloudflared};

/// A failed CLI call, with the CLI's own output: a bare "exit status 1" does not say whether
/// the feature is off, the daemon is logged out, or the port is taken.
#[derive(Debug, Clone)]
pub struct ExecFailure {
    pub output: String,
    pub error: String,
}

#[async_trait]
pub trait Host: Send + Sync {
    /// `exec.LookPath("cloudflared")`.
    fn look_path(&self, program: &str) -> Option<PathBuf>;
    async fn spawn(
        &self,
        env: &SpawnEnv,
        bin: &Path,
        opts: SpawnOptions,
    ) -> Result<SpawnResult, String>;
    /// Terminates every cloudflared whose command line targets the port.
    async fn kill_by_port(&self, port: u16);
    /// Whether the machine can reach the internet at all; restarting offline burns a cooldown.
    async fn has_internet(&self) -> bool;
    fn tailscale_bin(&self) -> Option<PathBuf>;
    /// Combined stdout and stderr of a tailscale CLI call.
    async fn tailscale_exec(
        &self,
        bin: &Path,
        args: &[String],
        timeout: std::time::Duration,
    ) -> Result<Vec<u8>, ExecFailure>;
}

pub struct SystemHost;

fn search_path(names: &[&str]) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .flat_map(|dir| names.iter().map(move |name| dir.join(name)))
        .find(|candidate| is_executable_file(candidate))
}

#[cfg(unix)]
fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable_file(path: &Path) -> bool {
    path.is_file()
}

/// The install locations the dashboard handler knows about, plus the Windows ones.
const TAILSCALE_CANDIDATES: [&str; 6] = [
    "/usr/local/bin/tailscale",
    "/opt/homebrew/bin/tailscale",
    "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
    "/usr/sbin/tailscale",
    "/usr/bin/tailscale",
    "/snap/bin/tailscale",
];
const TAILSCALE_WINDOWS: [&str; 2] = [
    r"C:\Program Files\Tailscale\tailscale.exe",
    r"C:\Program Files (x86)\Tailscale\tailscale.exe",
];

/// A regular file only: a directory named `tailscale` on the PATH is not an installed binary.
fn file_exists(path: &str) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file())
}

pub fn find_tailscale_bin() -> Option<PathBuf> {
    if let Some(found) = search_path(&["tailscale", "tailscale.exe"]) {
        return Some(found);
    }
    let windows = if cfg!(windows) {
        &TAILSCALE_WINDOWS[..]
    } else {
        &[]
    };
    TAILSCALE_CANDIDATES
        .iter()
        .chain(windows)
        .find(|candidate| file_exists(candidate))
        .map(PathBuf::from)
}

#[async_trait]
impl Host for SystemHost {
    fn look_path(&self, program: &str) -> Option<PathBuf> {
        let exe = format!("{program}.exe");
        search_path(&[program, &exe])
    }

    async fn spawn(
        &self,
        env: &SpawnEnv,
        bin: &Path,
        opts: SpawnOptions,
    ) -> Result<SpawnResult, String> {
        spawn_cloudflared(env, bin, opts).await
    }

    async fn kill_by_port(&self, port: u16) {
        kill_cloudflared_by_port(port).await;
    }

    async fn has_internet(&self) -> bool {
        matches!(
            tokio::time::timeout(
                std::time::Duration::from_secs(3),
                tokio::net::TcpStream::connect("one.one.one.one:443"),
            )
            .await,
            Ok(Ok(_))
        )
    }

    fn tailscale_bin(&self) -> Option<PathBuf> {
        find_tailscale_bin()
    }

    async fn tailscale_exec(
        &self,
        bin: &Path,
        args: &[String],
        timeout: std::time::Duration,
    ) -> Result<Vec<u8>, ExecFailure> {
        let mut cmd = tokio::process::Command::new(bin);
        cmd.args(args).kill_on_drop(true);
        let run = tokio::time::timeout(timeout, cmd.output()).await;
        let output = match run {
            Ok(Ok(output)) => output,
            Ok(Err(e)) => {
                return Err(ExecFailure {
                    output: String::new(),
                    error: e.to_string(),
                });
            }
            Err(_) => {
                return Err(ExecFailure {
                    output: String::new(),
                    error: "signal: killed".into(),
                });
            }
        };
        let mut combined = output.stdout;
        combined.extend_from_slice(&output.stderr);
        if output.status.success() {
            Ok(combined)
        } else {
            Err(ExecFailure {
                output: String::from_utf8_lossy(&combined).into_owned(),
                error: format!("exit status {}", output.status.code().unwrap_or(-1)),
            })
        }
    }
}
