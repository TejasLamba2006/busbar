//! SSRF guard for the media lane: the socket-level check judges the address
//! that is actually dialled (DNS-pinned: the resolver that vets the answer is
//! the one whose answer the connection uses), the URL-level check judges
//! literal hosts, well-known internal names and redirect hops.

use std::{
    net::{IpAddr, SocketAddr},
    sync::{Arc, LazyLock},
    time::Duration,
};

use busbar_resilience::netguard::{is_private_ip, parse_ip};
use reqwest::dns::{Addrs, Name, Resolve, Resolving};

/// Error text the dial guard raises (`proxy.ErrSSRFBlocked` in the reference).
pub(crate) const SSRF_BLOCKED: &str = "request to private/reserved IP blocked by SSRF protection";
const MAX_REDIRECT_HOPS: usize = 10;
const BLOCKED_NAMES: [&str; 3] = ["localhost", "ip6-localhost", "ip6-loopback"];
const BLOCKED_SUFFIXES: [&str; 3] = [".internal", ".local", ".localhost"];

/// `ALLOW_PRIVATE_NETWORKING`: defaults to on (self-hosted and LAN providers
/// are a normal deployment); an unparseable value fails closed.
pub(crate) fn private_networking_allowed() -> bool {
    #[cfg(test)]
    if let Some(forced) = test_override::get() {
        return forced;
    }
    match std::env::var("ALLOW_PRIVATE_NETWORKING") {
        Err(std::env::VarError::NotPresent) => true,
        Err(std::env::VarError::NotUnicode(_)) => false,
        Ok(value) => matches!(value.trim(), "1" | "t" | "T" | "TRUE" | "true" | "True"),
    }
}

/// Per-thread stand-in for `t.Setenv("ALLOW_PRIVATE_NETWORKING", ...)`: tests run in
/// parallel and `std::env::set_var` is unsound, but each test's handler future runs
/// on the test's own thread.
#[cfg(test)]
pub(crate) mod test_override {
    use std::cell::Cell;

    thread_local! {
        static FORCED: Cell<Option<bool>> = const { Cell::new(None) };
    }

    pub(crate) fn get() -> Option<bool> {
        FORCED.with(Cell::get)
    }

    pub(crate) struct Restore(Option<bool>);

    impl Drop for Restore {
        fn drop(&mut self) {
            FORCED.with(|forced| forced.set(self.0));
        }
    }

    /// Forces the switch until the returned guard drops.
    pub(crate) fn force(allowed: bool) -> Restore {
        Restore(FORCED.with(|forced| forced.replace(Some(allowed))))
    }
}

/// How far a request may reach on the network.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reach {
    Public,
    Loopback,
    Private,
}

impl Reach {
    /// The process-wide switch and the per-connection opt-in both open private
    /// space; a local-by-design provider (ollama) may dial its own loopback.
    pub(crate) fn for_connection(allow_private: bool, local_by_design: bool) -> Self {
        if allow_private || private_networking_allowed() {
            Self::Private
        } else if local_by_design {
            Self::Loopback
        } else {
            Self::Public
        }
    }

    pub(crate) fn admits(self, ip: IpAddr) -> bool {
        match self {
            Self::Private => true,
            Self::Loopback => ip.to_canonical().is_loopback() || !is_private_ip(ip),
            Self::Public => !is_private_ip(ip),
        }
    }
}

struct GuardedResolver(Reach);

impl Resolve for GuardedResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let reach = self.0;
        let host = name.as_str().to_owned();
        Box::pin(async move {
            let found: Vec<SocketAddr> =
                tokio::net::lookup_host((host.as_str(), 0)).await?.collect();
            let allowed: Vec<SocketAddr> = found
                .into_iter()
                .filter(|address| reach.admits(address.ip()))
                .collect();
            if allowed.is_empty() {
                return Err(std::io::Error::other(SSRF_BLOCKED).into());
            }
            Ok(Box::new(allowed.into_iter()) as Addrs)
        })
    }
}

fn build_client(reach: Reach) -> reqwest::Client {
    let builder = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(30))
        .read_timeout(Duration::from_secs(120))
        .redirect(redirect_policy());
    let builder = if reach == Reach::Private {
        builder
    } else {
        builder.dns_resolver(Arc::new(GuardedResolver(reach)))
    };
    // The setting is read per request and a connection's own proxy builds its own client, so it wins.
    busbar_executor::egress::with_outbound_proxy(builder)
        .build()
        .unwrap_or_default()
}

