//! MITM proxy for CLI tool traffic (Go `internal/mitm`): DNS redirect, root CA,
//! TLS interception on `127.0.0.1:443` and per-tool request rewriting.

pub mod cert;
pub mod dns;
pub mod handlers;
pub mod server;

use std::path::{Path, PathBuf};

pub use cert::{cert_dir, mitm_dir};
pub use dns::{
    add_hosts_entries, all_domains, check_dns_status, hosts_entries, remove_hosts_entries,
};
pub use server::Server;

/// MITM lifecycle for one data directory.
pub struct Manager {
    base_dir: PathBuf,
    server: std::sync::Mutex<Option<Server>>,
}

pub struct Status {
    pub running: bool,
    pub ca_installed: bool,
    pub ca_path: Option<PathBuf>,
    pub mitm_dir: PathBuf,
    pub cert_dir: PathBuf,
    pub dns: std::collections::BTreeMap<&'static str, bool>,
}

impl Manager {
    pub fn new(base_dir: &Path) -> Manager {
        Manager {
            base_dir: base_dir.to_owned(),
            server: std::sync::Mutex::new(None),
        }
    }

    /// Installs DNS entries, ensures the CA and starts the TLS server (blocking
    /// until it is listening); the server runs for as long as this process does.
    pub fn enable(&self) -> Result<(), String> {
        if cfg!(windows) {
            return Err(dns::WINDOWS_UNSUPPORTED.into());
        }
        let dir = mitm_dir(&self.base_dir);
        std::fs::create_dir_all(&dir).map_err(|e| format!("create mitm dir: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
        }
        // One that was killed left its entries behind.
        let _ = remove_hosts_entries();
        add_hosts_entries().map_err(|e| {
            format!(
                "DNS entries: {e} (try: sudo {})",
                std::env::args().next().unwrap_or_default()
            )
        })?;
        let server = match Server::new(&self.base_dir) {
            Ok(s) => s,
            Err(e) => {
                let _ = remove_hosts_entries();
                return Err(format!("CA setup: {e}"));
            }
        };
        let started = tokio::runtime::Handle::try_current()
            .map(|h| tokio::task::block_in_place(|| h.block_on(server.start())))
            .map_err(|e| e.to_string())
            .and_then(|r| r);
        if let Err(e) = started {
            let _ = remove_hosts_entries();
            return Err(format!("server start: {e}"));
        }
        *self.server.lock().map_err(|e| e.to_string())? = Some(server);
        tracing::info!(domains = all_domains().len(), "MITM proxy enabled");
        Ok(())
    }

    /// Stops the server and removes the DNS entries; the root CA stays installed
    /// (removing it would break existing TLS sessions).
    pub fn disable(&self) -> Result<(), String> {
        if cfg!(windows) {
            return Err(dns::WINDOWS_UNSUPPORTED.into());
        }
        if let Some(server) = self.server.lock().map_err(|e| e.to_string())?.take()
            && let Ok(h) = tokio::runtime::Handle::try_current()
        {
            tokio::task::block_in_place(|| h.block_on(server.stop()));
        }
        remove_hosts_entries().map_err(|e| format!("remove DNS entries: {e}"))?;
        tracing::info!("MITM proxy disabled");
        Ok(())
    }

    pub fn status(&self) -> Status {
        let dns = check_dns_status();
        // The proxy lives in the process of `mitm enable`, which is usually another one.
        let answers = || std::net::TcpStream::connect_timeout(&server::LISTEN_ADDR, std::time::Duration::from_secs(1)).is_ok();
        let running = self
            .server
            .lock()
            .ok()
            .and_then(|s| s.as_ref().map(Server::is_running))
            .unwrap_or(false)
            || (dns.values().any(|redirected| *redirected) && answers());
        let (cert_path, _) = cert::root_ca_paths(&self.base_dir);
        let ca_installed = cert_path.exists();
        Status {
            running,
            ca_installed,
            ca_path: ca_installed.then_some(cert_path),
            mitm_dir: mitm_dir(&self.base_dir),
            cert_dir: cert_dir(&self.base_dir),
            dns,
        }
    }
}

