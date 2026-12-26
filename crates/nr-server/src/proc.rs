//! Portable process primitives (Go `internal/proc`): liveness, graceful and
//! forced stop, and the image path of a pid.

use std::{
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, Instant},
};

/// Whether `pid` belongs to a live (non-zombie) process.
pub fn alive(pid: i64) -> bool {
    if pid <= 0 {
        return false;
    }
    pid_alive(pid as u32)
}

/// Asks `pid` to stop, waits up to `wait_ms`, then force-kills. Reports whether
/// the process is gone afterwards.
pub fn terminate(pid: i64, wait_ms: u64) -> bool {
    if !alive(pid) {
        return true;
    }
    if !request_stop(pid as u32) {
        let _ = force_kill(pid);
        return wait_exit(pid, wait_ms);
    }
    if wait_exit(pid, wait_ms) {
        return true;
    }
    let _ = force_kill(pid);
    wait_exit(pid, 2000)
}

/// Terminates `pid` immediately, without a graceful drain.
pub fn force_kill(pid: i64) -> std::io::Result<()> {
    if pid <= 0 {
        return Err(std::io::Error::from(std::io::ErrorKind::InvalidInput));
    }
    kill_command(pid as u32, true)
}

/// Polls until `pid` is gone or the budget runs out.
pub fn wait_exit(pid: i64, wait_ms: u64) -> bool {
    let deadline = Instant::now() + Duration::from_millis(wait_ms);
    loop {
        if !alive(pid) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(50));
    }
}

/// This binary's path with symlinks resolved, the file a respawn must exec.
pub fn self_executable() -> std::io::Result<PathBuf> {
    std::env::current_exe()?.canonicalize()
}

/// Image path of the process owning `pid`, symlinks resolved so it compares equal
/// to [`self_executable`].
pub fn executable(pid: i64) -> Result<PathBuf, String> {
    if pid <= 0 {
        return Err(format!("proc.Executable: invalid pid {pid}"));
    }
    let path = executable_path(pid as u32)
        .ok_or_else(|| format!("proc.Executable: no image path available for pid {pid}"))?;
    Ok(resolve_image_path(&path))
}

/// Normalises a path so two lookups of the same binary agree.
pub fn resolve_image_path(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return PathBuf::new();
    }
    // Linux appends " (deleted)" to the image of a replaced binary.
    Path::new(trimmed)
        .canonicalize()
        .unwrap_or_else(|_| PathBuf::from(trimmed))
}

/// Whether two image paths name the same binary.
pub fn same_executable(a: &Path, b: &Path) -> bool {
    if a.as_os_str().is_empty() || b.as_os_str().is_empty() {
        return false;
    }
    resolve_image_path(a) == resolve_image_path(b)
}

#[cfg(target_os = "linux")]
fn executable_path(pid: u32) -> Option<PathBuf> {
    std::fs::read_link(format!("/proc/{pid}/exe")).ok()
}

#[cfg(target_os = "macos")]
fn executable_path(pid: u32) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;

    let mut mib = [libc::CTL_KERN, libc::KERN_PROC, libc::KERN_PROCARGS2, pid as libc::c_int];
    let mut len = 0;
    if unsafe { libc::sysctl(mib.as_mut_ptr(), mib.len() as _, std::ptr::null_mut(), &mut len, std::ptr::null_mut(), 0) } != 0 {
        return None;
    }

    let mut raw = vec![0; len];
    if unsafe { libc::sysctl(mib.as_mut_ptr(), mib.len() as _, raw.as_mut_ptr().cast(), &mut len, std::ptr::null_mut(), 0) } != 0 {
        return None;
    }
    let path = raw.get(4..)?.split(|byte| *byte == 0).next()?;
    if path.is_empty() {
        return None;
    }
    Some(PathBuf::from(std::ffi::OsStr::from_bytes(path)))
}

#[cfg(all(unix, not(target_os = "linux"), not(target_os = "macos")))]
fn executable_path(pid: u32) -> Option<PathBuf> {
    Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "comm="])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| PathBuf::from(s.trim()))
        .filter(|p| !p.as_os_str().is_empty())
}

#[cfg(windows)]
fn executable_path(pid: u32) -> Option<PathBuf> {
    Command::new("wmic")
        .args([
            "process",
            "where",
            &format!("ProcessId={pid}"),
            "get",
            "ExecutablePath",
            "/value",
        ])
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .and_then(|o| {
            o.lines()
                .find_map(|l| l.trim().strip_prefix("ExecutablePath=").map(PathBuf::from))
        })
}

#[cfg(target_os = "linux")]
fn pid_alive(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|stat| {
            // "pid (comm) state ..." and comm may contain spaces/parens.
            stat.rsplit_once(')')
                .and_then(|(_, rest)| rest.split_whitespace().next().map(str::to_owned))
        })
        .is_some_and(|state| state != "Z")
}

#[cfg(all(unix, not(target_os = "linux")))]
fn pid_alive(pid: u32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(windows)]
fn pid_alive(pid: u32) -> bool {
    Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}")])
        .output()
        .is_ok_and(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .any(|l| l.split_whitespace().nth(1) == Some(&pid.to_string()))
        })
}

#[cfg(unix)]
fn request_stop(pid: u32) -> bool {
    kill_command(pid, false).is_ok()
}

#[cfg(windows)]
fn request_stop(_pid: u32) -> bool {
    false
}

#[cfg(unix)]
fn kill_command(pid: u32, force: bool) -> std::io::Result<()> {
    let status = Command::new("kill")
        .args([if force { "-KILL" } else { "-TERM" }, &pid.to_string()])
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other("kill failed"))
    }
}

#[cfg(windows)]
fn kill_command(pid: u32, force: bool) -> std::io::Result<()> {
    let mut command = Command::new("taskkill");
    if force {
        command.arg("/F");
    }
    let status = command.args(["/PID", &pid.to_string()]).status()?;
    if status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other("taskkill failed"))
    }
}
