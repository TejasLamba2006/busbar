use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

use busbar_resilience::netguard::{Resolver, validate_url};
use reqwest::{Client, Proxy};
use tokio::net::lookup_host;

use busbar_policy::constants::{
    DEFAULT_CONNECT_TIMEOUT, DEFAULT_RESPONSE_HEADER_TIMEOUT, EnvLookup, TlsCurve,
    resolve_minimax_code_response_header_timeout_with, resolve_response_header_timeout_with,
    tls_curve_preferences,
};
use rustls::crypto::{CryptoProvider, SupportedKxGroup, aws_lc_rs};

/// Busbar drops an idle pooled connection after 4 s, before an edge does it silently.
const BUSBAR_IDLE_TIMEOUT: Duration = Duration::from_secs(4);

fn transport_settings() -> busbar_policy::constants::TransportSettings {
    let mut settings = busbar_policy::constants::HttpTransportConfig::from_env().new_transport();
    if std::env::var_os("FETCH_KEEPALIVE_TIMEOUT_MS").is_none() {
        settings.idle_conn_timeout = BUSBAR_IDLE_TIMEOUT;
    }
    settings
}

/// Go `DefaultHTTPTransportConfig.NewTransport().ResponseHeaderTimeout`: the shared wait for
/// upstream response headers, `FETCH_CONNECT_TIMEOUT_MS` over the 2 minute default.
pub(crate) fn response_header_timeout() -> Duration {
    response_header_timeout_with(&|name| std::env::var(name).unwrap_or_default())
}

fn response_header_timeout_with(env: EnvLookup) -> Duration {
    resolve_response_header_timeout_with(env).unwrap_or(DEFAULT_RESPONSE_HEADER_TIMEOUT)
}

/// Go `minimaxCodeClient`: both MiniMax Code regions get their own response-header wait
/// (`MINIMAX_CODE_RESPONSE_HEADERS_TIMEOUT_MS`), every other provider keeps the shared one.
pub(crate) fn response_header_timeout_for(provider: &str) -> Duration {
    response_header_timeout_for_with(provider, &|name| std::env::var(name).unwrap_or_default())
}

fn response_header_timeout_for_with(provider: &str, env: EnvLookup) -> Duration {
    if matches!(provider, "minimax-code" | "minimax-code-global") {
        resolve_minimax_code_response_header_timeout_with(env)
            .unwrap_or(DEFAULT_RESPONSE_HEADER_TIMEOUT)
    } else {
        response_header_timeout_with(env)
    }
}

fn kx_group(curve: TlsCurve) -> Option<&'static dyn SupportedKxGroup> {
    use aws_lc_rs::kx_group;
    Some(match curve {
        TlsCurve::X25519 => kx_group::X25519,
        TlsCurve::P256 => kx_group::SECP256R1,
        TlsCurve::P384 => kx_group::SECP384R1,
        TlsCurve::X25519MlKem768 => kx_group::X25519MLKEM768,
        // rustls has no P-521 group; the remaining names still apply.
        TlsCurve::P521 => return None,
    })
}

/// Go `TLSCurvePreferences` on the outbound transport: the process-wide rustls provider offers
/// X25519:P-256:P-384 (or `NINEROUTER_TLS_ECDH_CURVE`) instead of leading with the PQ hybrid that
/// some ISP DPI resets. Installed once, before the first client is built.
fn install_tls_curves() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let groups: Vec<_> = tls_curve_preferences().into_iter().filter_map(kx_group).collect();
        if groups.is_empty() {
            return;
        }
        let mut provider = aws_lc_rs::default_provider();
        provider.kx_groups = groups;
        // Err means the embedder already installed a provider; theirs wins.
        let _ = CryptoProvider::install_default(provider);
    });
}

fn should_proxy_with_env(
    name: &str,
    target_url: &str,
    no_proxy: &str,
    proxy: Option<&str>,
) -> bool {
    !should_bypass_no_proxy(target_url, no_proxy)
        && ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy"]
            .iter()
            .any(|candidate| {
                candidate.eq_ignore_ascii_case(name)
                    && proxy.is_some_and(|value| !value.trim().is_empty())
            })
}

