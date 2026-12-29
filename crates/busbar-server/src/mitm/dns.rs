//! `/etc/hosts` redirection for the intercepted domains (Go `internal/mitm/dns.go`).

use std::{
    collections::BTreeMap,
    io::Write,
    process::{Command, Stdio},
};

pub const WINDOWS_UNSUPPORTED: &str =
    "MITM is not supported on Windows: point the tool at the gateway URL instead";

/// Tool name → the domains it talks to.
pub fn intercepted_domains() -> BTreeMap<&'static str, &'static [&'static str]> {
    BTreeMap::from([
        (
            "antigravity",
            &[
                "cloudcode-pa.googleapis.com",
                "daily-cloudcode-pa.googleapis.com",
            ][..],
        ),
        ("codex", &["chatgpt.com", "api.chatgpt.com"][..]),
        ("kiro", &["runtime.us-east-1.kiro.dev"][..]),
        ("copilot", &["api.githubcopilot.com"][..]),
        ("cursor", &["api.cursor.com", "api2.cursor.com"][..]),
    ])
}

/// Every intercepted domain across all tools.
pub fn all_domains() -> Vec<&'static str> {
    intercepted_domains()
        .into_values()
        .flatten()
        .copied()
        .collect()
}

pub fn hosts_entries() -> String {
    let mut out = String::from("\n# busbar-mitm\n");
    for d in all_domains() {
        out.push_str(&format!("127.0.0.1 {d}\n"));
    }
    out.push_str("# end busbar-mitm\n");
    out
}

/// Appends the redirect entries through `sudo tee` with stdin, never shell
/// interpolation.
pub fn add_hosts_entries() -> Result<(), String> {
    if cfg!(windows) {
        return Err(WINDOWS_UNSUPPORTED.into());
    }
    let mut child = Command::new("sudo")
        .args(["tee", "-a", "/etc/hosts"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    let entries = hosts_entries();
    let ends_a_line = std::fs::read("/etc/hosts").is_ok_and(|hosts| hosts.ends_with(b"\n"));
    let entries = if ends_a_line { entries.trim_start() } else { &entries };
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(entries.as_bytes())
            .map_err(|e| e.to_string())?;
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("exit status {}", status.code().unwrap_or(-1)))
    }
}

/// The `sed` script that takes the entries out of a hosts file: the domain lines one by one, since
/// a file can hold them without the markers, and also the markers the 9Router builds wrote.
fn removal_script() -> String {
    let domains = all_domains().into_iter().map(|domain| format!("/^127\\.0\\.0\\.1 {}$/d", domain.replace('.', "\\.")));
    let markers = ["busbar-mitm", "9router-mitm"].map(|name| format!("/^# {name}$/d\n/^# end {name}$/d"));
    markers.into_iter().chain(domains).collect::<Vec<_>>().join("\n")
}

pub fn remove_hosts_entries() -> Result<(), String> {
    if cfg!(windows) {
        return Err(WINDOWS_UNSUPPORTED.into());
    }
    let mut args = vec!["sed", "-i"];
    if cfg!(target_os = "macos") {
        args.push("");
    }
    let script = removal_script();
    args.extend(["-e", &script, "/etc/hosts"]);
    let status = Command::new("sudo")
        .args(&args)
        .status()
        .map_err(|e| e.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("exit status {}", status.code().unwrap_or(-1)))
    }
}

/// Whether each domain resolves to 127.0.0.1.
pub fn check_dns_status() -> BTreeMap<&'static str, bool> {
    use std::net::ToSocketAddrs;
    all_domains()
        .into_iter()
        .map(|d| {
            let ok = (d, 443u16)
                .to_socket_addrs()
                .ok()
                .and_then(|mut a| a.next())
                .is_some_and(|a| a.ip().to_string() == "127.0.0.1");
            (d, ok)
        })
        .collect()
}

#[cfg(all(test, unix))]
mod tests {
    #[test]
    fn the_domains_go_with_the_markers() {
        let dir = tempfile::tempdir().unwrap();
        let hosts = dir.path().join("hosts");
        let own = "127.0.0.1 localhost\n127.0.0.1 chatgpt.com.example\n";
        std::fs::write(&hosts, format!("{own}{}127.0.0.1 chatgpt.com\n10.0.0.1 nas\n", super::hosts_entries())).unwrap();
        let out = std::process::Command::new("sed").args(["-e", &super::removal_script()]).arg(&hosts).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(String::from_utf8(out.stdout).unwrap(), format!("{own}\n10.0.0.1 nas\n"));
    }
}
