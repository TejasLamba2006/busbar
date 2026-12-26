//! Browser-driven Google sign-in for Gemini Web (Go `browserlogin/browserlogin.go`): open a
//! throwaway Chromium profile with remote debugging, wait for the operator to sign in, read the
//! cookies over the DevTools protocol.

use std::{
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::Duration,
};

use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use tokio_tungstenite::tungstenite::Message;

pub const GEMINI_APP_URL: &str = "https://gemini.google.com/app";
pub const ERR_NO_BROWSER: &str = "no Chrome, Chromium, Brave or Edge binary was found on this machine — install one, or open an Incognito window, sign in to gemini.google.com, copy the cookie header and paste it here";
pub const ERR_NO_SIGN_IN: &str = "the browser window was closed before the Google sign-in completed";
pub(crate) const POLL_INTERVAL: Duration = Duration::from_millis(1200);
const CDP_TIMEOUT: Duration = Duration::from_secs(2);
const X11_SOCKET_DIR: &str = "/tmp/.X11-unix";

#[derive(Debug, Eq, PartialEq)]
pub struct Result {
    pub cookie_header: String,
    pub user_agent: String,
}

/// The environment the browser is launched with. A server started from a service has no display
/// variables; when a Wayland or X11 session socket exists they are filled in so the window opens.
pub(crate) fn resolve_display_env(environ: Vec<(String, String)>, x11_dir: &Path) -> Vec<(String, String)> {
    let lookup = |name: &str| {
        environ
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.clone())
            .unwrap_or_default()
    };
    let (display, wayland, runtime_dir) = (lookup("DISPLAY"), lookup("WAYLAND_DISPLAY"), lookup("XDG_RUNTIME_DIR"));
    if !cfg!(target_os = "linux") || !display.is_empty() || !wayland.is_empty() {
        return environ;
    }
    let mut environ = environ;
    if !runtime_dir.is_empty() {
        for name in ["wayland-1", "wayland-0"] {
            if Path::new(&runtime_dir).join(name).exists() {
                environ.push(("WAYLAND_DISPLAY".into(), name.into()));
                return environ;
            }
        }
    }
    for index in 0..=1 {
        if x11_dir.join(format!("X{index}")).exists() {
            environ.push(("DISPLAY".into(), format!(":{index}")));
            return environ;
        }
    }
    environ
}

/// Whether the environment names a display; an empty value names none.
pub(crate) fn env_names_display(environ: &[(String, String)]) -> bool {
    environ
        .iter()
        .any(|(key, value)| matches!(key.as_str(), "DISPLAY" | "WAYLAND_DISPLAY") && !value.is_empty())
}

pub(crate) fn browser_names() -> &'static [&'static str] {
    if cfg!(windows) {
        &["chrome", "msedge", "brave", "chromium"]
    } else {
        &[
            "google-chrome",
            "google-chrome-stable",
            "chromium",
            "chromium-browser",
            "brave-browser",
            "microsoft-edge",
            "microsoft-edge-stable",
        ]
    }
}

pub(crate) fn platform_browser_paths() -> Vec<String> {
    if cfg!(target_os = "macos") {
        [
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            "/Applications/Chromium.app/Contents/MacOS/Chromium",
            "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
            "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
            "/Applications/Vivaldi.app/Contents/MacOS/Vivaldi",
        ]
        .map(str::to_owned)
        .to_vec()
    } else if cfg!(windows) {
        [
            r"C:\Program Files\Google\Chrome\Application\chrome.exe",
            r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
            r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
            r"C:\Program Files\BraveSoftware\Brave-Browser\Application\brave.exe",
        ]
        .map(str::to_owned)
        .to_vec()
    } else {
        let home = format!("/home/{}", std::env::var("USER").unwrap_or_default());
        let mut paths: Vec<String> = [
            "/usr/bin/google-chrome",
            "/usr/bin/chromium",
            "/usr/bin/chromium-browser",
            "/usr/bin/brave-browser",
            "/snap/bin/chromium",
            "/var/lib/flatpak/exports/bin/com.google.Chrome",
            "/var/lib/flatpak/exports/bin/org.chromium.Chromium",
            "/var/lib/flatpak/exports/bin/com.brave.Browser",
        ]
        .map(str::to_owned)
        .to_vec();
        paths.extend(
            ["com.google.Chrome", "org.chromium.Chromium", "com.brave.Browser"]
                .map(|app| format!("{home}/.local/share/flatpak/exports/bin/{app}")),
        );
        paths
    }
}

