//! Client-IP resolution (Go `auth/clientip.go`): the socket peer, optionally corrected by
//! Cloudflare or `X-Forwarded-For` hops, but only when the peer is a trusted proxy.

use axum::http::HeaderMap;
use std::net::IpAddr;

/// A CIDR block; `bits` counts leading significant bits of `addr`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Prefix {
    addr: IpAddr,
    bits: u8,
}

fn unmap(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
        v4 => v4,
    }
}

impl Prefix {
    pub fn parse(raw: &str) -> Option<Self> {
        let (addr, bits) = raw.split_once('/')?;
        let addr: IpAddr = addr.parse().ok()?;
        let bits: u8 = bits.parse().ok()?;
        let max = if addr.is_ipv4() { 32 } else { 128 };
        (bits <= max).then_some(Self { addr, bits })
    }

    pub fn contains(&self, ip: IpAddr) -> bool {
        match (self.addr, unmap(ip)) {
            (IpAddr::V4(net), IpAddr::V4(ip)) => {
                let mask = u32::MAX.checked_shl(32 - u32::from(self.bits)).unwrap_or(0);
                u32::from(net) & mask == u32::from(ip) & mask
            }
            (IpAddr::V6(net), IpAddr::V6(ip)) => {
                let mask = u128::MAX
                    .checked_shl(128 - u32::from(self.bits))
                    .unwrap_or(0);
                u128::from(net) & mask == u128::from(ip) & mask
            }
            _ => false,
        }
    }
}

/// Comma-separated CIDRs or bare addresses; bad entries are skipped.
pub fn parse_cidr_list(raw: &str) -> Vec<Prefix> {
    raw.split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .filter_map(|part| {
            Prefix::parse(part).or_else(|| {
                let addr = unmap(part.parse().ok()?);
                Some(Prefix {
                    addr,
                    bits: if addr.is_ipv4() { 32 } else { 128 },
                })
            })
        })
        .collect()
}

fn prefixes(list: &[&str]) -> Vec<Prefix> {
    list.iter().filter_map(|cidr| Prefix::parse(cidr)).collect()
}

pub fn default_cloudflare_cidrs() -> Vec<Prefix> {
    prefixes(&[
        "173.245.48.0/20",
        "103.21.244.0/22",
        "103.22.200.0/22",
        "103.31.4.0/22",
        "141.101.64.0/18",
        "108.162.192.0/18",
        "190.93.240.0/20",
        "188.114.96.0/20",
        "197.234.240.0/22",
        "198.41.128.0/17",
        "162.158.0.0/15",
        "104.16.0.0/13",
        "104.24.0.0/14",
        "172.64.0.0/13",
        "131.0.72.0/22",
        "2400:cb00::/32",
        "2606:4700::/32",
        "2803:f800::/32",
        "2405:b500::/32",
        "2405:8100::/32",
        "2a06:98c0::/29",
        "2c0f:f248::/32",
    ])
}

pub fn default_trusted_proxies() -> Vec<Prefix> {
    prefixes(&[
        "127.0.0.0/8",
        "10.0.0.0/8",
        "172.16.0.0/12",
        "192.168.0.0/16",
        "169.254.0.0/16",
        "::1/128",
        "fc00::/7",
        "fe80::/10",
    ])
}

pub fn is_ip_in_prefixes(ip: IpAddr, prefixes: &[Prefix]) -> bool {
    prefixes.iter().any(|prefix| prefix.contains(ip))
}

/// `host:port` / `[v6]:port` / bare host to the host part.
fn split_host_port(remote: &str) -> &str {
    if let Some(rest) = remote.strip_prefix('[')
        && let Some((host, _)) = rest.split_once("]:")
    {
        return host;
    }
    match remote.rsplit_once(':') {
        Some((host, port)) if !host.contains(':') && port.bytes().all(|b| b.is_ascii_digit()) => {
            host
        }
        _ => remote,
    }
}

/// Resolves the client IP from the socket address and forwarded headers. Forwarded headers are
/// only believed when the peer is a trusted proxy; the `X-Forwarded-For` chain is walked right to
/// left and the first untrusted hop wins. A malformed hop fails closed to the peer address.
pub fn resolve_client_ip(
    remote_addr: &str,
    headers: &HeaderMap,
    trusted: &[Prefix],
    trust_cloudflare: bool,
    cf_cidrs: &[Prefix],
) -> String {
    let remote_host = split_host_port(remote_addr);
    let Ok(remote_ip) = remote_host.trim().parse::<IpAddr>() else {
        return remote_host.to_owned();
    };
    let remote_ip = unmap(remote_ip);
    if trust_cloudflare
        && is_ip_in_prefixes(remote_ip, cf_cidrs)
        && let Some(cf) = headers
            .get("cf-connecting-ip")
            .and_then(|value| value.to_str().ok())
            .map(str::trim)
            .filter(|value| !value.is_empty())
        && let Ok(addr) = cf.parse::<IpAddr>()
    {
        return unmap(addr).to_string();
    }
    if !is_ip_in_prefixes(remote_ip, trusted) {
        return remote_ip.to_string();
    }
    let chain = headers
        .get_all("x-forwarded-for")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .collect::<Vec<_>>()
        .join(",");
    for raw in chain
        .split(',')
        .rev()
        .map(str::trim)
        .filter(|raw| !raw.is_empty())
    {
        let Ok(addr) = raw.parse::<IpAddr>() else {
            return remote_ip.to_string();
        };
        let addr = unmap(addr);
        if !is_ip_in_prefixes(addr, trusted) {
            return addr.to_string();
        }
    }
    remote_ip.to_string()
}