fn should_bypass_no_proxy(target_url: &str, no_proxy: &str) -> bool {
    let Ok(target) = url::Url::parse(target_url) else {
        return false;
    };
    let host = target.host_str().unwrap_or_default().to_ascii_lowercase();
    no_proxy
        .split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .any(|entry| {
            let entry = entry.to_ascii_lowercase();
            if entry == "*" {
                return true;
            }
            let domain = entry.strip_prefix('.').unwrap_or(&entry);
            host == domain || host.ends_with(&format!(".{domain}"))
        })
}

/// The TLS profile of a client that dials IPv4 only. Go's `opencodeStealthDialer` refuses `tcp6`
/// at connect time, so a name with both families is reached over its A records; a name with only
/// AAAA records fails.
pub(crate) const IPV4_ONLY_PROFILE: &str = "rustls-ipv4";

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ClientKey {
    proxy_url: Option<String>,
    tls_profile: String,
    ambient_proxy: Option<String>,
    host: String,
    /// Part of the key: a client that may dial private addresses is never lent to a request that may not.
    allow_private: bool,
    insecure: bool,
    ambient: bool,
    follow_redirects: bool,
}

/// How long a client nobody asks for stays: far longer than its idle connections do.
const UNUSED_CLIENT_LIFE: Duration = Duration::from_secs(10 * 60);

/// The last validated addresses of the host a client serves. The client dials these and nothing
/// else for that host, so a name cannot change between the check and the dial.
struct Pinned {
    host: String,
    addresses: parking_lot::Mutex<Vec<IpAddr>>,
}

