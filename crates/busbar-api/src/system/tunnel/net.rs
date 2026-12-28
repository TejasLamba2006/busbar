//! Name resolution that survives a stale OS resolver (Go `healthcheck.go` DNS half).
//!
//! The OS negative cache holds an NXDOMAIN for a freshly minted `*.trycloudflare.com`
//! host, so a tunnel that is up reads as unreachable. Public resolvers are asked first and
//! the OS resolver last; the HTTP clients dial through the same path.

use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::Arc,
    time::Duration,
};

use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use tokio::net::UdpSocket;

pub const PUBLIC_DNS_SERVERS: [&str; 3] = ["1.1.1.1:53", "1.0.0.1:53", "8.8.8.8:53"];
const DNS_TIMEOUT: Duration = Duration::from_secs(2);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug)]
pub struct Dns {
    /// `host:port` of resolvers queried before the OS one.
    pub servers: Vec<String>,
    /// Ask the OS resolver when no public server answered.
    pub os_fallback: bool,
}

impl Default for Dns {
    fn default() -> Self {
        Self {
            servers: PUBLIC_DNS_SERVERS.iter().map(|s| (*s).to_owned()).collect(),
            os_fallback: true,
        }
    }
}

impl Dns {
    /// Whether `host` resolves, trying the public resolvers first.
    pub async fn resolves(&self, host: &str) -> bool {
        !self.host_addrs(host).await.is_empty()
    }

    pub async fn host_addrs(&self, host: &str) -> Vec<IpAddr> {
        if let Ok(ip) = host.parse::<IpAddr>() {
            return vec![ip];
        }
        for server in &self.servers {
            let addrs = lookup_via_server(server, host).await;
            if !addrs.is_empty() {
                return addrs;
            }
        }
        if self.os_fallback {
            return lookup_os(host).await;
        }
        Vec::new()
    }
}

/// The OS resolver, bounded so a missing `/etc/resolv.conf` cannot hang a probe.
pub async fn lookup_os(host: &str) -> Vec<IpAddr> {
    match tokio::time::timeout(DNS_TIMEOUT, tokio::net::lookup_host((host, 0))).await {
        Ok(Ok(addrs)) => addrs.map(|a| a.ip()).collect(),
        _ => Vec::new(),
    }
}

async fn lookup_via_server(server: &str, host: &str) -> Vec<IpAddr> {
    let Ok(server) = server.parse::<SocketAddr>() else {
        return Vec::new();
    };
    let (a, aaaa) = tokio::join!(query(server, host, 1), query(server, host, 28));
    let mut addrs = a.unwrap_or_default();
    addrs.extend(aaaa.unwrap_or_default());
    addrs
}

async fn query(server: SocketAddr, host: &str, qtype: u16) -> Option<Vec<IpAddr>> {
    tokio::time::timeout(DNS_TIMEOUT, async {
        let bind: SocketAddr = if server.is_ipv4() {
            (Ipv4Addr::UNSPECIFIED, 0).into()
        } else {
            (Ipv6Addr::UNSPECIFIED, 0).into()
        };
        let socket = UdpSocket::bind(bind).await.ok()?;
        socket.connect(server).await.ok()?;
        let id: u16 = rand::random();
        socket.send(&build_query(id, host, qtype)?).await.ok()?;
        let mut buf = [0u8; 1500];
        loop {
            let n = socket.recv(&mut buf).await.ok()?;
            if n >= 2 && u16::from_be_bytes([buf[0], buf[1]]) == id {
                return parse_answers(&buf[..n]);
            }
        }
    })
    .await
    .ok()
    .flatten()
}

fn build_query(id: u16, host: &str, qtype: u16) -> Option<Vec<u8>> {
    let mut msg = Vec::with_capacity(32 + host.len());
    msg.extend_from_slice(&id.to_be_bytes());
    msg.extend_from_slice(&[0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0]); // RD, one question
    for label in host.trim_end_matches('.').split('.') {
        if label.is_empty() || label.len() > 63 {
            return None;
        }
        msg.push(u8::try_from(label.len()).ok()?);
        msg.extend_from_slice(label.as_bytes());
    }
    msg.push(0);
    msg.extend_from_slice(&qtype.to_be_bytes());
    msg.extend_from_slice(&1u16.to_be_bytes()); // IN
    Some(msg)
}

fn skip_name(msg: &[u8], mut pos: usize) -> Option<usize> {
    loop {
        let len = *msg.get(pos)?;
        if len & 0xc0 == 0xc0 {
            return Some(pos + 2);
        }
        pos += 1;
        if len == 0 {
            return Some(pos);
        }
        pos += usize::from(len);
    }
}

/// Collects the A and AAAA records of a reply; any other rcode than NOERROR yields nothing.
fn parse_answers(msg: &[u8]) -> Option<Vec<IpAddr>> {
    if msg.len() < 12 || msg[3] & 0x0f != 0 {
        return Some(Vec::new());
    }
    let questions = usize::from(u16::from_be_bytes([msg[4], msg[5]]));
    let answers = usize::from(u16::from_be_bytes([msg[6], msg[7]]));
    let mut pos = 12;
    for _ in 0..questions {
        pos = skip_name(msg, pos)? + 4;
    }
    let mut out = Vec::new();
    for _ in 0..answers {
        pos = skip_name(msg, pos)?;
        let header = msg.get(pos..pos + 10)?;
        let rtype = u16::from_be_bytes([header[0], header[1]]);
        let rdlen = usize::from(u16::from_be_bytes([header[8], header[9]]));
        pos += 10;
        let rdata = msg.get(pos..pos + rdlen)?;
        pos += rdlen;
        match (rtype, rdata.len()) {
            (1, 4) => out.push(IpAddr::V4(Ipv4Addr::new(
                rdata[0], rdata[1], rdata[2], rdata[3],
            ))),
            (28, 16) => {
                let octets: [u8; 16] = rdata.try_into().ok()?;
                out.push(IpAddr::V6(Ipv6Addr::from(octets)));
            }
            _ => {}
        }
    }
    Some(out)
}

struct PublicDnsResolver(Arc<Dns>);

impl Resolve for PublicDnsResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let dns = self.0.clone();
        let host = name.as_str().to_owned();
        Box::pin(async move {
            let addrs = if host.eq_ignore_ascii_case("localhost") {
                lookup_os(&host).await
            } else {
                dns.host_addrs(&host).await
            };
            if addrs.is_empty() {
                return Err::<Addrs, Box<dyn std::error::Error + Send + Sync>>(
                    format!("no addresses for {host}").into(),
                );
            }
            let addrs: Addrs = Box::new(
                addrs
                    .into_iter()
                    .map(|ip| SocketAddr::new(ip, 0))
                    .collect::<Vec<_>>()
                    .into_iter(),
            );
            Ok(addrs)
        })
    }
}

/// An HTTP client that resolves through [`Dns`], so probes and worker registration keep
/// working when the process resolver is unconfigured or holds a stale negative entry.
pub fn http_client(dns: &Arc<Dns>, timeout: Duration) -> reqwest::Client {
    reqwest::Client::builder()
        .dns_resolver(Arc::new(PublicDnsResolver(dns.clone())))
        .connect_timeout(CONNECT_TIMEOUT)
        .tcp_keepalive(Duration::from_secs(30))
        .timeout(timeout)
        .build()
        .expect("static client configuration is valid")
}
