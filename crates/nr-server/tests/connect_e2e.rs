//! `rs-router connect` end to end: the real binary against a loopback server,
//! under a temp HOME. A real run writes the Claude Code and Codex configs; the
//! same run with `--dry-run` leaves every byte where it was.

use std::{
    collections::BTreeMap,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    process::{Command, Output, Stdio},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
};

const PASSWORD: &str = "e2e-dashboard-pw";
const API_KEY: &str = "sk-e2e-connect-0000000000000";

fn answer(method: &str, path: &str, body: &str) -> (u16, Option<&'static str>, String) {
    match (method, path) {
        ("POST", "/api/auth/login") if body.contains(PASSWORD) => (
            200,
            Some("Set-Cookie: auth_token=e2e-session; Path=/\r\n"),
            r#"{"success":true}"#.to_owned(),
        ),
        ("POST", "/api/auth/login") => (401, None, r#"{"error":"wrong password"}"#.to_owned()),
        ("GET", "/api/keys") => (
            200,
            None,
            format!(r#"{{"keys":[{{"name":"e2e","key":"{API_KEY}","isActive":true}}]}}"#),
        ),
        ("POST", "/api/keys") => (201, None, format!(r#"{{"key":"{API_KEY}"}}"#)),
        ("GET", "/api/cli-tools/claude-settings") => (
            200,
            None,
            r#"{"currentConfig":{"tiers":{"sonnet":"cc/claude-sonnet-5-5"}}}"#.to_owned(),
        ),
        ("GET", "/api/cli-tools/codex-settings") => (
            200,
            None,
            r#"{"currentConfig":{"model":"cc/claude-sonnet-5-5"}}"#.to_owned(),
        ),
        _ => (404, None, "{}".to_owned()),
    }
}

fn handle(stream: &mut TcpStream) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request_line = String::new();
    reader.read_line(&mut request_line)?;
    let mut length = 0usize;
    loop {
        let mut line = String::new();
        reader.read_line(&mut line)?;
        if line.trim().is_empty() {
            break;
        }
        if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            length = value.trim().parse().unwrap_or(0);
        }
    }
    let mut body = vec![0u8; length];
    reader.read_exact(&mut body)?;
    let mut parts = request_line.split_whitespace();
    let (method, path) = (parts.next().unwrap_or_default(), parts.next().unwrap_or_default());
    let (status, header, payload) = answer(method, path, &String::from_utf8_lossy(&body));
    write!(
        stream,
        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\n{}Content-Length: {}\r\nConnection: close\r\n\r\n{payload}",
        header.unwrap_or_default(),
        payload.len()
    )
}

/// A loopback dashboard; returns its URL and the request counter.
fn start_server() -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = hits.clone();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            counter.fetch_add(1, Ordering::SeqCst);
            let _ = handle(&mut stream);
        }
    });
    (url, hits)
}

/// Runs the real binary with HOME and DATA_DIR inside `home`, the password in
/// the environment (never argv) and no inherited client or proxy settings.
fn connect(home: &Path, url: &str, extra: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rs-router"))
        .arg("connect")
        .arg(url)
        .args(["--tools", "claude,codex", "--allow-insecure"])
        .args(extra)
        .current_dir(home)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("DATA_DIR", home.join("data"))
        .env("NINE_ROUTER_PASSWORD", PASSWORD)
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("HTTP_PROXY")
        .env_remove("http_proxy")
        .env_remove("ALL_PROXY")
        .env_remove("all_proxy")
        .stdin(Stdio::null())
        .output()
        .expect("run rs-router")
}

/// Every file under the two client directories with its bytes.
fn clients(home: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(dir: &Path, root: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for entry in entries {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, root, out);
            } else {
                let key = path.strip_prefix(root).unwrap().display().to_string();
                out.insert(key, std::fs::read(&path).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    for client in [".claude", ".codex"] {
        walk(&home.join(client), home, &mut out);
    }
    out
}

fn text(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[test]
fn connect_writes_claude_and_codex_and_dry_run_leaves_them_byte_identical() {
    let home = tempfile::tempdir().unwrap();
    let (url, hits) = start_server();

    let real = connect(home.path(), &url, &["--model", "cc/claude-sonnet-5-5"]);
    let shown = text(&real);
    assert!(real.status.success(), "connect failed:\n{shown}");
    assert!(shown.contains("✅ claude") && shown.contains("✅ codex"), "{shown}");
    assert!(!shown.contains(PASSWORD), "the password reached the output:\n{shown}");

    let claude = std::fs::read_to_string(home.path().join(".claude/settings.json")).unwrap();
    assert!(claude.contains(&format!(r#""ANTHROPIC_BASE_URL": "{url}/v1""#)), "{claude}");
    assert!(claude.contains(&format!(r#""ANTHROPIC_AUTH_TOKEN": "{API_KEY}""#)), "{claude}");
    let codex = std::fs::read_to_string(home.path().join(".codex/config.toml")).unwrap();
    assert!(codex.contains(&format!(r#"base_url = "{url}/v1""#)), "{codex}");
    assert!(codex.contains(API_KEY), "{codex}");

    // Dry run: no request, no write, same bytes, no backup file.
    let before = clients(home.path());
    let requests_before = hits.load(Ordering::SeqCst);
    assert!(requests_before > 0, "the real run made no request");
    let dry = connect(home.path(), &url, &["--model", "cc/claude-sonnet-5-5", "--dry-run"]);
    let shown = text(&dry);
    assert!(dry.status.success(), "dry run failed:\n{shown}");
    assert!(shown.contains("plan:"), "dry run printed no plan:\n{shown}");
    assert_eq!(hits.load(Ordering::SeqCst), requests_before, "the dry run made a request");
    assert_eq!(clients(home.path()), before, "the dry run changed a file");
}

#[test]
fn connect_dry_run_into_an_empty_home_creates_nothing() {
    let home = tempfile::tempdir().unwrap();
    let (url, hits) = start_server();
    let dry = connect(home.path(), &url, &["--dry-run"]);
    assert!(dry.status.success(), "dry run failed:\n{}", text(&dry));
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    assert!(clients(home.path()).is_empty());
    assert!(!home.path().join(".claude").exists() && !home.path().join(".codex").exists());
}

#[test]
fn connect_refuses_a_password_flag_with_exit_code_one() {
    let home = tempfile::tempdir().unwrap();
    let output = connect(home.path(), "http://127.0.0.1:1", &["--password", "hunter2"]);
    let shown = text(&output);
    assert_eq!(output.status.code(), Some(1), "{shown}");
    assert!(shown.contains("--password has been removed"), "{shown}");
    assert!(!shown.contains("hunter2"), "the value was echoed:\n{shown}");
}