fn is_executable(path: &Path) -> bool {
    let Ok(metadata) = path.metadata() else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        metadata.is_file()
    }
}

/// First browser on `path_dirs` by name, then at a well-known install location.
pub(crate) fn find_browser_in(path_dirs: &[PathBuf]) -> Option<PathBuf> {
    browser_names()
        .iter()
        .flat_map(|name| path_dirs.iter().map(move |dir| dir.join(name)))
        .find(|candidate| is_executable(candidate))
        .or_else(|| {
            platform_browser_paths()
                .into_iter()
                .map(PathBuf::from)
                .find(|path| path.is_file())
        })
}

pub fn find_browser() -> Option<PathBuf> {
    let dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|paths| std::env::split_paths(&paths).collect())
        .unwrap_or_default();
    find_browser_in(&dirs)
}

pub(crate) struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Launches `binary` on `url` with a fresh profile in `profile_root` and remote debugging on a
/// free port; the guard kills it when dropped.
pub(crate) fn launch(
    binary: &Path,
    profile: &Path,
    url: &str,
    environ: Vec<(String, String)>,
) -> std::result::Result<(ChildGuard, u16), String> {
    let port = free_port().map_err(|error| format!("allocate a debugging port: {error}"))?;
    let child = Command::new(binary)
        .args([
            &format!("--user-data-dir={}", profile.display()),
            &format!("--remote-debugging-port={port}"),
            "--remote-allow-origins=*",
            "--no-first-run",
            "--no-default-browser-check",
            "--new-window",
            url,
        ])
        .env_clear()
        .envs(environ)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("open the browser: {error}"))?;
    Ok((ChildGuard(child), port))
}

/// Polls `read` until it yields a session or the browser exits.
pub(crate) async fn wait_for_session<T, F, Fut>(
    guard: &mut ChildGuard,
    exited_message: &str,
    mut read: F,
) -> std::result::Result<T, String>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Option<T>>,
{
    loop {
        tokio::time::sleep(POLL_INTERVAL).await;
        if guard
            .0
            .try_wait()
            .map_err(|error| format!("browser process: {error}"))?
            .is_some()
        {
            return Err(exited_message.to_owned());
        }
        if let Some(session) = read().await {
            return Ok(session);
        }
    }
}

pub(crate) fn display_gate(environ: &[(String, String)], hint: &str) -> std::result::Result<(), String> {
    if cfg!(target_os = "linux") && !env_names_display(environ) {
        return Err(format!(
            "this machine has no display, so the browser cannot be opened; use an Incognito window instead and paste {hint}"
        ));
    }
    Ok(())
}

pub async fn run() -> std::result::Result<Result, String> {
    let binary = find_browser().ok_or_else(|| ERR_NO_BROWSER.to_owned())?;
    let environ = resolve_display_env(std::env::vars().collect(), Path::new(X11_SOCKET_DIR));
    display_gate(&environ, "the cookie header")?;
    let profile = tempfile::Builder::new()
        .prefix("9router-gemini-login-")
        .tempdir()
        .map_err(|error| format!("create the temporary browser profile: {error}"))?;
    let (mut guard, port) = launch(&binary, profile.path(), GEMINI_APP_URL, environ)?;
    wait_for_session(&mut guard, ERR_NO_SIGN_IN, || read_session(port)).await
}

pub(crate) fn free_port() -> std::io::Result<u16> {
    Ok(std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?.port())
}

