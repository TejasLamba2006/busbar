//! Cloudflare REST API: transport, pagination and named-tunnel provisioning
//! (Go `cloudflare_api.go`, `cloudflare_transport.go`).

use std::time::Duration;

use reqwest::Method;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};

pub const DEFAULT_API_BASE: &str = "https://api.cloudflare.com/client/v4";
/// Provisioning runs inside the enable request, so a hanging call would hold the spinner.
const API_TIMEOUT: Duration = Duration::from_secs(20);
/// Cloudflare's default is 25, which silently truncates a larger account.
const PAGE_SIZE: u32 = 100;
/// A malformed `total_count` must not become an unbounded loop against a rate-limited API.
const MAX_PAGES: u32 = 100;
/// A misbehaving endpoint must not exhaust memory while an enable waits on it.
const MAX_BODY: usize = 4 * 1024 * 1024;

/// Credentials for auto-provisioning: a token scoped to Tunnel:Edit on the account and
/// Zone:DNS:Edit on the zone.
#[derive(Clone, Debug, Default)]
pub struct CloudflareOptions {
    pub api_token: String,
    /// Optional: the first account the token reaches is used when empty.
    pub account_id: String,
    /// The domain hosting the hostname, e.g. `example.com`.
    pub zone: String,
    /// The full subdomain to route, e.g. `router.example.com`.
    pub hostname: String,
}

#[derive(Deserialize, Default)]
struct ErrorEntry {
    #[serde(default)]
    code: i64,
    #[serde(default)]
    message: String,
}

#[derive(Deserialize, Default)]
struct ResultInfo {
    #[serde(default)]
    page: u64,
    #[serde(default)]
    per_page: u64,
    #[serde(default)]
    total_count: u64,
}

/// Cloudflare's standard response wrapper; every v4 endpoint answers with this shape.
#[derive(Deserialize, Default)]
struct Envelope {
    #[serde(default)]
    success: bool,
    #[serde(default)]
    errors: Vec<ErrorEntry>,
    #[serde(default)]
    result: Value,
    #[serde(default)]
    result_info: ResultInfo,
}

#[derive(Deserialize)]
struct Named {
    id: String,
    #[serde(default)]
    name: String,
}

#[derive(Deserialize)]
struct TunnelCredentials {
    #[serde(default)]
    id: String,
    #[serde(default)]
    token: String,
}

#[derive(Deserialize)]
struct DnsRecord {
    id: String,
}

pub struct Cloudflare {
    pub base: String,
    client: reqwest::Client,
}

impl Cloudflare {
    pub fn new(base: impl Into<String>) -> Self {
        Self {
            base: base.into(),
            client: reqwest::Client::builder()
                .timeout(API_TIMEOUT)
                .build()
                .expect("static client configuration is valid"),
        }
    }

    /// One authenticated call; the token travels in a header so it never lands in an access
    /// log. Returns the envelope of a successful answer.
    async fn envelope(
        &self,
        who: &str,
        method: Method,
        path: &str,
        token: &str,
        body: Option<&Value>,
    ) -> Result<Envelope, String> {
        let mut request = self
            .client
            .request(method.clone(), format!("{}{path}", self.base))
            .bearer_auth(token)
            .header(reqwest::header::CONTENT_TYPE, "application/json");
        if let Some(body) = body {
            request = request.body(body.to_string());
        }
        let mut resp = request
            .send()
            .await
            .map_err(|e| format!("{who}: {method} {path}: {e}"))?;
        let mut raw = Vec::new();
        while raw.len() < MAX_BODY {
            match resp.chunk().await {
                Ok(Some(chunk)) => raw.extend_from_slice(&chunk),
                _ => break,
            }
        }
        let env: Envelope = serde_json::from_slice(&raw)
            .map_err(|e| format!("{who}: decode {method} {path}: {e}"))?;
        if !env.success {
            return Err(match env.errors.first() {
                Some(e) => format!(
                    "cloudflare api {method} {path}: {} (code {})",
                    e.message, e.code
                ),
                None => format!("cloudflare api {method} {path}: rejected without a reason"),
            });
        }
        Ok(env)
    }

