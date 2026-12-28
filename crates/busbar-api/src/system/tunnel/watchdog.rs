//! Keeps the tunnel up across the failures that would otherwise leave it down until someone
//! noticed: a network change, a laptop waking from sleep, cloudflared exiting, and the gateway
//! itself restarting (Go `watchdog.go`).
//!
//! Cloudflare gets the full treatment: the process is this binary's child, so only the
//! watchdog can bring it back. Tailscale's daemon is an OS service that reconnects on its own,
//! so only the funnel, which drops without the daemon noticing, is recovered; restarting a
//! healthy daemon would throw away a working login.

use std::{
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};

use futures::future::BoxFuture;
use parking_lot::Mutex;
use tokio::task::JoinHandle;

use super::manager::{Options, Service};
use super::state::{MODE_AUTO, MODE_NAMED, load_state};
use super::tailscale;

/// Matches the upstream Node implementation so both binaries behave the same on one machine.
/// A flapping tunnel is retried at most once per two minutes.
const RESTART_COOLDOWN: Duration = Duration::from_secs(120);
/// A laptop switching Wi-Fi to Ethernet settles in a couple of seconds; restarting
/// mid-transition just fails.
const NETWORK_SETTLE: Duration = Duration::from_millis(2500);
const WATCHDOG_INTERVAL: Duration = Duration::from_secs(60);
const NETWORK_CHECK_INTERVAL: Duration = Duration::from_secs(5);

/// Interfaces that flap constantly without the network having changed: tailscale's utun,
/// AirDrop's awdl, Docker's bridges.
#[cfg(unix)]
pub const VIRTUAL_IFACE_PREFIXES: [&str; 15] = [
    "utun", "awdl", "llw", "anpi", "bridge", "br-", "gif", "stf", "ipsec", "ap", "tun", "tap",
    "vmnet", "veth", "docker",
];

/// One-shot transitions that bypass the cooldown: waiting two minutes after the machine woke
/// leaves the operator with a dead tunnel for no benefit.
fn is_forced(reason: &str) -> bool {
    matches!(
        reason,
        "startup" | "netchange" | "sleep" | "sleep+netchange" | "online" | "unexpected-exit"
    )
}

pub type Gate = Arc<dyn Fn() -> bool + Send + Sync>;
pub type Probe = Arc<dyn Fn() -> BoxFuture<'static, bool> + Send + Sync>;
pub type PortProbe = Arc<dyn Fn(u16) -> BoxFuture<'static, bool> + Send + Sync>;
pub type Funnel = Arc<dyn Fn(u16) -> BoxFuture<'static, Result<(), String>> + Send + Sync>;
/// Credentials a named or auto tunnel needs to be re-run, read from wherever the operator saved
/// them. The watchdog never stores a token itself.
pub type Credentials = Arc<dyn Fn() -> Options + Send + Sync>;

