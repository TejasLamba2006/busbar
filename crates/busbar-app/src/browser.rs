//! Fallback without a system web engine: a Chromium browser's window without tabs or address bar.

use std::process::{Command, Stdio};

#[cfg(target_os = "linux")]
const BROWSERS: [&str; 6] = [
    "google-chrome-stable",
    "google-chrome",
    "chromium",
    "chromium-browser",
    "microsoft-edge-stable",
    "brave-browser",
];
#[cfg(windows)]
const BROWSERS: [&str; 2] = [
    r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
    r"C:\Program Files\Google\Chrome\Application\chrome.exe",
];

pub fn open_app_window(url: &str) -> Result<(), String> {
    BROWSERS
        .iter()
        .find_map(|browser| {
            Command::new(browser)
                .arg(format!("--app={url}"))
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .ok()
        })
        .map(drop)
        .ok_or_else(|| format!("no Chrome, Chromium or Edge found; open {url} in any browser"))
}
