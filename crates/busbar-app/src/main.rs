//! Busbar's desktop window. `busbar --app` starts the local gateway; `busbar --app --remote`
//! connects to a saved or newly entered server, and `--switch-server` always asks for one.

#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(not(target_os = "macos"))]
mod browser;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;
mod app;

use std::{process::ExitCode, sync::OnceLock};

static APP: OnceLock<app::App> = OnceLock::new();

fn main() -> ExitCode {
    #[cfg(windows)]
    self::windows::attach_console();

    let mut remote = false;
    let mut switch_server = false;
    let mut url = None;
    let mut local_url = None;
    let mut next_is_app_url = false;
    for arg in std::env::args().skip(1) {
        if arg == "--remote" {
            remote = true;
        } else if arg == "--switch-server" {
            switch_server = true;
        } else if arg == "--app" {
            next_is_app_url = true;
        } else if let Some(value) = arg.strip_prefix("--app=") {
            url = Some(value.to_owned());
        } else if let Some(value) = arg.strip_prefix("--local-url=") {
            local_url = Some(value.to_owned());
        } else if arg.starts_with('-') {
            eprintln!("usage: busbar-app [--remote] [--switch-server] [--app[=<url>]]");
            return ExitCode::from(2);
        } else if next_is_app_url {
            next_is_app_url = false;
            url = Some(arg);
        } else if url.replace(arg).is_some() {
            eprintln!("usage: busbar-app [--remote] [--switch-server] [--app[=<url>]]");
            return ExitCode::from(2);
        }
    }
    if url.is_none() && local_url.is_some() { remote = false; }
    remote |= switch_server;
    let url = url.or(local_url).filter(|value| !value.is_empty());
    if let Some(url) = &url && !is_web_url(url) {
        eprintln!("busbar-app: not an http(s) url: {url}");
        return ExitCode::from(2);
    }
    #[cfg(target_os = "macos")]
    if macos::activate_running(switch_server) {
        return ExitCode::SUCCESS;
    }
    let app = APP.get_or_init(|| app::App::new(remote, url.as_deref()));
    if switch_server {
        app.choose_server();
    }
    match show(app) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("busbar-app: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(target_os = "linux")]
fn show(app: &'static app::App) -> Result<(), String> {
    let page = app.start_page();
    match linux::show(app) {
        Err(linux::Error::NoEngine(reason)) => match page {
            app::Page::Url(url) => browser::open_app_window(&url).map_err(|_| {
                format!(
                    "{reason}\nInstall WebKitGTK 4.1 (Debian/Ubuntu: libwebkit2gtk-4.1-0, Fedora: webkit2gtk4.1, \
                 Arch: webkit2gtk-4.1) or a Chromium browser, or open {url} in any browser."
                )
            }),
            app::Page::Html(_) => Err(format!("{reason}\nA web engine is required for the connect page.")),
        },
        Err(linux::Error::Failed(reason)) => Err(reason),
        Ok(()) => Ok(()),
    }
}

#[cfg(windows)]
fn show(app: &'static app::App) -> Result<(), String> {
    use self::windows::Error;
    let page = app.start_page();
    match self::windows::show(app) {
        Err(Error::NoEngine(reason)) => match page {
            app::Page::Url(url) => browser::open_app_window(&url).map_err(|_| {
                format!(
                    "{reason}\nInstall the Microsoft Edge WebView2 Runtime \
                 (https://developer.microsoft.com/microsoft-edge/webview2/) or Chrome or Edge, \
                 or open {url} in any browser."
                )
            }),
            app::Page::Html(_) => Err(format!("{reason}\nA web engine is required for the connect page.")),
        },
        Err(Error::Failed(reason)) => Err(reason),
        Ok(()) => Ok(()),
    }
}

#[cfg(target_os = "macos")]
fn show(app: &'static app::App) -> Result<(), String> {
    macos::show(app)
}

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