pub struct Watchdog {
    svc: Arc<Service>,
    enabled: Gate,
    tailscale_enabled: Option<Gate>,
    tailscale_daemon_up: Option<Probe>,
    tailscale_funnel_up: Option<Probe>,
    tailscale_funnel: Option<Funnel>,
    /// Whether something listens on a local port; keeps a port that still answers from being
    /// mistaken for one the gateway moved off.
    tailscale_origin_alive: Option<PortProbe>,
    credentials: Option<Credentials>,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl Watchdog {
    /// Acts only while `enabled` reports true. It is read on every tick so toggling the tunnel
    /// in the dashboard takes effect on the next tick without a restart.
    pub fn new(svc: Arc<Service>, enabled: Gate) -> Self {
        Self {
            svc,
            enabled,
            tailscale_enabled: None,
            tailscale_daemon_up: None,
            tailscale_funnel_up: None,
            tailscale_funnel: None,
            tailscale_origin_alive: None,
            credentials: None,
            task: Mutex::new(None),
        }
    }

    /// Wires the Tailscale recovery path. Its gate is separate from the Cloudflare one: an
    /// operator may supervise one expose path and leave the other to the OS service manager.
    #[must_use]
    pub fn with_tailscale(
        mut self,
        enabled: Gate,
        daemon_up: Probe,
        funnel_up: Probe,
        funnel: Funnel,
        origin_alive: PortProbe,
    ) -> Self {
        self.tailscale_enabled = Some(enabled);
        self.tailscale_daemon_up = Some(daemon_up);
        self.tailscale_funnel_up = Some(funnel_up);
        self.tailscale_funnel = Some(funnel);
        self.tailscale_origin_alive = Some(origin_alive);
        self
    }

    /// Wires the Tailscale recovery path to the machine's own tailscale CLI.
    #[must_use]
    pub fn with_system_tailscale(self, enabled: Gate) -> Self {
        let (daemon, funnel_status, start) = (self.svc.clone(), self.svc.clone(), self.svc.clone());
        self.with_tailscale(
            enabled,
            Arc::new(move || -> BoxFuture<'static, bool> {
                let svc = daemon.clone();
                Box::pin(async move { tailscale::daemon_up(svc.host.as_ref()).await })
            }),
            Arc::new(move || -> BoxFuture<'static, bool> {
                let svc = funnel_status.clone();
                Box::pin(async move { tailscale::funnel_up(svc.host.as_ref()).await })
            }),
            Arc::new(move |port| -> BoxFuture<'static, Result<(), String>> {
                let svc = start.clone();
                Box::pin(async move { tailscale::start_funnel(svc.host.as_ref(), port).await })
            }),
            Arc::new(|port| -> BoxFuture<'static, bool> {
                Box::pin(super::health::local_port_alive(port))
            }),
        )
    }

    /// Re-run credentials for named and auto tunnels. Without it a restart can only start what
    /// needs no secret, a quick tunnel.
    #[must_use]
    pub fn with_credentials(mut self, credentials: Credentials) -> Self {
        self.credentials = Some(credentials);
        self
    }

    pub fn set_watchdog_enabled(&mut self, enabled: Gate) {
        self.enabled = enabled;
    }

    pub fn set_tailscale_enabled(&mut self, enabled: Gate) {
        self.tailscale_enabled = Some(enabled);
    }

    pub fn is_enabled(&self) -> bool {
        (self.enabled)()
    }

    pub fn is_tailscale_enabled(&self) -> bool {
        self.tailscale_enabled.as_ref().is_some_and(|gate| gate())
    }

    /// Launches the loops; returns immediately.
    pub fn start(self: &Arc<Self>) {
        let this = self.clone();
        *self.task.lock() = Some(tokio::spawn(async move { this.run().await }));
    }

    /// Stops the loops. An enable in flight is dropped with them, which releases its guard.
    pub async fn stop(&self) {
        let task = self.task.lock().take();
        if let Some(task) = task {
            task.abort();
            let _ = task.await;
        }
    }

    async fn run(&self) {
        let mut last_fingerprint = network_fingerprint().await;
        let mut last_tick = SystemTime::now();
        let mut watchdog = tokio::time::interval_at(
            tokio::time::Instant::now() + WATCHDOG_INTERVAL,
            WATCHDOG_INTERVAL,
        );
        let mut network = tokio::time::interval_at(
            tokio::time::Instant::now() + NETWORK_CHECK_INTERVAL,
            NETWORK_CHECK_INTERVAL,
        );

        // Resume on startup: an operator who enabled the tunnel expects it after a restart.
        self.restart("startup").await;
        self.restart_tailscale("startup").await;

        loop {
            tokio::select! {
                _ = network.tick() => {
                    let current = network_fingerprint().await;
                    let changed = current != last_fingerprint;
                    if changed {
                        last_fingerprint = current;
                    }
                    // A tick far later than its interval means the machine was asleep: timers
                    // do not fire while suspended. Wall-clock time, because a monotonic clock
                    // stops during suspend.
                    let now = SystemTime::now();
                    let slept = now
                        .duration_since(last_tick)
                        .is_ok_and(|gap| gap > NETWORK_CHECK_INTERVAL * 6);
                    last_tick = now;
                    let reason = match (changed, slept) {
                        (true, true) => "sleep+netchange",
                        (true, false) => {
                            // Let the new network settle, or the tunnel is rebuilt against an
                            // interface that is about to change again.
                            tokio::time::sleep(NETWORK_SETTLE).await;
                            "netchange"
                        }
                        (false, true) => "sleep",
                        (false, false) => continue,
                    };
                    self.restart(reason).await;
                    self.restart_tailscale(reason).await;
                }
                _ = watchdog.tick() => {
                    self.restart("watchdog").await;
                    self.restart_tailscale("watchdog").await;
                    last_tick = SystemTime::now();
                }
            }
        }
    }

    /// Whether the running tunnel's endpoint actually serves traffic, probed at the address the
    /// operator handed out. A failed probe is not proof of a dead tunnel (a rotated quick-tunnel
    /// hostname lags in DNS), but the cooldown limits restarts, so one bad probe costs a minute
    /// of waiting rather than a wrong teardown.
    async fn url_answers(&self) -> bool {
        let Some(st) = load_state(&self.svc.paths).filter(|st| !st.tunnel_url.is_empty()) else {
            // Nothing to probe; fall back to the process check alone.
            return true;
        };
        // A quick tunnel's stable alias is what has to keep working.
        let probe = if st.mode == super::state::MODE_QUICK && !st.short_id.is_empty() {
            super::status::public_url(&st.short_id)
        } else {
            st.tunnel_url
        };
        self.svc.prober.url_alive(&probe).await
    }

    /// A live cloudflared whose URL answers is left alone: it reconnects by itself via
    /// `--retries 99` and keeps its URL, so killing it on a network blip would rotate the
    /// endpoint for nothing. A live process with a dead endpoint (origin on the wrong port, DNS
    /// that never propagated, a dropped edge connection) is exactly what this exists for.
    pub async fn restart(&self, reason: &str) {
        if !self.is_enabled() || self.svc.cancelled() || self.svc.is_reconnecting() {
            return;
        }
        if self.svc.is_running() && self.url_answers().await {
            return;
        }
        let force = is_forced(reason);
        let cooling = self
            .svc
            .inner
            .lock()
            .last_restart_at
            .is_some_and(|at| at.elapsed() < RESTART_COOLDOWN);
        if !force && cooling {
            tracing::debug!(reason, "watchdog: degraded but cooldown active, skipping");
            return;
        }
        if !self.svc.host.has_internet().await {
            tracing::debug!(reason, "watchdog: no internet, skipping restart");
            return;
        }
        tracing::info!(reason, force, "watchdog: restarting tunnel");

        let st = load_state(&self.svc.paths);
        let mut opts = Options::default();
        if let Some(st) = &st
            && (st.mode == MODE_NAMED || st.mode == MODE_AUTO)
            && let Some(credentials) = &self.credentials
        {
            opts = credentials();
        }
        opts.protocol = "http2".into();
        if let Some(st) = &st {
            opts.custom_short_id.clone_from(&st.short_id);
            if st.mode == MODE_NAMED && opts.custom_domain.is_empty() {
                opts.custom_domain.clone_from(&st.tunnel_url);
            }
        }

        if let Err(e) = self.svc.enable(opts).await {
            tracing::error!(reason, error = %e, "watchdog: restart failed");
            return;
        }
        self.svc.inner.lock().last_restart_at = Some(Instant::now());
        tracing::info!(reason, "watchdog: restart succeeded");
    }

    /// Whether the running funnel dials a port other than the gateway's now. `funnel status`
    /// names the funnel but not its origin, so the only record is the port this watchdog last
    /// established it on. Zero means this process never made one: a funnel someone else
    /// configured, which re-establishing would take ownership of.
    async fn tailscale_port_stale(&self, port: u16) -> bool {
        let recorded = self.svc.inner.lock().tailscale_port;
        if recorded == 0 || recorded == port {
            return false;
        }
        // Confirm the recorded port is dead before tearing down a working funnel: a gateway
        // listening on both has a funnel that still works.
        match &self.tailscale_origin_alive {
            Some(alive) => !alive(recorded).await,
            None => true,
        }
    }

    /// Recovers a dropped funnel; the daemon is deliberately never restarted.
    pub async fn restart_tailscale(&self, reason: &str) {
        if !self.is_tailscale_enabled() {
            return;
        }
        let (Some(daemon_up), Some(funnel)) = (&self.tailscale_daemon_up, &self.tailscale_funnel)
        else {
            return;
        };
        if !daemon_up().await {
            // Starting the daemon from here would race the OS service manager.
            tracing::debug!(
                reason,
                "watchdog: tailscale daemon not running, leaving it to the OS"
            );
            return;
        }
        let port = {
            let active = self.svc.inner.lock().active_port;
            if active == 0 {
                self.svc.local_port()
            } else {
                active
            }
        };
        if let Some(funnel_up) = &self.tailscale_funnel_up
            && funnel_up().await
        {
            // Up is not necessarily up on the right port: an operator who changed the gateway's
            // PORT keeps a funnel dialling the old one, and re-establishing it is the only fix.
            if !self.tailscale_port_stale(port).await {
                return;
            }
            tracing::info!(
                reason,
                port,
                "watchdog: tailscale funnel is on a stale port, re-establishing"
            );
        }
        let cooling = self
            .svc
            .inner
            .lock()
            .last_tailscale_restart_at
            .is_some_and(|at| at.elapsed() < RESTART_COOLDOWN);
        if !is_forced(reason) && cooling {
            tracing::debug!(
                reason,
                "watchdog: tailscale degraded but cooldown active, skipping"
            );
            return;
        }
        tracing::info!(reason, port, "watchdog: re-establishing tailscale funnel");
        if let Err(e) = funnel(port).await {
            tracing::error!(reason, error = %e, "watchdog: tailscale funnel recovery failed");
            return;
        }
        let mut inner = self.svc.inner.lock();
        inner.last_tailscale_restart_at = Some(Instant::now());
        // The port the funnel now dials, so the next tick can tell a healthy funnel from one
        // left behind by a port change.
        inner.tailscale_port = port;
        drop(inner);
        tracing::info!(reason, "watchdog: tailscale funnel recovered");
    }
}

