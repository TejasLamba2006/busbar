//! Ports of `internal/tunnel/cloudflared_extract_test.go`, plus a run of the real spawn path
//! against a fake cloudflared script.

use std::io::Write;

use axum::{Router, routing::get};

use super::cloudflared::{MIN_BINARY_SIZE, bin_path, download_and_extract, magic_for};
use super::pid::{load_pid, process_alive};
use super::process::{OutputTail, SpawnEnv, SpawnOptions, spawn_cloudflared};
use super::state::Paths;
use super::test_support::serve;

// go: internal/tunnel/cloudflared_extract_test.go::TestDownloadAndExtract_ExtractsValidBinaryFromTGZ
#[tokio::test]
async fn download_and_extract_extracts_valid_binary_from_tgz() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::new(dir.path());
    std::fs::create_dir_all(paths.bin_dir()).unwrap();

    let mut payload = magic_for()[0].to_vec();
    payload.resize(payload.len() + MIN_BINARY_SIZE as usize, 0);
    // No compression keeps the archive above the size floor the download enforces.
    let gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::none());
    let mut archive = tar::Builder::new(gz);
    let mut header = tar::Header::new_gnu();
    header.set_size(payload.len() as u64);
    header.set_mode(0o755);
    header.set_entry_type(tar::EntryType::Regular);
    archive.append_data(&mut header, "cloudflared", &payload[..]).unwrap();
    let mut gz = archive.into_inner().unwrap();
    gz.flush().unwrap();
    let tgz = gz.finish().unwrap();

    let addr = serve(Router::new().route("/cloudflared.tgz", get(move || {
        let tgz = tgz.clone();
        async move { tgz }
    })))
    .await;

    let dest = download_and_extract(&paths, &format!("http://{addr}/cloudflared.tgz"))
        .await
        .unwrap();
    assert_eq!(dest, bin_path(&paths));
    assert!(std::fs::read(&dest).unwrap() == payload, "extracted binary differs from the payload");
}

/// A shell script standing in for cloudflared: records its argv, prints the quick-tunnel URL
/// line the way the real one does, and stays up.
#[cfg(unix)]
fn write_fake_cloudflared(dir: &std::path::Path, argv_file: &std::path::Path) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let script = dir.join("cloudflared");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\necho \"$@\" > '{}'\necho 'INF |  https://fake-quick-1.trycloudflare.com  |' >&2\nexec sleep 300\n",
            argv_file.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    script
}

#[cfg(unix)]
#[tokio::test]
async fn spawn_discovers_quick_url_records_pid_and_keeps_token_out_of_quick_args() {
    let dir = tempfile::tempdir().unwrap();
    let argv_file = dir.path().join("argv.txt");
    let script = write_fake_cloudflared(dir.path(), &argv_file);
    let env = SpawnEnv {
        paths: Paths::new(dir.path().join("data")),
        tail: std::sync::Arc::new(OutputTail::new()),
    };

    let rotated = std::sync::Arc::new(parking_lot::Mutex::new(Vec::new()));
    let sink = rotated.clone();
    let res = spawn_cloudflared(
        &env,
        &script,
        SpawnOptions {
            quick_tunnel: true,
            origin: "http://127.0.0.1:20130".into(),
            protocol: "http2".into(),
            token: "must-not-appear".into(),
            on_url: Some(std::sync::Arc::new(move |url| sink.lock().push(url))),
            ..SpawnOptions::default()
        },
    )
    .await
    .unwrap();

    assert_eq!(res.tunnel_url, "https://fake-quick-1.trycloudflare.com");
    assert_eq!(load_pid(&env.paths), res.pid);
    assert!(process_alive(res.pid));
    let argv = std::fs::read_to_string(&argv_file).unwrap();
    assert!(argv.contains("--url http://127.0.0.1:20130"), "{argv}");
    assert!(!argv.contains("must-not-appear"), "a quick tunnel carries no token: {argv}");
    super::pid::kill_process(res.pid);
}

#[cfg(unix)]
#[tokio::test]
async fn spawn_reports_a_connector_that_exits_before_assigning_a_url() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("cloudflared");
    std::fs::write(&script, "#!/bin/sh\necho 'ERR no edge reachable' >&2\nexit 1\n").unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let env = SpawnEnv {
        paths: Paths::new(dir.path().join("data")),
        tail: std::sync::Arc::new(OutputTail::new()),
    };
    let err = spawn_cloudflared(
        &env,
        &script,
        SpawnOptions {
            quick_tunnel: true,
            ..SpawnOptions::default()
        },
    )
    .await
    .unwrap_err();
    assert!(err.contains("exited before assigning a URL"), "{err}");
    assert!(err.contains("no edge reachable"), "the connector's own output is lost: {err}");
    assert_eq!(load_pid(&env.paths), 0, "a failed spawn left its PID file behind");
}
