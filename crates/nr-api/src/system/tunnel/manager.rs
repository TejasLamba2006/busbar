//! The tunnel service: enable, disable and worker registration (Go `manager.go`,
//! `manager_config.go`, `manager_register.go`).

use std::{
    fmt,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use parking_lot::Mutex;
use serde_json::json;

use super::cloudflare::{Cloudflare, CloudflareOptions, DEFAULT_API_BASE};
use super::cloudflared::{DEFAULT_RELEASE_BASE_URL, ensure_cloudflared};
use super::health::Prober;
use super::host::{Host, SystemHost};
use super::net::{Dns, http_client};
use super::pid::{clear_pid, kill_process, load_pid, process_alive};
use super::process::{OnUrl, OutputTail, SpawnEnv, SpawnOptions, detect_origin_mismatch};
use super::state::{
    MODE_AUTO, MODE_NAMED, MODE_QUICK, Paths, State, clear_tunnel_url, load_state,
    record_tunnel_url, resolve_short_id, save_state,
};
use super::status::{normalise_domain, normalise_protocol, public_url};

/// The service that maps a short id onto its tunnel URL, which keeps the public URL stable
/// while the quick tunnel's own hostname rotates.
pub const DEFAULT_WORKER_URL: &str = "https://abc-tunnel.us";
const FALLBACK_PORT: u16 = 20130;
const HEALTH_TIMEOUT: Duration = Duration::from_secs(60);

/// What the operator configures for one tunnel.
#[derive(Clone, Debug, Default)]
pub struct Options {
    /// A valid id becomes the tunnel's identity; an invalid one falls back to a generated id.
    pub custom_short_id: String,
    /// Enables named-tunnel mode (`cloudflared tunnel run --token`).
    pub token: String,
    /// Credentials for auto-provisioning; a set `api_token` provisions through the API.
    pub cloudflare: CloudflareOptions,
    /// The operator's own hostname for a named tunnel.
    pub custom_domain: String,
    /// Quick-tunnel transport: http2, quic or auto.
    pub protocol: String,
}

/// Returned to the dashboard after a successful enable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnableResult {
    pub tunnel_url: String,
    pub short_id: String,
    pub public_url: String,
    pub mode: String,
    pub already_running: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// An enable is already running. The dashboard answers 409 for it, not 500: a start in
    /// flight is a retry hint, not a failure.
    SpawnInProgress,
    Other(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SpawnInProgress => {
                f.write_str("tunnel.Enable: a tunnel start is already in progress")
            }
            Self::Other(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for Error {}

impl From<String> for Error {
    fn from(message: String) -> Self {
        Self::Other(message)
    }
}

/// Everything that varies between the production service and a test one.
pub struct ServiceConfig {
    pub data_dir: PathBuf,
    /// The gateway's own port: the origin cloudflared forwards to. Zero falls back to 20130.
    pub port: u16,
    pub host: Arc<dyn Host>,
    pub dns: Dns,
    pub cloudflare_api_base: String,
    pub release_base_url: String,
    pub health_timeout: Duration,
    /// Test seam: maps a probed URL onto a local server.
    #[cfg(test)]
    pub probe_rewrite: Option<super::health::UrlRewrite>,
}

impl ServiceConfig {
    pub fn new(data_dir: impl Into<PathBuf>, port: u16) -> Self {
        Self {
            data_dir: data_dir.into(),
            port,
            host: Arc::new(SystemHost),
            dns: Dns::default(),
            cloudflare_api_base: DEFAULT_API_BASE.to_owned(),
            release_base_url: DEFAULT_RELEASE_BASE_URL.to_owned(),
            health_timeout: HEALTH_TIMEOUT,
            #[cfg(test)]
            probe_rewrite: None,
        }
    }
}

pub(super) struct Inner {
    /// Replaced on every enable and flipped by disable, so an enable still waiting on a health
    /// probe cannot resurrect the tunnel after the operator turned it off.
    pub cancel: Arc<AtomicBool>,
    /// Guards against a watchdog tick and an operator click both starting a tunnel.
    pub spawn_in_progress: bool,
    pub last_restart_at: Option<Instant>,
    /// Tracked apart from the Cloudflare one so a restart storm on one path cannot consume the
    /// other's cooldown.
    pub last_tailscale_restart_at: Option<Instant>,
    /// The port the funnel was last established on; the daemon's status names no origin.
    pub tailscale_port: u16,
    pub active_port: u16,
}

/// One per gateway: two cloudflared processes would race for the same origin port and the same
/// registered short id.
pub struct Service {
    pub(super) paths: Paths,
    port: u16,
    pub(super) host: Arc<dyn Host>,
    pub(super) prober: Prober,
    register_client: reqwest::Client,
    pub(super) cloudflare: Cloudflare,
    release_base_url: String,
    health_timeout: Duration,
    worker_url: Mutex<String>,
    pub(super) inner: Mutex<Inner>,
    tail: Arc<OutputTail>,
    download_lock: tokio::sync::Mutex<()>,
}

struct SpawnGuard(Arc<Service>);

impl Drop for SpawnGuard {
    fn drop(&mut self) {
        self.0.inner.lock().spawn_in_progress = false;
    }
}

impl Service {
    pub fn new(config: ServiceConfig) -> Arc<Self> {
        let dns = Arc::new(config.dns);
        #[cfg_attr(not(test), allow(unused_mut))]
        let mut prober = Prober::new(dns.clone());
        #[cfg(test)]
        {
            prober.rewrite = config.probe_rewrite;
        }
        Arc::new(Self {
            paths: Paths::new(config.data_dir),
            port: config.port,
            host: config.host,
            register_client: http_client(&dns, Duration::from_secs(12)),
            prober,
            cloudflare: Cloudflare::new(config.cloudflare_api_base),
            release_base_url: config.release_base_url,
            health_timeout: config.health_timeout,
            worker_url: Mutex::new(DEFAULT_WORKER_URL.to_owned()),
            inner: Mutex::new(Inner {
                cancel: Arc::new(AtomicBool::new(false)),
                spawn_in_progress: false,
                last_restart_at: None,
                last_tailscale_restart_at: None,
                tailscale_port: 0,
                active_port: 0,
            }),
            tail: Arc::new(OutputTail::new()),
            download_lock: tokio::sync::Mutex::new(()),
        })
    }

    pub fn paths(&self) -> &Paths {
        &self.paths
    }

    /// The origin cloudflared forwards to: the gateway's own port.
    pub fn local_port(&self) -> u16 {
        if self.port > 0 { self.port } else { FALLBACK_PORT }
    }

    /// Replaces the mapping service. A blank value restores the default rather than disabling
    /// registration: clearing the field means "use the default", not "stop registering".
    pub fn set_worker_url(&self, url: &str) {
        let url = url.trim();
        *self.worker_url.lock() = if url.is_empty() {
            DEFAULT_WORKER_URL.to_owned()
        } else {
            url.trim_end_matches('/').to_owned()
        };
    }

    pub fn worker_url(&self) -> String {
        self.worker_url.lock().clone()
    }

    /// Whether an enable is in flight; the dashboard shows "reconnecting" rather than "stopped".
    pub fn is_reconnecting(&self) -> bool {
        self.inner.lock().spawn_in_progress
    }

    pub(super) fn cancelled(&self) -> bool {
        self.inner.lock().cancel.load(Ordering::SeqCst)
    }

    /// Whether the recorded cloudflared is alive. A PID file with no live process means the
    /// tunnel died without cleaning up, the case the watchdog exists to repair.
    pub fn is_running(&self) -> bool {
        process_alive(load_pid(&self.paths))
    }

    pub(super) fn spawn_env(&self) -> SpawnEnv {
        SpawnEnv {
            paths: self.paths.clone(),
            tail: self.tail.clone(),
        }
    }

    /// Terminates the recorded cloudflared and any other instance bound to `port`. The port
    /// sweep matters because a tunnel from the Node binary, or from a run that lost its PID
    /// file, would otherwise keep holding the origin.
    pub async fn kill(&self, port: u16) {
        let pid = load_pid(&self.paths);
        if pid > 0 {
            kill_process(pid);
            let _ = clear_pid(&self.paths, pid);
        }
        self.host.kill_by_port(port).await;
    }

    /// Maps a short id onto its current tunnel URL at the worker. Best-effort: the tunnel works
    /// without it, only the stable public URL does not, so a failure must not abort an enable.
    /// Every failure is logged: a silent one is indistinguishable from a slow one at the
    /// health check.
    pub(super) async fn register_url(&self, short_id: &str, tunnel_url: &str) -> bool {
        if short_id.is_empty() || tunnel_url.is_empty() {
            return false;
        }
        let worker = self.worker_url();
        let response = self
            .register_client
            .post(format!("{worker}/api/tunnel/register"))
            .timeout(Duration::from_secs(10))
            .json(&json!({"shortId": short_id, "tunnelUrl": tunnel_url}))
            .send()
            .await;
        match response {
            Err(e) => {
                tracing::error!(%short_id, worker_url = %worker, error = %e, "worker register: request failed — publicUrl will not resolve");
                false
            }
            Ok(resp) if !resp.status().is_success() => {
                tracing::error!(%short_id, worker_url = %worker, status = %resp.status(), "worker register: non-2xx response — publicUrl will not resolve");
                false
            }
            Ok(_) => {
                tracing::info!(%short_id, %tunnel_url, "worker register: shortId mapped");
                true
            }
        }
    }

    /// Starts the tunnel and waits until it carries traffic.
    ///
    /// Reuse is checked before anything is killed, so a tunnel that is already up and reachable
    /// is returned as-is instead of being rebuilt, which would rotate the quick-tunnel URL.
    pub async fn enable(self: &Arc<Self>, opts: Options) -> Result<EnableResult, Error> {
        let port = self.local_port();
        let cancel = {
            let mut inner = self.inner.lock();
            if inner.spawn_in_progress {
                return Err(Error::SpawnInProgress);
            }
            let cancel = Arc::new(AtomicBool::new(false));
            inner.cancel = cancel.clone();
            inner.spawn_in_progress = true;
            inner.active_port = port;
            cancel
        };
        let _guard = SpawnGuard(self.clone());
        self.run_enable(opts, port, cancel).await
    }

    async fn run_enable(
        self: &Arc<Self>,
        mut opts: Options,
        port: u16,
        cancel: Arc<AtomicBool>,
    ) -> Result<EnableResult, Error> {
        let mode = if !opts.cloudflare.api_token.trim().is_empty() {
            MODE_AUTO
        } else if !opts.token.trim().is_empty() {
            MODE_NAMED
        } else {
            MODE_QUICK
        };
        tracing::info!(mode, port, "enable start");

        let bin = ensure_cloudflared(
            &self.paths,
            self.host.as_ref(),
            &self.release_base_url,
            &self.download_lock,
        )
        .await
        .inspect_err(|e| tracing::error!(error = %e, "enable failed: no cloudflared binary"))?;

        // The operator's own id wins when they typed one; the stored id is only the fallback for
        // an empty field, so a random id survives restarts instead of rotating on every toggle.
        let mut short_id = resolve_short_id(&opts.custom_short_id);
        if opts.custom_short_id.trim().is_empty()
            && let Some(stored) = load_state(&self.paths).filter(|st| !st.short_id.is_empty())
        {
            short_id = stored.short_id;
        }

        // Reuse only when the process is alive AND the URL still answers AND mode and short id
        // match. A live process with a dead URL lost its edge connection; a live process in a
        // different mode or identity is not what the operator asked for.
        if self.is_running()
            && let Some(st) = load_state(&self.paths)
        {
            if !st.tunnel_url.is_empty() && st.mode == mode && st.short_id == short_id {
                let public = public_url(&st.short_id);
                if self.prober.url_alive(&st.tunnel_url).await
                    && (mode != MODE_QUICK || self.prober.url_alive(&public).await)
                {
                    tracing::info!(url = %st.tunnel_url, short_id = %st.short_id, mode, "reusing running tunnel");
                    return Ok(EnableResult {
                        tunnel_url: st.tunnel_url,
                        short_id: st.short_id,
                        public_url: public,
                        mode: mode.to_owned(),
                        already_running: true,
                    });
                }
            }
            // The old connector has to go first: two on the same origin fight over the
            // connection, and the survivor keeps serving the URL being moved away from.
            if st.mode != mode || st.short_id != short_id {
                tracing::info!(from_mode = %st.mode, to_mode = mode, from_short_id = %st.short_id, to_short_id = %short_id, "restarting tunnel: configuration changed");
            }
        }

        // Anything still holding the port has to go before the new tunnel binds.
        self.kill(port).await;
        if cancel.load(Ordering::SeqCst) {
            return Err("tunnel.Enable: cancelled".to_owned().into());
        }

        // Auto mode provisions through the API first: the connector token only exists once the
        // tunnel, its ingress rule and its DNS record do. A failure is reported before anything
        // is spawned, so the operator fixes credentials instead of debugging a connector that
        // was never given a tunnel to join.
        if mode == MODE_AUTO {
            let (connector_token, _) = self
                .cloudflare
                .provision_named_tunnel(&opts.cloudflare, port)
                .await
                .map_err(|e| {
                    tracing::error!(hostname = %opts.cloudflare.hostname, error = %e, "cloudflare provisioning failed");
                    format!("tunnel.Enable: provision named tunnel: {e}")
                })?;
            opts.token = connector_token;
            tracing::info!(hostname = %opts.cloudflare.hostname, "cloudflare tunnel provisioned");
        }

        let env = self.spawn_env();
        let tunnel_url;
        // Kept alive until the connector has had its time to read the placeholder config.
        let _quick_config;
        if mode == MODE_NAMED || mode == MODE_AUTO {
            tunnel_url = normalise_domain(&opts.custom_domain);
            // A named tunnel joins a tunnel that already exists, so there is no URL to find in
            // its output; readiness is the operator's hostname answering, confirmed below.
            let res = self
                .host
                .spawn(
                    &env,
                    &bin,
                    SpawnOptions {
                        quick_tunnel: false,
                        token: opts.token.clone(),
                        ..SpawnOptions::default()
                    },
                )
                .await
                .map_err(|e| format!("tunnel.Enable: run named tunnel connector: {e}"))?;
            tracing::info!(pid = res.pid, hostname = %tunnel_url, "named tunnel connector started");
            _quick_config = None;
        } else {
            let (dir, config_path) = write_quick_tunnel_config()?;
            _quick_config = Some(dir);
            let on_url = self.rotation_handler(short_id.clone(), cancel.clone());
            let res = self
                .host
                .spawn(
                    &env,
                    &bin,
                    SpawnOptions {
                        quick_tunnel: true,
                        origin: format!("http://127.0.0.1:{port}"),
                        protocol: normalise_protocol(&opts.protocol).to_owned(),
                        config_path: Some(config_path),
                        on_url: Some(on_url),
                        ..SpawnOptions::default()
                    },
                )
                .await
                .map_err(|e| format!("tunnel.Enable: {e}"))?;
            tunnel_url = res.tunnel_url;
        }

        // A named tunnel has no worker alias: the operator's own hostname IS the endpoint, so
        // that is what gets probed.
        let public = public_url(&short_id);
        let mut probe_url = public.clone();
        if mode == MODE_NAMED || mode == MODE_AUTO {
            probe_url.clone_from(&tunnel_url);
            // Preflight the hostname so a misconfigured one is reported in seconds rather than
            // after the full budget.
            let finding = self.diagnose_hostname(&probe_url).await;
            if !finding.is_empty() {
                tracing::warn!(hostname = %probe_url, %finding, "hostname preflight");
            }
        }

        save_state(&self.paths, &State::new(&short_id, &tunnel_url, mode))?;
        // Registration is a quick-tunnel concern: it maps a short id onto a rotating hostname.
        // If it fails the public URL was never mapped and would fail health checks for the
        // whole budget, so the tunnel URL is probed directly instead.
        if mode == MODE_QUICK && !self.register_url(&short_id, &tunnel_url).await {
            tracing::warn!(public_url = %public, %tunnel_url, %short_id, "worker registration failed; probing tunnelUrl directly");
            probe_url.clone_from(&tunnel_url);
        }

        let cancelled = || cancel.load(Ordering::SeqCst);
        let health = self
            .prober
            .wait_for_health(&probe_url, self.health_timeout, &cancelled)
            .await;
        match health {
            Ok(()) => tracing::info!(url = %probe_url, mode, "endpoint healthy"),
            Err(_) if mode == MODE_QUICK && self.prober.url_alive(&tunnel_url).await => {
                tracing::warn!(public_url = %public, %tunnel_url, "public URL not ready but the tunnel itself answers; accepting");
            }
            Err(e) => {
                // The connector this enable spawned is abandoned: left running it keeps
                // forwarding on a URL no state file describes.
                self.kill(port).await;
                tracing::error!(%probe_url, public_url = %public, %tunnel_url, %short_id, mode, error = %e, "health check failed");
                // An ingress rule pointing at a port this gateway is not listening on produces
                // exactly this timeout; the connector's own output says so.
                if let Some(mismatch) = detect_origin_mismatch(&self.tail.snapshot(), port) {
                    tracing::error!(configured_origin = %mismatch.configured, gateway_port = mismatch.expected, "origin service points at the wrong port");
                    return Err(format!(
                        "tunnel.Enable: the tunnel's origin service is {} but this gateway listens on port {} — update the ingress rule in the Cloudflare dashboard, or use the Managed Tunnel method, which writes it for you",
                        mismatch.configured, mismatch.expected
                    )
                    .into());
                }
                return Err(e.into());
            }
        }

        tracing::info!(%tunnel_url, public_url = %public, %short_id, mode, "enable success");
        Ok(EnableResult {
            tunnel_url,
            short_id,
            public_url: public,
            mode: mode.to_owned(),
            already_running: false,
        })
    }

    /// A rotated quick-tunnel URL must be re-recorded and re-registered, or the stable public
    /// URL keeps pointing at the edge that no longer serves it. `record_tunnel_url` rather than
    /// `save_state` keeps the address served before, the only way the dashboard can say the URL
    /// an operator handed out has rotated.
    fn rotation_handler(self: &Arc<Self>, short_id: String, cancel: Arc<AtomicBool>) -> OnUrl {
        let svc = self.clone();
        Arc::new(move |url: String| {
            if cancel.load(Ordering::SeqCst) {
                return;
            }
            let _ = record_tunnel_url(&svc.paths, &url);
            let (svc, short_id) = (svc.clone(), short_id.clone());
            tokio::spawn(async move {
                svc.register_url(&short_id, &url).await;
            });
        })
    }

    /// Stops the tunnel and clears its URL while keeping the identity.
    pub async fn disable(&self) -> Result<(), Error> {
        tracing::info!("disable start");
        let port = {
            let mut inner = self.inner.lock();
            inner.cancel.store(true, Ordering::SeqCst);
            std::mem::take(&mut inner.active_port)
        };
        self.kill(port).await;
        clear_tunnel_url(&self.paths)?;
        self.inner.lock().spawn_in_progress = false;
        Ok(())
    }
}

/// The placeholder config cloudflared expects. It lives in a temp directory on purpose:
/// cloudflared reads `~/.cloudflared/config.yml` by default, and a named-tunnel config sitting
/// there would silently turn a quick tunnel into something else.
fn write_quick_tunnel_config() -> Result<(tempfile::TempDir, PathBuf), String> {
    let dir = tempfile::Builder::new()
        .prefix("9router-quick-tunnel-")
        .tempdir()
        .map_err(|e| format!("tunnel.writeQuickTunnelConfig: {e}"))?;
    let path = dir.path().join("config.yml");
    std::fs::write(
        &path,
        "# quick-tunnel placeholder — do not add ingress rules here\n",
    )
    .map_err(|e| format!("tunnel.writeQuickTunnelConfig: write: {e}"))?;
    Ok((dir, path))
}
