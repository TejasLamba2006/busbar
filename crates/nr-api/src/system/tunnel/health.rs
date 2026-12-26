//! Health probes (Go `healthcheck.go`).

use std::{
    net::{Ipv4Addr, SocketAddr},
    sync::Arc,
    time::{Duration, Instant},
};

use super::net::{Dns, http_client};

const HEALTH_INTERVAL: Duration = Duration::from_secs(2);
const HEALTH_FETCH: Duration = Duration::from_secs(5);

/// Probed in order, first 2xx wins. The gateway serves `/health`, upstream Next.js serves
/// `/api/health`; a tunnel created against either must not read as dead on a 404.
const HEALTH_PATHS: [&str; 2] = ["/health", "/api/health"];

/// The hostname a probe should resolve; IPv6 brackets are dropped.
pub fn host_from_url(raw: &str) -> Result<String, String> {
    let url = url::Url::parse(raw).map_err(|e| format!("tunnel.hostFromURL: {e}"))?;
    match url.host() {
        Some(url::Host::Domain(d)) if !d.is_empty() => Ok(d.to_owned()),
        Some(url::Host::Ipv4(ip)) => Ok(ip.to_string()),
        Some(url::Host::Ipv6(ip)) => Ok(ip.to_string()),
        _ => Err(format!("tunnel.hostFromURL: {raw:?} has no host")),
    }
}

/// Whether something accepts connections on a local port. The Tailscale staleness check needs
/// it because the daemon names a funnel but never its origin.
pub async fn local_port_alive(port: u16) -> bool {
    if port == 0 {
        return false;
    }
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    matches!(
        tokio::time::timeout(Duration::from_secs(2), tokio::net::TcpStream::connect(addr)).await,
        Ok(Ok(_))
    )
}

/// Maps a probed URL onto another one; a test seam.
#[cfg(test)]
pub type UrlRewrite = Arc<dyn Fn(&str) -> String + Send + Sync>;

/// Resolver-aware HTTP prober shared by every health check of one service.
pub struct Prober {
    pub dns: Arc<Dns>,
    client: reqwest::Client,
    /// Lets a test answer for an `https://` hostname from a plain loopback server.
    #[cfg(test)]
    pub(super) rewrite: Option<UrlRewrite>,
}

impl Prober {
    pub fn new(dns: Arc<Dns>) -> Self {
        let client = http_client(&dns, HEALTH_FETCH);
        Self {
            dns,
            client,
            #[cfg(test)]
            rewrite: None,
        }
    }

    /// Whether the gateway answers through `url`.
    pub async fn url_alive(&self, url: &str) -> bool {
        if url.is_empty() {
            return false;
        }
        #[cfg(test)]
        let rewritten = self.rewrite.as_ref().map(|rewrite| rewrite(url));
        #[cfg(test)]
        let url = rewritten.as_deref().unwrap_or(url);
        let Ok(host) = host_from_url(url) else {
            return false;
        };
        if !self.dns.resolves(&host).await {
            tracing::debug!(%host, "health probe: DNS did not resolve");
            return false;
        }
        for path in HEALTH_PATHS {
            if self.probe_path(url, path).await {
                return true;
            }
        }
        tracing::debug!(%url, "health probe: no health path answered");
        false
    }

    /// One attempt per path with its own timeout, so a hanging first path cannot consume the
    /// budget the second one needs.
    async fn probe_path(&self, base: &str, path: &str) -> bool {
        match self.client.get(format!("{base}{path}")).send().await {
            Ok(resp) => resp.status().is_success(),
            Err(_) => false,
        }
    }

    /// Polls until the URL answers or `timeout` runs out: the difference between "cloudflared
    /// started" and "the tunnel carries traffic".
    pub async fn wait_for_health(
        &self,
        url: &str,
        timeout: Duration,
        cancelled: &(dyn Fn() -> bool + Send + Sync),
    ) -> Result<(), String> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if cancelled() {
                return Err("tunnel.WaitForHealth: cancelled".into());
            }
            if self.url_alive(url).await {
                return Ok(());
            }
            tokio::time::sleep(HEALTH_INTERVAL.min(deadline.saturating_duration_since(Instant::now())))
                .await;
        }
        Err(format!(
            "tunnel.WaitForHealth: {url} did not become healthy within {}s",
            timeout.as_secs()
        ))
    }
}