fn env_true(name: &str) -> bool {
    std::env::var(name).is_ok_and(|value| value.trim().eq_ignore_ascii_case("true"))
}

/// Buckets login attempts and blocked-IP checks. The stamped `x-9r-real-ip` is trusted only with
/// the per-process peer proof; `TRUSTED_PROXIES` / `TRUST_PROXY` name the proxies whose forwarded
/// headers count. By default those are on this machine, as in Busbar 1.x: the built-in tunnels dial
/// from loopback, and with one address for all visitors any of them could lock the owner out.
pub fn login_client_ip_for(remote_addr: &str, headers: &HeaderMap) -> String {
    if let Ok(token) = std::env::var("NINEROUTER_PEER_TOKEN")
        && !token.is_empty()
    {
        let presented = headers
            .get("x-9r-peer-token")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default();
        if subtle::ConstantTimeEq::ct_eq(presented.as_bytes(), token.as_bytes()).into()
            && let Some(ip) = headers
                .get("x-9r-real-ip")
                .and_then(|value| value.to_str().ok())
                .map(str::trim)
                .filter(|value| !value.is_empty())
        {
            return ip.to_owned();
        }
    }
    let trusted = match std::env::var("TRUSTED_PROXIES") {
        Ok(raw) if !raw.trim().is_empty() => parse_cidr_list(&raw),
        _ if env_true("TRUST_PROXY") => default_trusted_proxies(),
        _ => parse_cidr_list("127.0.0.0/8,::1/128"),
    };
    let trust_cloudflare = env_true("TRUST_CLOUDFLARE") || env_true("TRUST_PROXY");
    let ip = resolve_client_ip(
        remote_addr,
        headers,
        &trusted,
        trust_cloudflare,
        &default_cloudflare_cidrs(),
    );
    if ip.is_empty() {
        "unknown".to_owned()
    } else {
        ip
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.append(
                axum::http::HeaderName::from_bytes(name.as_bytes()).unwrap(),
                value.parse().unwrap(),
            );
        }
        map
    }

    #[test]
    fn untrusted_peer_ignores_forwarded_headers() {
        let map = headers(&[
            ("x-forwarded-for", "9.9.9.9"),
            ("cf-connecting-ip", "8.8.8.8"),
        ]);
        assert_eq!(
            resolve_client_ip(
                "203.0.113.5:4000",
                &map,
                &[],
                true,
                &default_cloudflare_cidrs()
            ),
            "203.0.113.5"
        );
    }

    #[test]
    fn visitors_of_a_tunnel_on_this_machine_are_told_apart() {
        // A visitor can only prepend: the tunnel adds the address it saw at the end.
        let map = headers(&[("x-forwarded-for", "1.1.1.1, 203.0.113.9")]);
        assert_eq!(login_client_ip_for("127.0.0.1:4000", &map), "203.0.113.9");
        assert_eq!(login_client_ip_for("[::1]:4000", &map), "203.0.113.9");
        assert_eq!(
            login_client_ip_for("127.0.0.1:4000", &HeaderMap::new()),
            "127.0.0.1"
        );
        for peer in ["198.51.100.7:4000", "192.168.1.20:4000"] {
            assert_eq!(
                login_client_ip_for(peer, &map),
                peer.split(':').next().unwrap()
            );
        }
    }

    #[test]
    fn trusted_peer_walks_forwarded_chain_right_to_left() {
        let map = headers(&[("x-forwarded-for", "9.9.9.9, 10.1.1.1, 192.168.0.4")]);
        let trusted = default_trusted_proxies();
        assert_eq!(
            resolve_client_ip("10.0.0.1:1", &map, &trusted, false, &[]),
            "9.9.9.9"
        );
        let bad = headers(&[("x-forwarded-for", "9.9.9.9, nonsense")]);
        assert_eq!(
            resolve_client_ip("10.0.0.1:1", &bad, &trusted, false, &[]),
            "10.0.0.1"
        );
    }

    #[test]
    fn cloudflare_header_needs_a_cloudflare_peer() {
        let map = headers(&[("cf-connecting-ip", "198.51.100.9")]);
        let cf = default_cloudflare_cidrs();
        assert_eq!(
            resolve_client_ip("173.245.48.9:1", &map, &[], true, &cf),
            "198.51.100.9"
        );
        assert_eq!(
            resolve_client_ip("1.2.3.4:1", &map, &[], true, &cf),
            "1.2.3.4"
        );
    }

    #[test]
    fn ipv6_and_mapped_peers_are_normalised() {
        assert_eq!(
            resolve_client_ip("[::ffff:203.0.113.5]:9", &HeaderMap::new(), &[], false, &[]),
            "203.0.113.5"
        );
        assert_eq!(
            resolve_client_ip("", &HeaderMap::new(), &[], false, &[]),
            ""
        );
        assert_eq!(parse_cidr_list("10.0.0.0/8, 1.2.3.4 ,bogus").len(), 2);
    }
}
