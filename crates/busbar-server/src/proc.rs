//! Portable process primitives (Go `internal/proc`): liveness, graceful and
//! forced stop, and the image path of a pid.

#[cfg(unix)]
use std::process::Command;
use std::{
    path::{Path, PathBuf},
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
    busbar_core::platform::self_executable()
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
    let resolved = busbar_core::platform::canonicalize(Path::new(trimmed));
    resolved.unwrap_or_else(|_| {
        let installed = before_npm_update(trimmed);
        busbar_core::platform::canonicalize(&installed).unwrap_or(installed)
    })
}

/// Where a binary was installed before an update removed it. Linux appends " (deleted)" to the image
/// of a running process, and npm renames `node_modules/<name>` to `node_modules/.<name>-<hash>` first.
fn before_npm_update(image: &str) -> PathBuf {
    let Some(image) = image.strip_suffix(" (deleted)") else {
        return PathBuf::from(image);
    };
    let mut path = PathBuf::new();
    for part in Path::new(image).components() {
        let retired = part.as_os_str().to_str().filter(|_| path.ends_with("node_modules"));
        match retired.and_then(|name| name.strip_prefix('.')?.rsplit_once('-')) {
            Some((name, _hash)) => path.push(name),
            None => path.push(part),
        }
    }
    path
}

/// Whether two image paths name the same binary.
pub fn same_executable(a: &Path, b: &Path) -> bool {
    if a.as_os_str().is_empty() || b.as_os_str().is_empty() {
        return false;
    }
    let (a, b) = (resolve_image_path(a), resolve_image_path(b));
    // NTFS names compare without case.
    if cfg!(windows) {
        a.as_os_str().eq_ignore_ascii_case(b.as_os_str())
    } else {
        a == b
    }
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
use busbar_core::platform::{process_alive as pid_alive, process_image as executable_path};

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
fn kill_command(pid: u32, _force: bool) -> std::io::Result<()> {
    busbar_core::platform::kill_process(pid)
}