impl reqwest::dns::Resolve for Pinned {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let pinned = if name.as_str().eq_ignore_ascii_case(&self.host) {
            self.addresses.lock().clone()
        } else {
            Vec::new()
        };
        Box::pin(async move {
            // A proxy, a redirect to another host, or a target its proxy resolves.
            let addresses: Vec<SocketAddr> = if pinned.is_empty() {
                lookup_host((name.as_str(), 0)).await?.collect()
            } else {
                pinned.into_iter().map(|address| SocketAddr::new(address, 0)).collect()
            };
            Ok(Box::new(addresses.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

struct PooledClient {
    client: Arc<Client>,
    pinned: Arc<Pinned>,
    used: Instant,
}

/// Lets go of the clients nobody asked for lately. A request still running on one keeps its connection.
fn drop_unused(clients: &mut HashMap<ClientKey, PooledClient>, now: Instant) {
    clients.retain(|_, pooled| now.saturating_duration_since(pooled.used) < UNUSED_CLIENT_LIFE);
}

/// Reuses rustls clients by egress proxy, TLS profile and host. The addresses of a host are not
/// part of the key: many names answer with other addresses, or another order, on every lookup.
#[derive(Default)]
pub struct HttpPool {
    clients: parking_lot::Mutex<HashMap<ClientKey, PooledClient>>,
}

/// Environment lookup, injectable so proxy resolution can be tested without mutating the process.
pub(crate) type Env<'a> = &'a (dyn Fn(&str) -> Option<String> + Send + Sync);

pub(crate) fn process_env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// The proxy the environment installs for `target_url`, or `None` when it dials direct.
/// `NO_PROXY` is applied to the target, so an environment that only excludes internal targets
/// still proxies a public host.
pub(crate) fn ambient_proxy(target_url: &str, env: Env) -> Option<String> {
    let no_proxy = no_proxy_list(env);
    ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy"]
        .into_iter()
        .find_map(|name| {
            let proxy = env(name);
            should_proxy_with_env(name, target_url, &no_proxy, proxy.as_deref())
                .then_some(proxy)
                .flatten()
        })
}

/// What reqwest itself reads from the environment, for clients whose custom proxy rule turns that
/// off: [`ambient_proxy`] and then `ALL_PROXY`.
pub(crate) fn system_proxy(target_url: &str, env: Env) -> Option<String> {
    ambient_proxy(target_url, env).or_else(|| {
        env("ALL_PROXY")
            .or_else(|| env("all_proxy"))
            .filter(|proxy| {
                !proxy.trim().is_empty() && !should_bypass_no_proxy(target_url, &no_proxy_list(env))
            })
    })
}

/// The `NO_PROXY` list in force: Busbar's `outboundNoProxy` setting replaces the environment's.
fn no_proxy_list(env: Env) -> String {
    busbar_core::outbound_proxy::current()
        .filter(|setting| !setting.no_proxy.is_empty())
        .map(|setting| setting.no_proxy.clone())
        .or_else(|| env("NO_PROXY"))
        .or_else(|| env("no_proxy"))
        .unwrap_or_default()
}

/// The proxy Busbar's `outboundProxyUrl` setting puts `target_url` behind, `None` when the
/// setting is off, names no URL, or excludes the target. It replaces the environment's proxy,
/// and a URL that cannot be dialed is an error: the request must not leave the host direct.
pub(crate) fn global_proxy(target_url: &str, env: Env) -> busbar_core::Result<Option<String>> {
    let Some(setting) = busbar_core::outbound_proxy::current().filter(|setting| !setting.url.is_empty())
    else {
        return Ok(None);
    };
    if should_bypass_no_proxy(target_url, &no_proxy_list(env)) {
        return Ok(None);
    }
    if !crate::egress::proxy_url_dialable(&setting.url) {
        return Err(busbar_core::Error::Transport(
            "outbound proxy setting is not a usable proxy URL (http, https, socks5 or socks5h); \
             refusing to send the request direct"
                .into(),
        ));
    }
    Ok(Some(setting.url.clone()))
}

/// Everything that decides which reqwest client serves a request.
#[derive(Clone)]
pub(crate) struct ClientSpec<'a> {
    pub proxy_url: Option<&'a str>,
    pub tls_profile: &'a str,
    pub target_url: &'a str,
    pub allow_private: bool,
    /// Honour `HTTP(S)_PROXY`; off for the direct replay that exists to escape one.
    pub ambient: bool,
    /// Skip certificate verification (the corporate-middlebox retry).
    pub insecure: bool,
    pub follow_redirects: bool,
}

impl HttpPool {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn client(
        &self,
        proxy_url: Option<&str>,
        tls_profile: &str,
        target_url: &str,
        allow_private: bool,
    ) -> busbar_core::Result<Arc<Client>> {
        self.client_with(
            &ClientSpec {
                proxy_url,
                tls_profile,
                target_url,
                allow_private,
                ambient: true,
                insecure: false,
                follow_redirects: true,
            },
            &process_env,
        )
        .await
    }

    /// Go `relayClient`: the connection's client with its edge relay, if any, around it. A relayed
    /// request dials the relay, so the relay is the host that is validated and pinned.
    pub async fn egress_client(
        &self,
        proxy_url: Option<&str>,
        tls_profile: &str,
        target_url: &str,
        conn_data: &serde_json::Map<String, serde_json::Value>,
    ) -> busbar_core::Result<crate::relay::EgressClient> {
        let relay = crate::relay::relay_of(conn_data);
        let client = self
            .client(
                proxy_url,
                tls_profile,
                relay.unwrap_or(target_url),
                crate::ssrf::private_networking_allowed(conn_data),
            )
            .await?;
        Ok(crate::relay::EgressClient::new(
            (*client).clone(),
            relay.map(str::to_owned),
        ))
    }

    /// A direct client that hands a redirect back instead of carrying the credential along.
    pub async fn client_without_redirects(
        &self,
        target_url: &str,
        allow_private: bool,
    ) -> busbar_core::Result<Arc<Client>> {
        self.client_with(
            &ClientSpec {
                proxy_url: None,
                tls_profile: "",
                target_url,
                allow_private,
                ambient: true,
                insecure: false,
                follow_redirects: false,
            },
            &process_env,
        )
        .await
    }

    pub(crate) async fn client_with(
        &self,
        spec: &ClientSpec<'_>,
        env: Env<'_>,
    ) -> busbar_core::Result<Arc<Client>> {
        let allow_private = spec.allow_private || crate::ssrf::global_private_networking_allowed();
        // A proxy that is not dialable is ignored, falling back to the ambient path.
        let proxy_url = spec
            .proxy_url
            .map(str::trim)
            .filter(|url| !url.is_empty() && crate::egress::proxy_url_dialable(url));
        // The setting sits between the connection's own proxy and the environment's.
        let global = if proxy_url.is_none() && spec.ambient {
            global_proxy(spec.target_url, env)?
        } else {
            None
        };
        let proxy_url = proxy_url.or(global.as_deref());
        let ambient_proxy = if proxy_url.is_none() && spec.ambient {
            ambient_proxy(spec.target_url, env)
        } else {
            None
        };
        // A proxied request never dials the target itself, so its name is not resolved here:
        // the proxy resolves it (a sandbox may have no DNS of its own).
        let via_proxy = proxy_url.is_some() || ambient_proxy.is_some();
        let (host, mut addresses) = self
            .validated_target(spec.target_url, allow_private, via_proxy)
            .await?;
        if spec.tls_profile == IPV4_ONLY_PROFILE && !addresses.is_empty() {
            addresses.retain(IpAddr::is_ipv4);
            if addresses.is_empty() {
                return Err(busbar_core::Error::Transport(format!("dial {host}: no IPv4 address")));
            }
        }
        let key = ClientKey {
            proxy_url: proxy_url.map(str::to_owned),
            tls_profile: spec.tls_profile.to_owned(),
            ambient_proxy: ambient_proxy.clone(),
            host,
            allow_private,
            insecure: spec.insecure,
            ambient: spec.ambient,
            follow_redirects: spec.follow_redirects,
        };
        self.client_for(key, addresses)
    }

    /// The one client of `key`, dialing `addresses` from now on.
    fn client_for(&self, key: ClientKey, addresses: Vec<IpAddr>) -> busbar_core::Result<Arc<Client>> {
        if let Some(pooled) = self.clients.lock().get_mut(&key) {
            pooled.used = Instant::now();
            *pooled.pinned.addresses.lock() = addresses;
            return Ok(pooled.client.clone());
        }
        install_tls_curves();
        let settings = transport_settings();
        let pinned = Arc::new(Pinned {
            host: key.host.clone(),
            addresses: parking_lot::Mutex::new(addresses),
        });
        let mut builder = Client::builder()
            .dns_resolver(pinned.clone())
            .connect_timeout(DEFAULT_CONNECT_TIMEOUT)
            .pool_idle_timeout(settings.idle_conn_timeout)
            .read_timeout(settings.response_header_timeout)
            .http2_keep_alive_interval(settings.http2_ping.map(|ping| ping.send_ping_timeout))
            .http2_keep_alive_timeout(settings.http2_ping.map_or(Duration::ZERO, |ping| ping.ping_timeout))
            .gzip(true)
            .brotli(true)
            .danger_accept_invalid_certs(key.insecure);
        if !key.follow_redirects {
            builder = builder.redirect(reqwest::redirect::Policy::none());
        }
        if !key.ambient && key.proxy_url.is_none() {
            builder = builder.no_proxy();
        }
        if let Some(ambient_proxy) = &key.ambient_proxy {
            builder = builder.proxy(Proxy::all(ambient_proxy).map_err(|error| {
                busbar_core::Error::Transport(format!("invalid environment proxy: {error}"))
            })?);
        }
        if let Some(url) = &key.proxy_url {
            let proxy = Proxy::all(url)
                .map_err(|e| busbar_core::Error::Transport(format!("invalid egress proxy: {e}")))?;
            builder = builder.proxy(proxy);
        }
        let client = builder
            .build()
            .map_err(|e| busbar_core::Error::Transport(e.to_string()))?;
        let mut clients = self.clients.lock();
        let now = Instant::now();
        drop_unused(&mut clients, now);
        let pooled = clients.entry(key).or_insert_with(|| PooledClient {
            client: Arc::new(client),
            pinned,
            used: now,
        });
        Ok(pooled.client.clone())
    }

    /// The guard alone, without the process-wide `ALLOW_PRIVATE_NETWORKING` override.
    #[cfg(test)]
    pub(crate) async fn validate_target_with_private_access(
        &self,
        url: &str,
        allow_private: bool,
    ) -> busbar_core::Result<()> {
        self.validated_target(url, allow_private, false)
            .await
            .map(|_| ())
    }

    pub(crate) async fn validated_target(
        &self,
        url: &str,
        allow_private: bool,
        via_proxy: bool,
    ) -> busbar_core::Result<(String, Vec<IpAddr>)> {
        let parsed = url::Url::parse(url).map_err(|e| busbar_core::Error::Transport(e.to_string()))?;
        // An IPv6 literal arrives bracketed; the guard parses the bare address.
        let host = parsed
            .host_str()
            .ok_or_else(|| busbar_core::Error::Transport("URL host is missing".into()))?
            .trim_matches(['[', ']'])
            .to_owned();
        let literal = busbar_resilience::netguard::parse_ip(&host);
        let addresses: Vec<IpAddr> = match literal {
            Some(ip) => vec![ip],
            None if via_proxy => Vec::new(),
            None => lookup_host((host.as_str(), parsed.port_or_known_default().unwrap_or(443)))
                .await
                .map_err(|e| busbar_core::Error::Transport(format!("resolve upstream: {e}")))?
                .map(|a| a.ip())
                .collect(),
        };
        struct Fixed(Vec<IpAddr>);
        impl Resolver for Fixed {
            fn resolve(&self, _: &str) -> Result<Vec<IpAddr>, String> {
                Ok(self.0.clone())
            }
        }
        let validated = if allow_private {
            if !matches!(parsed.scheme(), "http" | "https") {
                return Err(busbar_core::Error::Transport(
                    "only http and https URLs are allowed".into(),
                ));
            }
            if addresses.is_empty() && !via_proxy {
                return Err(busbar_core::Error::Transport(
                    "URL host resolved to no addresses".into(),
                ));
            }
            parsed
        } else if via_proxy && literal.is_none() {
            // Nothing to resolve: the proxy dials the target.
            if !matches!(parsed.scheme(), "http" | "https") {
                return Err(busbar_core::Error::Transport(
                    "only http and https URLs are allowed".into(),
                ));
            }
            parsed
        } else {
            validate_url(url, &Fixed(addresses.clone())).map_err(busbar_core::Error::Transport)?
        };
        validated
            .port_or_known_default()
            .ok_or_else(|| busbar_core::Error::Transport("URL port is missing".into()))?;
        Ok((host, addresses))
    }
}

static HTTP_POOL: OnceLock<Arc<HttpPool>> = OnceLock::new();

pub fn shared_http_pool() -> Arc<HttpPool> {
    HTTP_POOL.get_or_init(|| Arc::new(HttpPool::new())).clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> String + 'a {
        move |name| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map_or_else(String::new, |(_, value)| (*value).to_owned())
        }
    }

    fn key(allow_private: bool) -> ClientKey {
        ClientKey {
            proxy_url: None,
            tls_profile: "rustls-default".into(),
            ambient_proxy: None,
            host: "upstream.test".into(),
            allow_private,
            insecure: false,
            ambient: false,
            follow_redirects: true,
        }
    }

    #[tokio::test]
    async fn a_host_keeps_one_client_whatever_addresses_its_name_answers_with() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let app = axum::Router::new().route("/", axum::routing::get(|| async { "here" }));
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let pool = HttpPool::new();
        let (a, b): (IpAddr, IpAddr) = ("192.0.2.1".parse().unwrap(), "192.0.2.2".parse().unwrap());
        let first = pool.client_for(key(true), vec![a, b]).unwrap();
        for answer in [vec![b, a], vec![b], vec!["127.0.0.1".parse().unwrap()]] {
            assert!(Arc::ptr_eq(&first, &pool.client_for(key(true), answer).unwrap()));
        }
        assert_eq!(pool.clients.lock().len(), 1);
        // It dials the last answer, and looks other names up as usual (a redirect, a proxy).
        for host in ["upstream.test", "localhost"] {
            let reply = first.get(format!("http://{host}:{port}/")).send().await.unwrap();
            assert_eq!(reply.text().await.unwrap(), "here", "{host}");
        }
    }

    #[test]
    fn a_client_that_may_dial_private_addresses_is_not_shared_with_one_that_may_not() {
        let pool = HttpPool::new();
        let private = pool.client_for(key(true), vec!["10.0.0.1".parse().unwrap()]).unwrap();
        let public = pool.client_for(key(false), vec!["192.0.2.1".parse().unwrap()]).unwrap();
        assert!(!Arc::ptr_eq(&private, &public));
    }

    #[test]
    fn an_unused_client_leaves_the_pool() {
        let pool = HttpPool::new();
        pool.client_for(key(true), Vec::new()).unwrap();
        let mut clients = pool.clients.lock();
        let used = clients[&key(true)].used;
        drop_unused(&mut clients, used + UNUSED_CLIENT_LIFE / 2);
        assert_eq!(clients.len(), 1);
        drop_unused(&mut clients, used + UNUSED_CLIENT_LIFE);
        assert!(clients.is_empty());
    }

    #[test]
    fn minimax_code_lanes_take_their_own_response_header_wait() {
        let both = env(&[
            ("MINIMAX_CODE_RESPONSE_HEADERS_TIMEOUT_MS", "600000"),
            ("FETCH_CONNECT_TIMEOUT_MS", "5000"),
        ]);
        let shared_only = env(&[("FETCH_CONNECT_TIMEOUT_MS", "5000")]);
        for provider in ["minimax-code", "minimax-code-global"] {
            assert_eq!(
                response_header_timeout_for_with(provider, &both),
                Duration::from_secs(600)
            );
            assert_eq!(
                response_header_timeout_for_with(provider, &shared_only),
                Duration::from_secs(5)
            );
        }
        assert_eq!(
            response_header_timeout_for_with("openai", &both),
            Duration::from_secs(5)
        );
        assert_eq!(
            response_header_timeout_for_with("openai", &env(&[])),
            DEFAULT_RESPONSE_HEADER_TIMEOUT
        );
    }

    #[test]
    fn curve_names_map_to_rustls_groups_and_p521_is_dropped() {
        use rustls::NamedGroup;
        let names: Vec<_> = [TlsCurve::X25519, TlsCurve::P521, TlsCurve::P256, TlsCurve::P384]
            .into_iter()
            .filter_map(kx_group)
            .map(|group| group.name())
            .collect();
        assert_eq!(
            names,
            [NamedGroup::X25519, NamedGroup::secp256r1, NamedGroup::secp384r1]
        );
    }

    #[test]
    fn respects_ambient_proxy_for_non_bypassed_host() {
        assert!(should_proxy_with_env(
            "HTTP_PROXY",
            "https://api.openai.com/v1",
            "localhost",
            Some("http://127.0.0.1:3128"),
        ));
        assert!(!should_proxy_with_env(
            "HTTP_PROXY",
            "https://localhost:1234/v1",
            "localhost",
            Some("http://127.0.0.1:3128"),
        ));
    }

    #[test]
    fn no_proxy_bypass_matching() {
        for (target, no_proxy, expected) in [
            ("https://api.openai.com/v1", "", false),
            ("https://api.openai.com/v1", "*", true),
            ("https://api.openai.com/v1", "api.openai.com", true),
            ("https://api.openai.com/v1", ".openai.com", true),
            ("https://api.openai.com/v1", "openai.com", true),
            ("https://localhost:8080/v1", "localhost,127.0.0.1", true),
            (
                "https://api.anthropic.com/v1",
                "api.openai.com,localhost",
                false,
            ),
            ("https://api.openai.com/v1", " .openai.com ", true),
            ("https://evilopenai.com/v1", ".openai.com", false),
        ] {
            assert_eq!(
                should_bypass_no_proxy(target, no_proxy),
                expected,
                "{target}, {no_proxy}"
            );
        }
    }
}