static PUBLIC_CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| build_client(Reach::Public));
static LOOPBACK_CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| build_client(Reach::Loopback));
static PRIVATE_CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| build_client(Reach::Private));

/// Shared client whose connections are vetted at dial time for `reach`.
pub(crate) fn client(reach: Reach) -> reqwest::Client {
    match reach {
        Reach::Public => PUBLIC_CLIENT.clone(),
        Reach::Loopback => LOOPBACK_CLIENT.clone(),
        Reach::Private => PRIVATE_CLIENT.clone(),
    }
}

/// Literal IP hosts never reach the resolver, so they are judged here.
pub(crate) fn check_literal_host(url: &url::Url, reach: Reach) -> Result<(), String> {
    let Some(host) = url.host_str() else {
        return Err("URL host is missing".into());
    };
    match parse_ip(host.trim_matches(['[', ']'])) {
        Some(ip) if !reach.admits(ip) => Err(SSRF_BLOCKED.into()),
        _ => Ok(()),
    }
}

fn blocked_name(host: &str) -> bool {
    BLOCKED_NAMES.contains(&host) || BLOCKED_SUFFIXES.iter().any(|suffix| host.ends_with(suffix))
}

/// Static part of `AssertPublicURL`: scheme, empty host, internal names and
/// literal private addresses.
fn assert_public_static(raw: &str) -> Result<(url::Url, String), String> {
    let url = url::Url::parse(raw).map_err(|error| format!("invalid URL: {error}"))?;
    let host = url
        .host_str()
        .map(crate::handlerutil::ssrf::normalize_host)
        .filter(|host| !host.is_empty())
        .ok_or("blocked URL: empty host")?;
    if blocked_name(&host) || crate::handlerutil::ssrf::is_blocked_host(&host) {
        return Err("blocked URL: internal host".into());
    }
    if let Some(ip) = parse_ip(host.trim_matches(['[', ']'])) {
        return if is_private_ip(ip) {
            Err("blocked URL: internal host".into())
        } else {
            Ok((url, String::new()))
        };
    }
    Ok((url, host))
}

const RESOLVED_INTERNAL: &str = "blocked URL: hostname resolves to an internal host";

/// `AssertPublicURL`: refuses internal names, private literals and hostnames
/// that resolve to private space. Resolution failure is not an SSRF signal.
pub(crate) async fn assert_public_url(raw: &str) -> Result<(), String> {
    let (_, host) = assert_public_static(raw)?;
    if host.is_empty() {
        return Ok(());
    }
    let private = tokio::net::lookup_host((host.as_str(), 0))
        .await
        .is_ok_and(|mut found| found.any(|address| is_private_ip(address.ip())));
    if private {
        Err(RESOLVED_INTERNAL.into())
    } else {
        Ok(())
    }
}

/// Redirect policy for every media client: each hop must be a public URL; the
/// stdlib ceiling of ten hops is kept.
fn redirect_policy() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= MAX_REDIRECT_HOPS {
            return attempt.error(format!("stopped after {MAX_REDIRECT_HOPS} redirects"));
        }
        let target = attempt.url().to_string();
        let verdict = match assert_public_static(&target) {
            // Names are vetted by the dial guard; the pre-flight lookup only
            // matters while that guard is off (the default), so do it inline.
            Ok((_, host)) if !host.is_empty() => resolves_private(&host),
            Ok(_) => Ok(()),
            Err(error) => Err(error),
        };
        match verdict {
            Ok(()) => attempt.follow(),
            Err(error) => attempt.error(format!("redirect refused: {target}: {error}")),
        }
    })
}

fn resolves_private(host: &str) -> Result<(), String> {
    use std::net::ToSocketAddrs;
    let lookup = || (host, 0).to_socket_addrs();
    let found = match tokio::runtime::Handle::try_current() {
        Ok(handle) if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(lookup)
        }
        _ => lookup(),
    };
    let private = found.is_ok_and(|mut found| found.any(|address| is_private_ip(address.ip())));
    if private {
        Err(RESOLVED_INTERNAL.into())
    } else {
        Ok(())
    }
}

#[cfg(test)]
#[path = "guard_test.rs"]
mod guard_test;
