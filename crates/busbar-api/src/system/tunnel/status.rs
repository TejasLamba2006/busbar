//! Dashboard-facing status and hostname handling (Go `manager_status.go`).

use std::net::{IpAddr, Ipv4Addr};

use chrono::{DateTime, Utc};

use super::health::host_from_url;
use super::manager::Service;
use super::net::lookup_os;
use super::state::{MODE_AUTO, MODE_NAMED, MODE_QUICK, load_state};

/// The handler-facing view of the tunnel.
#[derive(Clone, Debug)]
pub struct TunnelStatus {
    pub enabled: bool,
    pub settings_enabled: bool,
    pub tunnel_url: String,
    pub short_id: String,
    pub public_url: String,
    pub running: bool,
    pub mode: String,
    pub custom_domain: String,
    /// The address served before the current one, set only when it rotated.
    pub previous_url: String,
    pub rotated_at: DateTime<Utc>,
    /// `off`, `connecting` (process alive, endpoint not answering yet), `connected` (endpoint
    /// answering) or `error` (enabled but no live process).
    pub state: String,
}

/// The published IPv4 ranges Cloudflare serves from, as (network, prefix length). A hostname
/// resolving outside them is not proxied by Cloudflare, which is what a misrouted record
/// looks like.
const CLOUDFLARE_RANGES: [([u8; 4], u8); 15] = [
    ([173, 245, 48, 0], 20),
    ([103, 21, 244, 0], 22),
    ([103, 22, 200, 0], 22),
    ([103, 31, 4, 0], 22),
    ([141, 101, 64, 0], 18),
    ([108, 162, 192, 0], 18),
    ([190, 93, 240, 0], 20),
    ([188, 114, 96, 0], 20),
    ([197, 234, 240, 0], 22),
    ([198, 41, 128, 0], 17),
    ([162, 158, 0, 0], 15),
    ([104, 16, 0, 0], 13),
    ([104, 24, 0, 0], 14),
    ([172, 64, 0, 0], 13),
    ([131, 0, 72, 0], 22),
];

pub fn is_cloudflare_ip(ip: IpAddr) -> bool {
    let IpAddr::V4(ip) = ip else { return false };
    let ip = u32::from(ip);
    CLOUDFLARE_RANGES.iter().any(|(net, bits)| {
        let mask = u32::MAX << (32 - u32::from(*bits));
        ip & mask == u32::from(Ipv4Addr::from(*net)) & mask
    })
}

/// The stable hostname the worker serves for a short id. The `r` prefix is not decoration:
/// the mapping worker is keyed on it, and `https://<id>.abc-tunnel.us` answers 404.
pub fn public_url(short_id: &str) -> String {
    if short_id.is_empty() {
        String::new()
    } else {
        format!("https://r{short_id}.abc-tunnel.us")
    }
}

/// Turns an operator's hostname into a bare `https://` origin. The port is stripped because a
/// public Cloudflare hostname is served on 443 whatever was typed, and a path is dropped as a
/// paste error. Unparseable input is passed through untouched so the health check fails with
/// the operator's own text in the error.
pub fn normalise_domain(domain: &str) -> String {
    let domain = domain.trim();
    if domain.is_empty() {
        return String::new();
    }
    let with_scheme = if domain.contains("://") {
        domain.to_owned()
    } else {
        format!("https://{domain}")
    };
    match hostname_of(&with_scheme) {
        Some(host) => format!("https://{host}"),
        None => with_scheme,
    }
}

/// The host of a `scheme://[user@]host[:port][/path]` URL, `None` when it is not parseable.
fn hostname_of(url: &str) -> Option<&str> {
    let rest = url.split_once("://")?.1;
    let authority = rest.split(['/', '?', '#']).next()?;
    let hostport = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = if let Some(inner) = hostport.strip_prefix('[') {
        let (host, tail) = inner.split_once(']')?;
        if !(tail.is_empty() || tail.strip_prefix(':').is_some_and(valid_port)) {
            return None;
        }
        host
    } else {
        match hostport.rsplit_once(':') {
            Some((host, port)) if valid_port(port) => host,
            Some(_) => return None,
            None => hostport,
        }
    };
    (!host.is_empty() && !host.contains(char::is_whitespace)).then_some(host)
}

