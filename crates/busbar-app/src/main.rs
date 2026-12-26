//! Busbar's desktop window: `busbar-app <url>` shows the dashboard at `<url>` in the web engine
//! the operating system ships. `busbar --app` starts the gateway and then runs this binary.

// No console window when started from a shortcut; windows::attach_console brings stderr back.
#![cfg_attr(windows, windows_subsystem = "windows")]

// macOS always has WebKit, so only the others fall back to a browser.
#[cfg(not(target_os = "macos"))]
mod browser;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

use std::process::ExitCode;

fn main() -> ExitCode {
    #[cfg(windows)]
    self::windows::attach_console();
    let mut args = std::env::args().skip(1);
    let (Some(url), None) = (args.next(), args.next()) else {
        eprintln!("usage: busbar-app <http(s) url of the dashboard>");
        return ExitCode::from(2);
    };
    if !is_web_url(&url) {
        eprintln!("busbar-app: not an http(s) url: {url}");
        return ExitCode::from(2);
    }
    match show(&url) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("busbar-app: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(target_os = "linux")]
fn show(url: &str) -> Result<(), String> {
    match linux::show(url) {
        Err(linux::Error::NoEngine(reason)) => browser::open_app_window(url).map_err(|_| {
            format!(
                "{reason}\nInstall WebKitGTK 4.1 (Debian/Ubuntu: libwebkit2gtk-4.1-0, Fedora: webkit2gtk4.1, \
                 Arch: webkit2gtk-4.1) or a Chromium browser, or open {url} in any browser."
            )
        }),
        Err(linux::Error::Failed(reason)) => Err(reason),
        Ok(()) => Ok(()),
    }
}

#[cfg(windows)]
fn show(url: &str) -> Result<(), String> {
    use self::windows::Error;
    match self::windows::show(url) {
        Err(Error::NoEngine(reason)) => browser::open_app_window(url).map_err(|_| {
            format!(
                "{reason}\nInstall the Microsoft Edge WebView2 Runtime \
                 (https://developer.microsoft.com/microsoft-edge/webview2/) or Chrome or Edge, \
                 or open {url} in any browser."
            )
        }),
        Err(Error::Failed(reason)) => Err(reason),
        Ok(()) => Ok(()),
    }
}

#[cfg(target_os = "macos")]
fn show(url: &str) -> Result<(), String> {
    macos::show(url)
}

/// Only these may be handed to the system: a page must not launch `file:` or custom handlers.
fn is_web_url(url: &str) -> bool {
    ["http://", "https://"]
        .iter()
        .any(|scheme| url.get(..scheme.len()).is_some_and(|head| head.eq_ignore_ascii_case(scheme)))
}

#[cfg(test)]
mod tests {
    use super::is_web_url;

    #[test]
    fn only_web_urls_leave_the_app() {
        assert!(is_web_url("http://127.0.0.1:20128/"));
        assert!(is_web_url("HTTPS://accounts.google.com/o/oauth2"));
        for refused in ["file:///etc/passwd", "javascript:alert(1)", "vscode://x", "http:", "", "हिंदी"] {
            assert!(!is_web_url(refused), "{refused}");
        }
    }
}
