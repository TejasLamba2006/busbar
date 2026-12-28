//! How a connection's request leaves the machine (Go `connections_proxy.go`
//! `getClientForConnection`): its bound proxy pool, a legacy per-connection proxy, an edge relay,
//! or direct. A connection that was meant to be proxied and cannot be is refused instead of
//! answered from the operator's real IP.

use busbar_db::repo::Repo;
use serde_json::{Value, json};

use crate::conn_data::ConnectionData;
use crate::proxy_pool::{ProxyWalk, select_proxy_url};

/// Where the request is dialed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Route {
    Direct,
    /// A CONNECT/SOCKS proxy. `strict` forbids replaying the request direct when it fails.
    Proxy {
        url: String,
        strict: bool,
    },
    /// An edge relay: the real URL travels in `x-relay-target` / `x-relay-path`.
    Relay {
        url: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Egress {
    pub route: Route,
    /// Pool name for the log line, empty for a legacy connection proxy.
    pub pool_name: String,
    /// The pool the request was bound to, after the provider-level pool and any walk were
    /// applied; empty when none.
    pub pool_id: String,
}

/// The path a request left the host by, in a form a usage log line can carry (Go `Egress`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EgressLabel {
    /// `direct`, `http` or `relay`.
    pub kind: &'static str,
    pub pool_id: String,
    pub pool_name: String,
    /// The relay deployment or legacy proxy URL the request was sent through.
    pub target: String,
}

impl EgressLabel {
    /// Short form for a log line: the pool's name, else its id, else the target, else `direct`.
    pub fn log_value(&self) -> String {
        if !self.pool_name.is_empty() {
            log_label(&self.pool_name)
        } else if !self.pool_id.is_empty() {
            self.pool_id.clone()
        } else if !self.target.is_empty() {
            log_label(&self.target)
        } else {
            "direct".into()
        }
    }
}

/// Collapses an operator-supplied name or URL to one line: a newline inside a pool name must not
/// forge extra log entries.
fn log_label(text: &str) -> String {
    text.split(['\n', '\r', '\t'])
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// The pool a request is attributed to and the name the resolver picked up.
pub fn assigned_pool(data: Option<&ConnectionData>) -> (&str, &str) {
    data.map_or(("", ""), |data| {
        (&data.proxy_pool_id, &data.resolved_proxy_pool)
    })
}

/// The pre-pool per-connection proxy, still written by the dashboard: `(enabled, trimmed url)`.
fn legacy_proxy_fields(data: &ConnectionData) -> (bool, &str) {
    let mut enabled = data.connection_proxy_enabled;
    let mut url = data.connection_proxy_url.as_str();
    if !enabled {
        if let Some(on) = data
            .provider_specific_data
            .get("connectionProxyEnabled")
            .and_then(Value::as_bool)
        {
            enabled = on;
        }
        if let Some(text) = data
            .provider_specific_data
            .get("connectionProxyUrl")
            .and_then(Value::as_str)
        {
            url = text;
        }
    }
    let url = url.trim();
    (enabled && !url.is_empty(), url)
}

/// Reports how a request will leave the host from data already resolved for it (Go
/// `resolveEgress`). `relay_url` is the provider config's relay, empty when it has none.
pub fn describe_egress(data: Option<&ConnectionData>, relay_url: &str) -> EgressLabel {
    let (pool_id, pool_name) = assigned_pool(data);
    if !relay_url.is_empty() {
        return EgressLabel {
            kind: "relay",
            pool_id: pool_id.to_owned(),
            pool_name: pool_name.to_owned(),
            target: relay_url.to_owned(),
        };
    }
    let Some(data) = data else {
        return EgressLabel {
            kind: "direct",
            ..EgressLabel::default()
        };
    };
    if !pool_id.is_empty() {
        return EgressLabel {
            kind: "http",
            pool_id: pool_id.to_owned(),
            pool_name: pool_name.to_owned(),
            target: String::new(),
        };
    }
    match legacy_proxy_fields(data) {
        (true, url) => EgressLabel {
            kind: "http",
            target: url.to_owned(),
            ..EgressLabel::default()
        },
        _ => EgressLabel {
            kind: "direct",
            ..EgressLabel::default()
        },
    }
}

/// Why no egress could be resolved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EgressError {
    /// Strict mode and nothing usable to proxy through (`ErrStrictProxyRequired`).
    StrictProxyRequired(String),
    /// The bound pool is missing, inactive, empty or unparseable.
    PoolUnusable(String),
}