#[cfg(unix)]
pub fn is_virtual_iface(name: &str) -> bool {
    let lower = name.to_lowercase();
    VIRTUAL_IFACE_PREFIXES
        .iter()
        .any(|prefix| lower.starts_with(prefix))
}

/// The non-virtual, non-loopback, non-link-local IPv4 addresses. A change in this string is
/// what "the network changed" means here.
pub async fn network_fingerprint() -> String {
    tokio::task::spawn_blocking(fingerprint_blocking)
        .await
        .unwrap_or_default()
}

#[cfg(unix)]
fn fingerprint_blocking() -> String {
    use std::ffi::CStr;
    use std::net::Ipv4Addr;

    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs fills `head` with a list we only read and release with freeifaddrs.
    if unsafe { libc::getifaddrs(&raw mut head) } != 0 {
        return String::new();
    }
    let mut parts = Vec::new();
    let mut cursor = head;
    while !cursor.is_null() {
        // SAFETY: `cursor` is a non-null node of the list getifaddrs returned, alive until
        // freeifaddrs below.
        let ifa = unsafe { &*cursor };
        cursor = ifa.ifa_next;
        if ifa.ifa_addr.is_null() {
            continue;
        }
        // SAFETY: ifa_addr is non-null and ifa_name is a NUL-terminated string.
        let (family, name) = unsafe {
            (
                i32::from((*ifa.ifa_addr).sa_family),
                CStr::from_ptr(ifa.ifa_name).to_string_lossy().into_owned(),
            )
        };
        if family != libc::AF_INET || is_virtual_iface(&name) {
            continue;
        }
        // SAFETY: an AF_INET address is a sockaddr_in.
        let raw = unsafe { (*ifa.ifa_addr.cast::<libc::sockaddr_in>()).sin_addr.s_addr };
        let ip = Ipv4Addr::from(u32::from_be(raw));
        if ip.is_loopback() || ip.is_link_local() {
            continue;
        }
        parts.push(format!("{name}:{ip}"));
    }
    // SAFETY: `head` came from a successful getifaddrs and is freed exactly once.
    unsafe { libc::freeifaddrs(head) };
    parts.join("|")
}

#[cfg(windows)]
fn fingerprint_blocking() -> String {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    std::process::Command::new("ipconfig")
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map(|out| {
            String::from_utf8_lossy(&out.stdout)
                .lines()
                .filter(|line| line.contains("IPv4"))
                .map(str::trim)
                .collect::<Vec<_>>()
                .join("|")
        })
        .unwrap_or_default()
}
