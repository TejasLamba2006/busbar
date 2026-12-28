//! PID file for the detached cloudflared (Go `pid.go`, `pid_unix.go`, `pid_windows.go`).
//!
//! cloudflared outlives the request that spawned it, so this file is the only way a later
//! process (a restart, a watchdog tick, a status poll) finds the tunnel again.

use super::state::{Paths, write_private};

fn pid_file_error(what: &str, e: impl std::fmt::Display) -> String {
    format!("tunnel.{what}: {e}")
}

pub fn save_pid(paths: &Paths, pid: u32) -> Result<(), String> {
    paths
        .ensure_tunnel_dir()
        .map_err(|e| pid_file_error("SavePID: create dir", e))?;
    write_private(&paths.pid_file(), pid.to_string().as_bytes())
        .map_err(|e| pid_file_error("SavePID: write", e))
}

/// The recorded PID, or 0 when there is none.
pub fn load_pid(paths: &Paths) -> u32 {
    std::fs::read_to_string(paths.pid_file())
        .ok()
        .and_then(|text| text.trim().parse().ok())
        .unwrap_or(0)
}

/// Removes the PID file. A non-zero `expected` only removes it while it still names that
/// process, so a disable racing a fresh enable cannot orphan the new tunnel's record.
pub fn clear_pid(paths: &Paths, expected: u32) -> Result<(), String> {
    let Ok(text) = std::fs::read_to_string(paths.pid_file()) else {
        return Ok(());
    };
    if expected != 0
        && let Ok(pid) = text.trim().parse::<u32>()
        && pid != expected
    {
        return Ok(());
    }
    match std::fs::remove_file(paths.pid_file()) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(pid_file_error("ClearPID: remove", e)),
    }
}

/// Signal 0 performs the existence and permission checks without delivering anything.
#[cfg(unix)]
pub fn process_alive(pid: u32) -> bool {
    let Ok(pid) = i32::try_from(pid) else {
        return false;
    };
    // SAFETY: kill(2) with signal 0 only probes; it has no memory-safety preconditions.
    pid > 0 && unsafe { libc::kill(pid, 0) } == 0
}

/// Best effort: the caller is a disable or a restart, and neither fails because the process
/// had already exited.
#[cfg(unix)]
pub fn kill_process(pid: u32) {
    if let Ok(pid) = i32::try_from(pid)
        && pid > 0
    {
        // SAFETY: plain kill(2) on a PID; the worst outcome is ESRCH.
        unsafe {
            libc::kill(pid, libc::SIGKILL);
        }
    }
}

#[cfg(windows)]
pub use busbar_core::platform::process_alive;

#[cfg(windows)]
pub fn kill_process(pid: u32) {
    if pid > 0 {
        let _ = busbar_core::platform::kill_process(pid);
    }
}