impl EgressError {
    pub fn message(&self) -> String {
        match self {
            Self::StrictProxyRequired(cause) => {
                format!("{}: {cause}", busbar_executor::STRICT_PROXY_REQUIRED)
            }
            Self::PoolUnusable(message) => message.clone(),
        }
    }

    /// The 502 the client sees: a failed egress is a failed upstream attempt, never a direct send.
    pub fn into_error(self) -> busbar_core::Error {
        busbar_core::Error::Upstream {
            status: 502,
            body: json!({"error": {"type": "proxy_error", "message": self.message()}}).to_string(),
        }
    }
}

impl std::fmt::Display for EgressError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for EgressError {}

/// Go `isProxyEgressRefusal`: the local "pool assigned but unusable" 502, whose body this gateway
/// writes, so an upstream echoing the marker cannot forge it.
pub fn is_proxy_egress_refusal(status: u16, body: &[u8]) -> bool {
    const MARKER: &[u8] = br#""type":"proxy_error""#;
    status == 502 && body.windows(MARKER.len()).any(|part| part == MARKER)
}

/// Targets named by a `noProxy` list leave direct.
fn bypasses_no_proxy(target_url: &str, no_proxy: &str) -> bool {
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

fn string_of<'a>(data: &'a ConnectionData, key: &str) -> Option<&'a str> {
    data.provider_specific_data.get(key).and_then(Value::as_str)
}

/// Resolves the egress of one attempt. `target_url` is the endpoint the request will be sent
/// to; it is what a `noProxy` list is matched against. Runs under the request's current
/// [`ProxyWalk`], whose refused proxies are skipped and which learns what was picked.
pub fn resolve_egress(
    repo: &Repo,
    data: &ConnectionData,
    target_url: &str,
) -> Result<Egress, EgressError> {
    let walk = ProxyWalk::current();
    resolve_egress_with(repo, data, target_url, walk.as_deref())
}

/// The egress of a call made outside the failover loop (media lanes, quota polls) from the
/// connection's stored data: the provider-level pool binds to a connection that has none of its
/// own, exactly as it does at selection (Go `applyProviderProxyPool` then
/// `GetClientForConnection`). A pool that cannot serve refuses the call.
pub fn resolve_call_egress(
    repo: &Repo,
    provider: &str,
    connection_data: &str,
    target_url: &str,
) -> Result<Egress, EgressError> {
    let mut data = crate::conn_data::parse_connection_data(connection_data).unwrap_or_default();
    data.hoist_provider_specific();
    data.provider = provider.to_owned();
    let settings = repo.settings_for_request(&busbar_db::repo::RequestMemo::new());
    crate::proxy_pool::apply_provider_proxy_pool(
        &mut data,
        repo,
        settings.as_deref(),
        provider,
        &std::collections::HashSet::new(),
    );
    resolve_egress(repo, &data, target_url)
}

