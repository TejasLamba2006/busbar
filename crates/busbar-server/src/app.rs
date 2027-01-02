//! `busbar --app`: the dashboard in its own window, drawn by the `busbar-app` binary installed next
//! to this one.

use std::{
    fs,
    io::Write,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use anyhow::Context;

use crate::{
    cmd,
    daemon::{self, Paths, StartError},
    proc,
};

/// A window that cannot open (no display, no web engine) reports it within this time.
const FAILURE_WINDOW: Duration = Duration::from_millis(1500);

/// Opens `remote`, the local gateway, the app's saved server, or its form for choosing one.
pub fn open(
    out: &mut dyn Write,
    paths: &Paths,
    local: &str,
    forward: &[String],
    remote: Option<&str>,
    remote_mode: bool,
    switch_server: bool,
) -> anyhow::Result<()> {
    let window = proc::self_executable()?.with_file_name(format!("busbar-app{}", std::env::consts::EXE_SUFFIX));
    anyhow::ensure!(window.is_file(), "the app is not part of this installation: {} is missing", window.display());
    let local_mode = remote.is_none() && !remote_mode && !switch_server;
    if local_mode {
        ensure_running(out, paths, local, forward, &|p, u, a| daemon::start(p, u, a))?;
    }

    let log = paths.log.with_file_name("app.log");
    if let Some(dir) = log.parent() {
        fs::create_dir_all(dir)?;
    }
    let mut command = Command::new(&window);
    if local_mode {
        command.arg(format!("--local-url={local}"));
    } else {
        command.arg(if switch_server { "--switch-server" } else { "--remote" });
        command.args(remote.map(|remote| format!("--app={remote}")));
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(fs::File::create(&log).with_context(|| format!("cannot write {}", log.display()))?);
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let mut child = command.spawn().with_context(|| format!("cannot run {}", window.display()))?;
    let deadline = Instant::now() + FAILURE_WINDOW;
    while Instant::now() < deadline {
        if let Some(status) = child.try_wait()? {
            anyhow::ensure!(status.success(), "{}", fs::read_to_string(&log).unwrap_or_default().trim());
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

/// A busy port only counts as running when the gateway itself answers there: the window must not
/// show, or send the dashboard password to, whatever else took the port.
fn ensure_running(
    out: &mut dyn Write,
    paths: &Paths,
    url: &str,
    forward: &[String],
    start: cmd::StartFn<'_>,
) -> anyhow::Result<()> {
    if daemon::is_busbar(url) {
        return Ok(());
    }
    match start(paths, url, forward) {
        Ok(started) => {
            writeln!(out, "{} started in background (pid {})", cmd::binary_name(), started.pid)?;
            Ok(())
        }
        Err(StartError::AlreadyRunning { .. } | StartError::PortHeld { .. }) if daemon::is_busbar(url) => Ok(()),
        Err(StartError::AlreadyRunning { .. } | StartError::PortHeld { .. }) => {
            anyhow::bail!("{url} is in use but {} does not answer there", cmd::binary_name())
        }
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;

    use super::*;

    #[test]
    fn a_port_held_by_another_program_is_refused() {
        let other = TcpListener::bind("127.0.0.1:0").expect("bind");
        let url = format!("http://{}", other.local_addr().expect("addr"));
        std::thread::spawn(move || {
            for stream in other.incoming().flatten() {
                let _ = (&stream).write_all(b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\n\r\n");
            }
        });
        let data = tempfile::tempdir().expect("data dir");
        let paths = Paths::new(data.path());
        let error = ensure_running(&mut Vec::new(), &paths, &url, &[], &|p, u, a| daemon::start(p, u, a))
            .expect_err("a foreign server must not be shown");
        assert!(error.to_string().contains("does not answer there"), "{error}");
    }
}