    /// Returns the `result` payload, `Value::Null` when the answer carries none.
    pub async fn request(
        &self,
        method: Method,
        path: &str,
        token: &str,
        body: Option<&Value>,
    ) -> Result<Value, String> {
        Ok(self
            .envelope("tunnel.cfRequest", method, path, token, body)
            .await?
            .result)
    }

    async fn request_as<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        token: &str,
        body: Option<&Value>,
    ) -> Result<Option<T>, String> {
        let result = self.request(method.clone(), path, token, body).await?;
        if result.is_null() {
            return Ok(None);
        }
        serde_json::from_value(result)
            .map(Some)
            .map_err(|e| format!("tunnel.cfRequest: decode result of {method} {path}: {e}"))
    }

    /// Walks a paginated list endpoint: stops at `total_count`, on an empty page, or when no
    /// pagination metadata says the page was partial.
    pub async fn list_all_pages<T: DeserializeOwned>(
        &self,
        token: &str,
        path: &str,
    ) -> Result<Vec<T>, String> {
        let sep = if path.contains('?') { '&' } else { '?' };
        let mut out = Vec::new();
        for page in 1..=MAX_PAGES {
            let paged = format!("{path}{sep}page={page}&per_page={PAGE_SIZE}");
            let env = self
                .envelope("tunnel.cfRequestEnvelope", Method::GET, &paged, token, None)
                .await?;
            let n = if env.result.is_null() {
                0
            } else {
                let items: Vec<T> = serde_json::from_value(env.result)
                    .map_err(|e| format!("tunnel.appendPage: decode page: {e}"))?;
                let n = items.len() as u64;
                out.extend(items);
                n
            };
            if n == 0 {
                return Ok(out);
            }
            let info = env.result_info;
            if info.total_count > 0 {
                if info.page * info.per_page >= info.total_count {
                    return Ok(out);
                }
                continue;
            }
            if info.per_page == 0 || n < info.per_page {
                return Ok(out);
            }
        }
        Ok(out)
    }

    /// An explicit id wins; otherwise the first account the token reaches.
    pub async fn resolve_account_id(&self, opts: &CloudflareOptions) -> Result<String, String> {
        let id = opts.account_id.trim();
        if !id.is_empty() {
            return Ok(id.to_owned());
        }
        let accounts: Vec<Named> = self
            .list_all_pages(&opts.api_token, "/accounts")
            .await
            .map_err(|e| format!("tunnel.ResolveAccountID: {e}"))?;
        accounts.into_iter().next().map(|a| a.id).ok_or_else(|| {
            "tunnel.ResolveAccountID: token reaches no Cloudflare account — check that it carries Account:Read".to_owned()
        })
    }

    /// Maps a domain onto the zone serving it: the exact name, else the longest zone that is a
    /// suffix of it (an operator who types `ai.example.com` named the hostname, not the zone).
    pub async fn resolve_zone_id(&self, opts: &CloudflareOptions) -> Result<String, String> {
        let zones: Vec<Named> = self
            .list_all_pages(&opts.api_token, "/zones")
            .await
            .map_err(|e| format!("tunnel.ResolveZoneID: {e}"))?;
        if zones.is_empty() {
            return Err("tunnel.ResolveZoneID: token reaches no Cloudflare zone — check that it carries Zone:Read".into());
        }
        let want = opts.zone.trim().to_lowercase();
        let mut best: Option<(&str, usize)> = None;
        for zone in &zones {
            let name = zone.name.trim().to_lowercase();
            if name == want {
                return Ok(zone.id.clone());
            }
            if want.ends_with(&format!(".{name}")) && name.len() > best.map_or(0, |b| b.1) {
                best = Some((&zone.id, name.len()));
            }
        }
        match best {
            Some((id, _)) => Ok(id.to_owned()),
            None => Err(format!(
                "tunnel.ResolveZoneID: no zone on this account covers {:?} (token reaches {} zones)",
                opts.zone,
                zones.len()
            )),
        }
    }

    /// Creates (or finds) a remotely-managed tunnel, points its ingress at this gateway, routes
    /// DNS and returns `(connector token, tunnel id)`. The create step is an upsert on the
    /// tunnel name so re-running Auto Setup never accumulates orphans.
    pub async fn provision_named_tunnel(
        &self,
        opts: &CloudflareOptions,
        local_port: u16,
    ) -> Result<(String, String), String> {
        if opts.api_token.trim().is_empty() {
            return Err("tunnel.ProvisionNamedTunnel: API token is required".into());
        }
        if opts.zone.trim().is_empty() || opts.hostname.trim().is_empty() {
            return Err("tunnel.ProvisionNamedTunnel: zone and hostname are required".into());
        }
        let account_id = self.resolve_account_id(opts).await?;
        let name = tunnel_name_from_hostname(&opts.hostname);
        let existing = match self
            .find_tunnel_by_name(&opts.api_token, &account_id, &name)
            .await
        {
            Ok(id) => id,
            Err(e) => {
                // Not fatal: Cloudflare tolerates duplicate names, so the create still works.
                tracing::warn!(%name, error = %e, "tunnel lookup failed; proceeding to create");
                String::new()
            }
        };
        let (tunnel_id, token) = if existing.is_empty() {
            let path = format!("/accounts/{account_id}/cfd_tunnel");
            let body = json!({"name": name, "config_src": "cloudflare"});
            let creds: Option<TunnelCredentials> = self
                .request_as(Method::POST, &path, &opts.api_token, Some(&body))
                .await
                .map_err(|e| format!("tunnel.ProvisionNamedTunnel: create tunnel: {e}"))?;
            let creds = creds.unwrap_or(TunnelCredentials {
                id: String::new(),
                token: String::new(),
            });
            tracing::info!(%name, id = %creds.id, "cloudflare tunnel created");
            (creds.id, creds.token)
        } else {
            tracing::info!(%name, id = %existing, "reusing existing cloudflare tunnel");
            // A tunnel that already exists has a token this binary never saw; mint one again.
            let token = self
                .mint_tunnel_token(&opts.api_token, &account_id, &existing)
                .await
                .map_err(|e| {
                    format!("tunnel.ProvisionNamedTunnel: token for existing tunnel: {e}")
                })?;
            (existing, token)
        };
        if token.is_empty() {
            return Err(format!(
                "tunnel.ProvisionNamedTunnel: no connector token for tunnel {tunnel_id}"
            ));
        }
        // A remotely-managed tunnel has no local config; without an ingress rule the connector
        // has nothing to forward to.
        self.configure_tunnel_ingress(
            &opts.api_token,
            &account_id,
            &tunnel_id,
            &opts.hostname,
            local_port,
        )
        .await?;
        self.route_dns(opts, &tunnel_id).await?;
        Ok((token, tunnel_id))
    }

    /// Cloudflare has no get-by-name, so the account's tunnels are listed (every page) and
    /// filtered.
    async fn find_tunnel_by_name(
        &self,
        token: &str,
        account_id: &str,
        name: &str,
    ) -> Result<String, String> {
        let path = format!("/accounts/{account_id}/cfd_tunnel?is_deleted=false");
        let tunnels: Vec<Named> = self.list_all_pages(token, &path).await?;
        Ok(tunnels
            .into_iter()
            .find(|t| t.name.eq_ignore_ascii_case(name))
            .map(|t| t.id)
            .unwrap_or_default())
    }

    async fn mint_tunnel_token(
        &self,
        token: &str,
        account_id: &str,
        tunnel_id: &str,
    ) -> Result<String, String> {
        let path = format!("/accounts/{account_id}/cfd_tunnel/{tunnel_id}/token");
        let creds: Option<TunnelCredentials> =
            self.request_as(Method::GET, &path, token, None).await?;
        Ok(creds.map(|c| c.token).unwrap_or_default())
    }

    /// The canonical zone spelling, needed to make the record name relative to it.
    async fn zone_name_by_id(&self, token: &str, zone_id: &str) -> Result<String, String> {
        let zone: Option<Named> = self
            .request_as(Method::GET, &format!("/zones/{zone_id}"), token, None)
            .await
            .map_err(|e| format!("tunnel.zoneNameByID: {e}"))?;
        match zone {
            Some(z) if !z.name.is_empty() => Ok(z.name),
            _ => Err(format!(
                "tunnel.zoneNameByID: zone {zone_id} returned no name"
            )),
        }
    }

    async fn configure_tunnel_ingress(
        &self,
        token: &str,
        account_id: &str,
        tunnel_id: &str,
        hostname: &str,
        local_port: u16,
    ) -> Result<(), String> {
        let path = format!("/accounts/{account_id}/cfd_tunnel/{tunnel_id}/configurations");
        // The catch-all is mandatory: Cloudflare rejects a configuration whose last rule has a
        // hostname.
        let body = json!({"config": {"ingress": [
            {"hostname": hostname, "service": format!("http://127.0.0.1:{local_port}")},
            {"service": "http_status:404"},
        ]}});
        self.request(Method::PUT, &path, token, Some(&body))
            .await
            .map(drop)
            .map_err(|e| format!("tunnel.configureTunnelIngress: {e}"))
    }

    /// Resolves a hostname to the id of the tunnel an enable created for it.
    pub async fn find_tunnel_id_by_name(&self, opts: &CloudflareOptions) -> Result<String, String> {
        let account_id = self.resolve_account_id(opts).await?;
        let name = tunnel_name_from_hostname(&opts.hostname);
        let id = self
            .find_tunnel_by_name(&opts.api_token, &account_id, &name)
            .await
            .map_err(|e| format!("tunnel.FindTunnelIDByName: {e}"))?;
        if id.is_empty() {
            return Err(format!(
                "tunnel.FindTunnelIDByName: no tunnel named {name:?} on this account"
            ));
        }
        Ok(id)
    }

    /// Points an existing tunnel's ingress rule at `local_port` (the gateway moved ports, or a
    /// configuration made on another machine was restored).
    pub async fn repair_tunnel_ingress(
        &self,
        opts: &CloudflareOptions,
        tunnel_id: &str,
        local_port: u16,
    ) -> Result<(), String> {
        let account_id = self.resolve_account_id(opts).await?;
        self.configure_tunnel_ingress(
            &opts.api_token,
            &account_id,
            tunnel_id,
            &opts.hostname,
            local_port,
        )
        .await
    }

    /// Upserts the CNAME sending the hostname to the tunnel, so a re-enable after a disable
    /// (which leaves DNS alone) updates instead of hitting "record already exists".
    async fn route_dns(&self, opts: &CloudflareOptions, tunnel_id: &str) -> Result<(), String> {
        let zone_id = self.resolve_zone_id(opts).await?;
        let zone_name = self.zone_name_by_id(&opts.api_token, &zone_id).await?;
        let content = format!("{tunnel_id}.cfargotunnel.com");
        let host = opts.hostname.trim().to_lowercase();
        let zone = zone_name.trim().to_lowercase();
        // The API wants the record name relative to the zone.
        let name = if host == zone {
            "@".to_owned()
        } else if let Some(rel) = host.strip_suffix(&format!(".{zone}")) {
            rel.to_owned()
        } else {
            return Err(format!(
                "tunnel.routeDNS: hostname {:?} is not inside zone {zone_name:?}",
                opts.hostname
            ));
        };
        let list_path = format!("/zones/{zone_id}/dns_records?type=CNAME&name={host}");
        let existing: Option<Vec<DnsRecord>> = self
            .request_as(Method::GET, &list_path, &opts.api_token, None)
            .await
            .ok()
            .flatten();
        if let Some(record) = existing.as_deref().and_then(<[DnsRecord]>::first) {
            let path = format!("/zones/{zone_id}/dns_records/{}", record.id);
            let body = json!({"type": "CNAME", "name": name, "content": content, "proxied": true});
            return self
                .request(Method::PATCH, &path, &opts.api_token, Some(&body))
                .await
                .map(drop);
        }
        let body = json!({
            "type": "CNAME", "name": name, "content": content, "proxied": true,
            "ttl": 1, // auto when proxied
        });
        self.request(
            Method::POST,
            &format!("/zones/{zone_id}/dns_records"),
            &opts.api_token,
            Some(&body),
        )
        .await
        .map(drop)
    }
}

/// Tunnel names allow lowercase letters, digits and hyphens; a dot is not one of them, and the
/// DNS label limit is 63.
pub fn tunnel_name_from_hostname(hostname: &str) -> String {
    let mut name = hostname.trim().to_lowercase().replace('.', "-");
    if name.len() > 63 {
        let mut end = 63;
        while !name.is_char_boundary(end) {
            end -= 1;
        }
        name.truncate(end);
    }
    name
}
