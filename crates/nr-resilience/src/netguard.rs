//! SSRF guard for loopback, private and reserved addresses.

use std::{
    net::{IpAddr, Ipv4Addr},
    str::FromStr,
};
use url::Url;

/// Parses IP literal after stripping an IPv6 zone identifier.
pub fn parse_ip(host: &str) -> Option<IpAddr> {
    let host = host.split_once('%').map_or(host, |(address, _)| address);
    IpAddr::from_str(host).ok()
}

fn in_v4(ip: Ipv4Addr, network: Ipv4Addr, prefix: u8) -> bool {
    let mask = if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - prefix)
    };
    u32::from(ip) & mask == u32::from(network) & mask
}

/// Returns whether address is private, loopback, link-local, multicast, unspecified or reserved.
pub fn is_private_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            ip.is_private()
                || ip.is_loopback()
                || ip.is_link_local()
                || ip.is_multicast()
                || ip.is_unspecified()
                || ip.octets()[0] == 0
                || [
                    (100, 64, 10),
                    (192, 0, 24),
                    (198, 18, 15),
                    (192, 88, 24),
                    (198, 51, 24),
                    (203, 0, 24),
                ]
                .iter()
                .any(|&(a, b, prefix)| in_v4(ip, Ipv4Addr::new(a, b, 0, 0), prefix))
        }
        IpAddr::V6(ip) => {
            if let Some(mapped) = ip.to_ipv4_mapped() {
                return is_private_ip(IpAddr::V4(mapped));
            }
            let octets = ip.octets();
            ip.is_loopback()
                || ip.is_unique_local()
                || ip.is_unicast_link_local()
                || ip.is_multicast()
                || ip.is_unspecified()
                || (octets[0] == 0x20
                    && octets[1] == 0x01
                    && octets[2] == 0x0d
                    && octets[3] == 0xb8)
                || (octets[0] == 0x00
                    && octets[1] == 0x64
                    && octets[2] == 0xff
                    && octets[3] == 0x9b
                    && octets[4] == 0
                    && octets[5] == 1)
        }
    }
}

/// Injectable resolver for hostname DNS lookups.
pub trait Resolver {
    /// Resolves host to all addresses used by URL validation.
    fn resolve(&self, host: &str) -> Result<Vec<IpAddr>, String>;
}

/// Rejects non-HTTP(S), unsafe literal, and hostnames resolving to private/reserved addresses.
pub fn validate_url(raw: &str, resolver: &dyn Resolver) -> Result<Url, String> {
    let url = Url::parse(raw).map_err(|error| error.to_string())?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("only http and https URLs are allowed".into());
    }
    let host = url.host_str().ok_or("URL host is missing")?;
    let addresses = match parse_ip(host) {
        Some(ip) => vec![ip],
        None => resolver.resolve(host)?,
    };
    if addresses.is_empty() {
        return Err("URL host resolved to no addresses".into());
    }
    if addresses.into_iter().any(is_private_ip) {
        return Err("request to private/reserved IP blocked by SSRF protection".into());
    }
    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv6Addr;
    struct Fixed(Vec<IpAddr>);
    impl Resolver for Fixed {
        fn resolve(&self, _: &str) -> Result<Vec<IpAddr>, String> {
            Ok(self.0.clone())
        }
    }

    #[test]
    fn private_and_reserved_ranges_match_guard_contract() {
        for raw in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "0.0.0.0",
            "224.0.0.1",
            "100.100.100.200",
            "100.64.0.1",
            "192.0.0.192",
            "198.18.0.1",
            "::1",
            "fe80::1",
            "2001:db8::1",
            "64:ff9b:1::1",
        ] {
            assert!(is_private_ip(raw.parse().unwrap()), "{raw}");
        }
        for raw in [
            "1.1.1.1",
            "8.8.8.8",
            "100.63.255.255",
            "100.128.0.1",
            "2606:4700::1111",
        ] {
            assert!(!is_private_ip(raw.parse().unwrap()), "{raw}");
        }
        assert_eq!(parse_ip("::1%lo"), Some(IpAddr::V6(Ipv6Addr::LOCALHOST)));
        assert!(is_private_ip("::ffff:127.0.0.1".parse().unwrap()));
        assert!(!is_private_ip("64:ff9b::1".parse().unwrap()));
    }

    #[test]
    fn validation_checks_literal_and_every_dns_result() {
        let public = Fixed(vec!["93.184.216.34".parse().unwrap()]);
        assert!(validate_url("https://example.test/path", &public).is_ok());
        assert!(validate_url("http://127.0.0.1", &public).is_err());
        let mixed = Fixed(vec![
            "1.1.1.1".parse().unwrap(),
            "10.0.0.2".parse().unwrap(),
        ]);
        assert!(validate_url("https://mixed.test", &mixed).is_err());
    }
}