/// [`resolve_egress`] under an explicit walk.
pub fn resolve_egress_with(
    repo: &Repo,
    data: &ConnectionData,
    target_url: &str,
    walk: Option<&ProxyWalk>,
) -> Result<Egress, EgressError> {
    let direct = |pool_name: &str| Egress {
        route: Route::Direct,
        pool_name: pool_name.to_owned(),
        pool_id: data.proxy_pool_id.clone(),
    };
    let mut proxy_url = String::new();
    let mut proxy_type = String::new();
    let mut no_proxy = String::new();
    let mut strict = data.strict_proxy;
    let mut pool_name = String::new();
    // Whether the operator meant this connection to leave through a proxy at all: a bare strict
    // flag (Qoder sets it to mean "never replay directly") must keep working direct.
    let mut intended = !data.proxy_pool_id.is_empty();

    if !data.proxy_pool_id.is_empty() {
        let id = &data.proxy_pool_id;
        if crate::proxy_pool::connection_pool_rotation(id).is_some() {
            return Err(EgressError::PoolUnusable(
                "the connection rotates over proxy pools but no active pool is left".into(),
            ));
        }
        let pool = match repo.get_proxy_pool(id) {
            Ok(Some(pool)) => pool,
            _ => {
                return Err(EgressError::PoolUnusable(format!(
                    "proxy pool {id:?} is assigned but does not exist"
                )));
            }
        };
        if !pool.is_active {
            return Err(EgressError::PoolUnusable(format!(
                "proxy pool {id:?} is assigned but inactive"
            )));
        }
        let refused = walk.map(|walk| walk.refused_for(id)).unwrap_or_default();
        proxy_url = select_proxy_url(&data.provider, &pool, &refused, false);
        if proxy_url.is_empty() {
            return Err(EgressError::PoolUnusable(format!(
                "proxy pool {id:?} is assigned but carries no url"
            )));
        }
        if let Some(walk) = walk {
            walk.note_resolved(id, &proxy_url);
        }
        proxy_type = pool.r#type.clone();
        strict = pool.strict_proxy;
        no_proxy = pool.no_proxy.clone();
        pool_name = pool.name.clone();
        if pool.is_edge_relay() {
            if !target_url.is_empty() && bypasses_no_proxy(target_url, &no_proxy) {
                return Ok(direct(&pool_name));
            }
            return Ok(Egress {
                route: Route::Relay { url: proxy_url },
                pool_name,
                pool_id: data.proxy_pool_id.clone(),
            });
        }
    }

    if proxy_url.is_empty() {
        let mut enabled = data.connection_proxy_enabled;
        let mut url = data.connection_proxy_url.clone();
        if let Some(relay) = string_of(data, "vercelRelayUrl")
            .map(str::trim)
            .filter(|relay| !relay.is_empty())
        {
            return Ok(Egress {
                route: Route::Relay {
                    url: relay.to_owned(),
                },
                pool_name,
                pool_id: data.proxy_pool_id.clone(),
            });
        }
        if let Some(value) = data
            .provider_specific_data
            .get("connectionProxyEnabled")
            .and_then(Value::as_bool)
        {
            enabled = value;
        }
        if let Some(value) = string_of(data, "connectionProxyUrl") {
            url = value.to_owned();
        }
        if let Some(value) = data
            .provider_specific_data
            .get("strictProxy")
            .and_then(Value::as_bool)
        {
            strict = value;
        }
        if let Some(value) = string_of(data, "connectionNoProxy") {
            no_proxy = value.to_owned();
        } else if no_proxy.is_empty() {
            no_proxy = data.connection_no_proxy.clone();
        }
        if enabled || !url.trim().is_empty() {
            intended = true;
        }
        if enabled && !url.is_empty() {
            proxy_url = url;
            proxy_type = "http".into();
        }
    }

    if proxy_url.is_empty() {
        if strict && intended {
            return Err(EgressError::StrictProxyRequired(
                "the connection enables a proxy but resolves none".into(),
            ));
        }
        return Ok(direct(&pool_name));
    }

    let parsed = url::Url::parse(&proxy_url)
        .ok()
        .filter(|parsed| parsed.has_host());
    let Some(parsed) = parsed else {
        // The operator named a proxy the transport cannot dial.
        if !data.proxy_pool_id.is_empty() {
            return Err(EgressError::PoolUnusable(format!(
                "proxy pool {:?} has an unparseable url",
                data.proxy_pool_id
            )));
        }
        if strict {
            return Err(EgressError::StrictProxyRequired(format!(
                "unparseable proxy url {proxy_url:?}"
            )));
        }
        return Ok(direct(&pool_name));
    };
    if !target_url.is_empty() && bypasses_no_proxy(target_url, &no_proxy) {
        return Ok(direct(&pool_name));
    }
    let scheme = parsed.scheme();
    let dialable = matches!(proxy_type.as_str(), "http" | "socks5" | "socks" | "")
        || scheme.starts_with("http")
        || scheme.starts_with("socks");
    if !dialable {
        // A pool type the transport cannot dial falls back to the plain client.
        return Ok(direct(&pool_name));
    }
    Ok(Egress {
        route: Route::Proxy {
            url: proxy_url,
            strict,
        },
        pool_name,
        pool_id: data.proxy_pool_id.clone(),
    })
}

pub use busbar_executor::relay::apply_relay;