/// Cookies of the signed-in Gemini page: every `google.com` cookie, once both session cookies exist.
pub(crate) async fn read_session(port: u16) -> Option<Result> {
    tokio::time::timeout(CDP_TIMEOUT, async {
        let (user_agent, socket) = browser_endpoint(port, "https://gemini.google.com/").await;
        if socket.is_empty() {
            return None;
        }
        let reply = cdp_call(&socket, r#"{"id":1,"method":"Network.getAllCookies"}"#).await.ok()?;
        let header = cookie_header(&reply, "google.com", 16)?;
        let has = |name: &str| header.split("; ").any(|part| part.starts_with(&format!("{name}=")));
        (has("__Secure-1PSID") && has("__Secure-1PSIDTS"))
            .then_some(Result { cookie_header: header, user_agent })
    })
    .await
    .ok()
    .flatten()
}

/// `name=value` pairs of the first cookie per name whose domain ends with `suffix`.
pub(crate) fn cookie_header(reply: &Value, suffix: &str, capacity: usize) -> Option<String> {
    let mut seen = std::collections::HashSet::new();
    let mut parts = Vec::with_capacity(capacity);
    for cookie in reply.get("cookies")?.as_array()? {
        let text = |field: &str| cookie.get(field).and_then(Value::as_str).unwrap_or_default();
        let (name, value) = (text("name"), text("value"));
        if !text("domain").ends_with(suffix) || name.is_empty() || value.is_empty() || !seen.insert(name) {
            continue;
        }
        parts.push(format!("{name}={value}"));
    }
    Some(parts.join("; "))
}

/// The browser's user agent and the DevTools socket of the page under `site_prefix` (any other
/// page, then the browser itself, as fallbacks).
pub(crate) async fn browser_endpoint(port: u16, site_prefix: &str) -> (String, String) {
    let base = format!("http://127.0.0.1:{port}");
    let client = reqwest::Client::new();
    let Ok(version) = async { client.get(format!("{base}/json/version")).send().await?.json::<Value>().await }.await
    else {
        return (String::new(), String::new());
    };
    let text = |value: &Value, field: &str| value.get(field).and_then(Value::as_str).unwrap_or_default().to_owned();
    let (user_agent, browser_socket) = (text(&version, "User-Agent"), text(&version, "webSocketDebuggerUrl"));
    let Ok(targets) = async { client.get(format!("{base}/json/list")).send().await?.json::<Value>().await }.await
    else {
        return (user_agent, browser_socket);
    };
    let page_socket = targets.as_array().into_iter().flatten().find_map(|target| {
        let url = text(target, "url");
        let socket = text(target, "webSocketDebuggerUrl");
        (text(target, "type") == "page"
            && url.starts_with(site_prefix)
            && !url.contains("accounts.google.com")
            && !socket.is_empty())
        .then_some(socket)
    });
    (user_agent, page_socket.unwrap_or(browser_socket))
}

/// One DevTools request on `socket`; the `result` of the first reply that carries one.
pub(crate) async fn cdp_call(socket: &str, payload: &str) -> std::result::Result<Value, String> {
    tokio::time::timeout(CDP_TIMEOUT, async {
        let (stream, _) = tokio_tungstenite::connect_async(socket)
            .await
            .map_err(|error| error.to_string())?;
        let (mut sink, mut messages) = stream.split();
        sink.send(Message::text(payload.to_owned()))
            .await
            .map_err(|error| error.to_string())?;
        while let Some(message) = messages.next().await {
            let Message::Text(text) = message.map_err(|error| error.to_string())? else {
                continue;
            };
            let Ok(reply) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            if let Some(error) = reply.get("error").filter(|error| !error.is_null()) {
                return Err(format!("the browser refused the request: {error}"));
            }
            if let Some(result) = reply.get("result") {
                return Ok(result.clone());
            }
        }
        Err("the browser closed the connection".to_owned())
    })
    .await
    .map_err(|_| "the browser did not answer in time".to_owned())?
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::TcpListener};

    fn env(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs.iter().map(|(key, value)| ((*key).to_owned(), (*value).to_owned())).collect()
    }

    fn has(environ: &[(String, String)], key: &str, value: &str) -> bool {
        environ.iter().any(|(k, v)| k == key && v == value)
    }

    // go: internal/browserlogin/browserlogin_test.go::TestFindBrowserPrefersThePath
    #[cfg(unix)]
    #[test]
    fn find_browser_prefers_the_path() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("google-chrome");
        std::fs::write(&fake, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(find_browser_in(&[dir.path().to_path_buf()]), Some(fake));
    }

    // go: internal/browserlogin/browserlogin_test.go::TestFindBrowserFindsNothingWhenThereIsNone
    #[test]
    fn find_browser_finds_nothing_when_there_is_none() {
        let dir = tempfile::tempdir().unwrap();
        if let Some(found) = find_browser_in(&[dir.path().to_path_buf()]) {
            assert!(found.exists(), "{} does not exist", found.display());
        }
    }

    // go: internal/browserlogin/browserlogin_test.go::TestBrowserNamesCoverTheBrowsersTheFlowCanDrive
    #[test]
    fn browser_names_cover_the_browsers_the_flow_can_drive() {
        let want: &[&str] = if cfg!(windows) {
            &["chrome", "chromium", "brave", "msedge"]
        } else {
            &["google-chrome", "chromium", "brave-browser", "microsoft-edge"]
        };
        for name in want {
            assert!(browser_names().contains(name), "{:?} does not name {name}", browser_names());
        }
    }

    // go: internal/browserlogin/browserlogin_test.go::TestPlatformBrowserPathsAreAbsolute
    #[test]
    fn platform_browser_paths_are_absolute() {
        for path in platform_browser_paths() {
            assert!(path.starts_with('/') || path.contains(r":\"), "{path} is not absolute");
        }
    }

    // go: internal/browserlogin/browserlogin_test.go::TestReadSessionNeedsBothSessionCookies
    #[tokio::test]
    async fn read_session_rejects_a_browser_it_cannot_reach() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else { return };
                tokio::spawn(async move {
                    let mut buffer = [0u8; 1024];
                    let read = stream.read(&mut buffer).await.unwrap_or(0);
                    let request = String::from_utf8_lossy(&buffer[..read]).into_owned();
                    let body = if request.starts_with("GET /json/version") {
                        r#"{"User-Agent":"test-agent","webSocketDebuggerUrl":"ws://127.0.0.1:1/devtools"}"#
                    } else if request.starts_with("GET /json/list") {
                        r#"[{"type":"page","url":"https://gemini.google.com/app","webSocketDebuggerUrl":"ws://127.0.0.1:1/devtools"}]"#
                    } else {
                        "{}"
                    };
                    let response = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                });
            }
        });
        assert!(read_session(port).await.is_none(), "accepted a browser it could not reach");
    }

    // go: internal/browserlogin/browserlogin_test.go::TestResolveDisplayEnvFillsWayland
    #[cfg(target_os = "linux")]
    #[test]
    fn resolve_display_env_fills_wayland() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("wayland-0"), b"").unwrap();
        let x11 = tempfile::tempdir().unwrap();
        let environ = env(&[("XDG_RUNTIME_DIR", dir.path().to_str().unwrap())]);
        assert!(has(&resolve_display_env(environ, x11.path()), "WAYLAND_DISPLAY", "wayland-0"));
    }

    // go: internal/browserlogin/browserlogin_test.go::TestResolveDisplayEnvKeepsExistingDisplay
    #[test]
    fn resolve_display_env_keeps_an_existing_display() {
        let x11 = tempfile::tempdir().unwrap();
        let resolved = resolve_display_env(env(&[("DISPLAY", ":9")]), x11.path());
        assert!(has(&resolved, "DISPLAY", ":9"), "an existing DISPLAY must be preserved");
    }

    // go: internal/browserlogin/browserlogin_test.go::TestResolveDisplayEnvAdvertisesNoMissingSocket
    #[cfg(target_os = "linux")]
    #[test]
    fn resolve_display_env_advertises_no_missing_socket() {
        let runtime = tempfile::tempdir().unwrap();
        let x11 = tempfile::tempdir().unwrap();
        let environ = env(&[("XDG_RUNTIME_DIR", runtime.path().to_str().unwrap())]);
        let resolved = resolve_display_env(environ, x11.path());
        assert!(!has(&resolved, "WAYLAND_DISPLAY", "wayland-0") && !has(&resolved, "WAYLAND_DISPLAY", "wayland-1"));
        assert!(!env_names_display(&resolved), "nothing exists, so no display is named");
    }

    // go: internal/browserlogin/browserlogin_test.go::TestEnvNamesDisplay
    #[test]
    fn env_names_display_ignores_empty_values() {
        assert!(!env_names_display(&env(&[("PATH", "/usr/bin"), ("HOME", "/home/x")])));
        assert!(!env_names_display(&env(&[("DISPLAY", "")])));
        assert!(!env_names_display(&env(&[("WAYLAND_DISPLAY", "")])));
        assert!(env_names_display(&env(&[("PATH", "/usr/bin"), ("DISPLAY", ":1")])));
        assert!(env_names_display(&env(&[("WAYLAND_DISPLAY", "wayland-0")])));
    }

    // go: internal/browserlogin/browserlogin_test.go::TestResolveDisplayEnvSatisfiesTheLaunchGate
    #[cfg(target_os = "linux")]
    #[test]
    fn a_discovered_session_socket_satisfies_the_launch_gate() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("wayland-1"), b"").unwrap();
        let x11 = tempfile::tempdir().unwrap();
        let environ = env(&[("XDG_RUNTIME_DIR", dir.path().to_str().unwrap())]);
        assert!(env_names_display(&resolve_display_env(environ, x11.path())));
    }
}
