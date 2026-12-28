//! HTTP transport for remote-image prefetch (Go `translator.newPrefetchClient`): a dial
//! guard that refuses private/reserved targets after DNS resolution (defeating DNS
//! rebinding) and a redirect policy that re-validates every hop.

use crate::netguard::{is_private_ip, parse_ip};
use busbar_translator::shared::image_prefetch::{
    DEFAULT_MAX_BYTES, FetchResponse, ImageFetcher, PrefetchError, validate_prefetch_url,
};
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::redirect::Policy;
use std::{net::SocketAddr, sync::Arc, time::Duration};
use url::Url;

/// Redirects followed before the next one is refused.
pub const MAX_REDIRECTS: usize = 3;

fn split_host(address: &str) -> &str {
    if let Some(rest) = address.strip_prefix('[') {
        return rest.split_once(']').map_or(rest, |(host, _)| host);
    }
    match address.split_once(':') {
        Some((host, port)) if !port.contains(':') => host,
        _ => address,
    }
}

/// The dial-time check: judges the address a connection is about to use, whatever the
/// pre-flight URL check decided. A zoned IPv6 literal (`::1%lo`) is read through its zone.
pub fn dial_guard(address: &str, allow_loopback: bool) -> Result<(), PrefetchError> {
    let Some(ip) = parse_ip(split_host(address)) else {
        return Ok(());
    };
    if allow_loopback && ip.to_canonical().is_loopback() {
        return Ok(());
    }
    if is_private_ip(ip) {
        return Err(PrefetchError::SsrfBlocked);
    }
    Ok(())
}

fn is_literal_loopback_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || parse_ip(host.trim_matches(['[', ']'])).is_some_and(|ip| ip.to_canonical().is_loopback())
}

struct GuardedResolver {
    allow_loopback: bool,
}

impl Resolve for GuardedResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let allow_loopback = self.allow_loopback;
        let host = name.as_str().to_owned();
        Box::pin(async move {
            let found: Vec<SocketAddr> =
                tokio::net::lookup_host((host.as_str(), 0)).await?.collect();
            let allowed: Vec<SocketAddr> = found
                .into_iter()
                .filter(|address| dial_guard(&address.ip().to_string(), allow_loopback).is_ok())
                .collect();
            if allowed.is_empty() {
                return Err(std::io::Error::other(
                    "request to private/reserved IP blocked by SSRF protection",
                )
                .into());
            }
            Ok(Box::new(allowed.into_iter()) as Addrs)
        })
    }
}

fn redirect_policy(allow_loopback: bool) -> Policy {
    Policy::custom(move |attempt| {
        // `previous` holds the requests already made, so the hop being decided is len + 1: more
        // than three means the fourth redirect, which the cap of three refuses.
        if attempt.previous().len() > MAX_REDIRECTS {
            return attempt.error("image prefetch: too many redirects");
        }
        let url = attempt.url();
        // The loopback exemption has to travel with the redirect.
        if allow_loopback && url.host_str().is_some_and(is_literal_loopback_host) {
            return attempt.follow();
        }
        if validate_prefetch_url(url.as_str(), false).is_err() || url.scheme() != "https" {
            return attempt.error("image prefetch: redirect refused");
        }
        attempt.follow()
    })
}

/// [`ImageFetcher`] over a DNS-pinned, redirect-checked `reqwest` client.
#[derive(Clone)]
pub struct GuardedImageFetcher {
    client: reqwest::Client,
    allow_loopback: bool,
}

impl GuardedImageFetcher {
    pub fn new(allow_loopback: bool) -> Self {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .pool_max_idle_per_host(4)
            .pool_idle_timeout(Duration::from_secs(30))
            .redirect(redirect_policy(allow_loopback))
            .dns_resolver(Arc::new(GuardedResolver { allow_loopback }))
            .build()
            .unwrap_or_default();
        Self {
            client,
            allow_loopback,
        }
    }
}

fn classify(error: &reqwest::Error) -> PrefetchError {
    if error.is_timeout() {
        PrefetchError::Timeout
    } else if error.is_redirect() || format!("{error:?}").contains("SSRF protection") {
        PrefetchError::SsrfBlocked
    } else {
        PrefetchError::Network
    }
}

impl ImageFetcher for GuardedImageFetcher {
    async fn fetch(&self, url: Url, timeout: Duration) -> Result<FetchResponse, PrefetchError> {
        // reqwest never resolves an IP-literal host, so the dial guard judges it here.
        dial_guard(url.host_str().unwrap_or_default(), self.allow_loopback)?;
        let mut response = self
            .client
            .get(url)
            .timeout(timeout)
            .send()
            .await
            .map_err(|e| classify(&e))?;
        let status = response.status().as_u16();
        let content_length = response.content_length();
        if content_length.is_some_and(|length| length > DEFAULT_MAX_BYTES as u64) {
            return Err(PrefetchError::PayloadExceeded);
        }
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|e| classify(&e))? {
            if body.len() + chunk.len() > DEFAULT_MAX_BYTES {
                return Err(PrefetchError::PayloadExceeded);
            }
            body.extend_from_slice(&chunk);
        }
        Ok(FetchResponse {
            status,
            content_type,
            body,
            content_length,
        })
    }
}