fn valid_port(port: &str) -> bool {
    port.bytes().all(|b| b.is_ascii_digit())
}

/// cloudflared rejects an unknown `--protocol` outright, so a typo must not become a spawn
/// failure.
pub fn normalise_protocol(protocol: &str) -> &'static str {
    match protocol.trim().to_lowercase().as_str() {
        "quic" => "quic",
        "auto" => "auto",
        _ => "http2",
    }
}

impl Service {
    /// The tunnel as the dashboard sees it. `settings_url` is the fallback for the state file:
    /// a tunnel enabled by an earlier version, or by the upstream Node implementation sharing
    /// the data dir, has a settings row and no state file this module recognises.
    ///
    /// `running` is a process probe, not a settings flag: a stored URL with no live process is a
    /// dead tunnel, and reporting it as running would send traffic into nothing.
    pub async fn status(
        &self,
        settings_enabled: bool,
        settings_url: &str,
        custom_domain: &str,
    ) -> TunnelStatus {
        let st = load_state(&self.paths);
        let mut mode = MODE_QUICK.to_owned();
        let (mut short_id, mut tunnel_url) = (String::new(), String::new());
        let (mut previous_url, mut rotated_at) = (String::new(), super::state::zero_time());
        if let Some(st) = st {
            if !st.mode.is_empty() {
                mode = st.mode;
            }
            short_id = st.short_id;
            tunnel_url = st.tunnel_url;
            previous_url = st.previous_url;
            rotated_at = st.rotated_at;
        }
        if tunnel_url.is_empty() {
            settings_url.clone_into(&mut tunnel_url);
        }
        let running = settings_enabled && self.is_running();
        let mut public = public_url(&short_id);
        if mode == MODE_NAMED || mode == MODE_AUTO {
            // A named tunnel's endpoint is the operator's hostname; the worker alias would
            // offer a URL that resolves to nothing, so the custom domain replaces it.
            if !custom_domain.is_empty() {
                tunnel_url = normalise_domain(custom_domain);
            }
            public.clone_from(&tunnel_url);
        }
        let state = self
            .connection_state(settings_enabled, running, &tunnel_url)
            .await;
        TunnelStatus {
            enabled: settings_enabled && running,
            settings_enabled,
            tunnel_url,
            short_id,
            public_url: public,
            running,
            mode,
            custom_domain: custom_domain.to_owned(),
            previous_url,
            rotated_at,
            state,
        }
    }

    /// Names the stage the tunnel is in. `connecting` is the state that used to be invisible:
    /// the connector is up but the endpoint is not answering yet (DNS propagating, the edge
    /// still routing to a previous connection).
    async fn connection_state(&self, settings_enabled: bool, running: bool, url: &str) -> String {
        if !settings_enabled {
            return "off".into();
        }
        if !running {
            return "error".into();
        }
        if !url.is_empty() && self.prober.url_alive(url).await {
            "connected".into()
        } else {
            "connecting".into()
        }
    }

    /// Why a named tunnel's hostname is unlikely to answer, or empty when it looks fine. Runs
    /// before the health wait so the operator gets a cause in seconds instead of a timeout.
    pub(super) async fn diagnose_hostname(&self, raw_url: &str) -> String {
        let host = match host_from_url(raw_url) {
            Ok(host) => host,
            Err(e) => return format!("hostname could not be parsed: {e}"),
        };
        if !self.prober.dns.resolves(&host).await {
            return "hostname does not resolve — the DNS record is missing, or it has not propagated yet".into();
        }
        // Resolving but not onto Cloudflare is the signature of a record pointing elsewhere: an
        // old server, a parked domain, or a CNAME at the wrong target.
        let addrs = if self.prober.dns.os_fallback {
            lookup_os(&host).await
        } else {
            self.prober.dns.host_addrs(&host).await
        };
        if addrs.is_empty() || addrs.iter().any(|ip| is_cloudflare_ip(unmap(*ip))) {
            return String::new();
        }
        "hostname resolves but not to Cloudflare — the DNS record points somewhere else, so the tunnel will never receive the traffic".into()
    }
}

fn unmap(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        v4 => v4,
    }
}
