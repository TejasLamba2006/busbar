//! Port of `internal/proxy/proxy.go` (`DoRequest`): one request through the pooled client with the
//! egress decisions around it. A dead keep-alive socket is replayed once; a certificate failure is
//! replayed once without verification only with `STRICT_SSL=false` (corporate middleboxes that
//! re-sign TLS); a proxy refusal is replayed direct unless the proxy is one the operator assigned
//! or the caller is strict (decolua/9router#4333); 502/503/504 follow the transient-retry policy.

use std::{error::Error as StdError, time::Duration};

use http::{HeaderMap, header};
use busbar_core::Error;

use crate::{
    pool::{ClientSpec, Env, HttpPool, process_env},
    retry::retry_transient_upstream,
};

/// Go `ErrStrictProxyRequired`.
pub const STRICT_PROXY_REQUIRED: &str = "proxy required but failed (strictProxy=true)";

/// Whether the operator asked for the insecure TLS fallback (`STRICT_SSL=false|0`), read per call.
pub(crate) fn insecure_tls_requested(env: Env<'_>) -> bool {
    matches!(
        env("STRICT_SSL").as_deref().map(str::trim),
        Some("false" | "0")
    )
}

const CERTIFICATE_REFUSED: &str = "the provider's certificate failed the check. If your network replaces \
    certificates, STRICT_SSL=false connects anyway, but then others on the network can read your keys and prompts";

fn chain<'a>(
    error: &'a (dyn StdError + 'static),
) -> impl Iterator<Item = &'a (dyn StdError + 'static)> {
    std::iter::successors(Some(error), |&error| error.source())
}

/// A TLS chain verification failure, found by type: a substring test would also claim any
/// unrelated error whose message mentions a certificate.
pub(crate) fn is_certificate_failure(error: &(dyn StdError + 'static)) -> bool {
    chain(error).any(|error| {
        let typed = |candidate: &(dyn StdError + 'static)| {
            matches!(
                candidate.downcast_ref::<rustls::Error>(),
                Some(rustls::Error::InvalidCertificate(_))
            )
        };
        // io::Error hides its payload from `source()`; the connector nests them (Other -> InvalidData -> rustls).
        let mut inner: Option<&(dyn StdError + 'static)> = Some(error);
        while let Some(candidate) = inner {
            if typed(candidate) {
                return true;
            }
            inner = candidate
                .downcast_ref::<std::io::Error>()
                .and_then(|io| io.get_ref())
                .map(|inner| inner as &(dyn StdError + 'static));
        }
        false
    })
}

/// Go `isDeadKeepAliveSocket`: a pooled connection the upstream edge had already closed, with no
/// response byte in hand. Classified on the typed error chain, so an unrelated message that merely
/// mentions "broken pipe" is not retried. Hyper reports a peer that hung up before the response as
/// an incomplete message, the Rust form of Go's `io.EOF` / "server closed idle connection".
pub(crate) fn is_dead_keepalive_socket(
    error: &(dyn StdError + 'static),
    response_in_hand: bool,
) -> bool {
    if response_in_hand {
        return false;
    }
    chain(error).any(|error| {
        let kind = error
            .downcast_ref::<std::io::Error>()
            .map(std::io::Error::kind);
        matches!(
            kind,
            Some(
                std::io::ErrorKind::UnexpectedEof
                    | std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::BrokenPipe
            )
        ) || {
            let text = error.to_string().to_lowercase();
            text.contains("server closed idle connection")
                || text.contains("connection closed before message completed")
        }
    })
}

/// Go `isProxyFailure`: a local proxy refusing the tunnel, by status/headers or by error text.
pub(crate) fn is_proxy_failure(error: Option<&str>, response: Option<(u16, &HeaderMap)>) -> bool {
    if let Some((403, headers)) = response {
        let text_plain = headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.to_lowercase().contains("text/plain"));
        if headers.contains_key("x-proxy-error") || text_plain {
            return true;
        }
    }
    error.is_some_and(|error| {
        let error = error.to_lowercase();
        [
            "proxy",
            "connect tunnel failed",
            "blocked-by-allowlist",
            "forbidden",
            "tunnel",
        ]
        .iter()
        .any(|marker| error.contains(marker))
    })
}

/// Go `proxiesViaAssignment`: the request routes through a proxy the operator chose, not one the
/// environment installed. Only an assigned proxy is refused a direct replay.
pub(crate) fn proxies_via_assignment(proxy_url: Option<&str>) -> bool {
    proxy_url
        .map(str::trim)
        .is_some_and(|url| !url.is_empty() && crate::egress::proxy_url_dialable(url))
}

fn error_chain_text(error: &(dyn StdError + 'static)) -> String {
    chain(error)
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(": ")
}

/// The connection's own proxy, else the outbound setting's or the environment's, for `target_url`.
pub(crate) fn proxied_route(
    proxy_url: Option<&str>,
    target_url: &str,
    env: Env<'_>,
) -> Option<crate::proxy_log::Route> {
    let (via, proxy) = if proxies_via_assignment(proxy_url) {
        ("connection", proxy_url?.trim().to_owned())
    } else {
        let proxy = crate::pool::global_proxy(target_url, env)
            .ok()
            .flatten()
            .or_else(|| crate::pool::ambient_proxy(target_url, env))?;
        ("env", proxy)
    };
    Some(crate::proxy_log::Route { via, proxy, target: target_url.to_owned() })
}

/// Everything that decides how one request leaves the machine.
pub(crate) struct Egress<'a> {
    pub pool: &'a HttpPool,
    pub proxy_url: Option<&'a str>,
    pub tls_profile: &'a str,
    pub target_url: &'a str,
    pub allow_private: bool,
    /// The caller forbids routing around the proxy even when none was assigned.
    pub strict_proxy: bool,
    pub env: Env<'a>,
    pub header_timeout: Duration,
}

impl<'a> Egress<'a> {
    pub(crate) fn new(
        pool: &'a HttpPool,
        proxy_url: Option<&'a str>,
        tls_profile: &'a str,
        target_url: &'a str,
        allow_private: bool,
    ) -> Self {
        Self {
            pool,
            proxy_url,
            tls_profile,
            target_url,
            allow_private,
            strict_proxy: false,
            env: &process_env,
            header_timeout: crate::pool::response_header_timeout(),
        }
    }

    fn spec(&self, ambient: bool, insecure: bool) -> ClientSpec<'a> {
        ClientSpec {
            proxy_url: if ambient { self.proxy_url } else { None },
            tls_profile: self.tls_profile,
            target_url: self.target_url,
            allow_private: self.allow_private,
            ambient,
            insecure,
            follow_redirects: true,
        }
    }

    /// One send on `client`'s pool. A dead keep-alive socket is replayed exactly once on a fresh
    /// socket; the replay's own failure is reported verbatim. Only a request whose body can be
    /// rebuilt is replayed: the first attempt consumed the bytes of any other, and a truncated POST
    /// is worse than the failure it would replace.
    async fn send(
        &self,
        client: &reqwest::Client,
        request: reqwest::Request,
    ) -> Result<reqwest::Response, SendError> {
        let attempt = |request: reqwest::Request| async move {
            match crate::connect_budget::until_headers(self.header_timeout, client.execute(request))
                .await
            {
                Err(_) => Err(SendError::HeaderTimeout),
                // The URL can carry the key (`?key=`), and this error reaches clients and logs.
                Ok(result) => result.map_err(|error| SendError::Transport(error.without_url())),
            }
        };
        let url = request.url().clone();
        let replay = request.try_clone();
        match attempt(request).await {
            Err(SendError::Transport(error))
                if replay.is_some() && is_dead_keepalive_socket(&error, false) =>
            {
                tracing::warn!(host = url.host_str(), %error, "keep-alive connection closed before the response, retrying on a fresh socket");
                attempt(replay.expect("checked above")).await
            }
            other => other,
        }
    }

    /// The proxy `request` will leave through, as the proxy log names it.
    fn proxy_route(&self, request: &reqwest::Request) -> Option<(&'static str, String, String)> {
        if let Some(target) = request.headers().get("x-relay-target").and_then(|value| value.to_str().ok()) {
            return Some(("relay", request.url().to_string(), target.to_owned()));
        }
        proxied_route(self.proxy_url, self.target_url, self.env)
            .map(|route| (route.via, route.proxy, route.target))
    }

    /// [`Self::send`], noted in the proxy log when the request is proxied.
    async fn send_logged(
        &self,
        client: &reqwest::Client,
        request: reqwest::Request,
    ) -> Result<reqwest::Response, SendError> {
        let Some((via, proxy, target)) = self.proxy_route(&request) else {
            return self.send(client, request).await;
        };
        let started = std::time::Instant::now();
        let result = self.send(client, request).await;
        let latency = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        match &result {
            Ok(response) => crate::proxy_log::record(via, &proxy, &target, Some(response.status().as_u16()), None, latency),
            Err(error) => crate::proxy_log::record(via, &proxy, &target, None, Some(&error.text()), latency),
        }
        result
    }

    /// The global outbound proxy setting routes this request. Like an assigned proxy it is never
    /// routed around: the operator switched it on so no request leaves from the host's address.
    fn via_setting(&self) -> bool {
        !matches!(crate::pool::global_proxy(self.target_url, self.env), Ok(None))
    }

    /// Whether a connect failure means the proxy in play, not the target, could not be reached.
    fn proxy_in_play(&self) -> bool {
        proxies_via_assignment(self.proxy_url)
            || self.via_setting()
            || crate::pool::ambient_proxy(self.target_url, self.env).is_some()
    }

    /// Go `doRequestOnce`: one attempt with the TLS and proxy replays; any HTTP status is an answer.
    pub(crate) async fn do_request_once(
        &self,
        request: reqwest::Request,
    ) -> Result<reqwest::Response, Error> {
        let client = self
            .pool
            .client_with(&self.spec(true, false), self.env)
            .await?;
        let url = request.url().clone();
        let mut spare = request.try_clone();
        let result = self.send_logged(&client, request).await;
        if let Err(SendError::Transport(error)) = &result
            && is_certificate_failure(error)
        {
            let Some(retry) = spare.take().filter(|_| insecure_tls_requested(self.env)) else {
                let error = format!("{CERTIFICATE_REFUSED} ({})", error_chain_text(error));
                tracing::error!(host = url.host_str(), "{error}");
                return Err(Error::Transport(error));
            };
            tracing::warn!(host = url.host_str(), %error, "TLS verification failed, retrying without certificate verification");
            let insecure = self
                .pool
                .client_with(&self.spec(true, true), self.env)
                .await?;
            return self.send_logged(&insecure, retry).await.map_err(|error| {
                Error::Transport(format!(
                    "upstream request after insecure TLS retry: {}",
                    error.text()
                ))
            });
        }
        let (error_text, status_headers) = match &result {
            Ok(response) => (None, Some((response.status().as_u16(), response.headers()))),
            Err(error) => (Some(error.text()), None),
        };
        let proxy_dial_failed = matches!(&result, Err(SendError::Transport(error)) if error.is_connect())
            && self.proxy_in_play();
        if proxy_dial_failed || is_proxy_failure(error_text.as_deref(), status_headers) {
            // A strict caller and an assigned pool both refuse: the direct replay would answer the
            // request from the host's real IP while the dashboard still shows it as proxied.
            if self.strict_proxy || proxies_via_assignment(self.proxy_url) || self.via_setting() {
                let cause = error_text.unwrap_or_else(|| "proxy refused the request".into());
                return Err(Error::Transport(format!(
                    "assigned proxy failed, refusing to route direct ({cause}): {STRICT_PROXY_REQUIRED}"
                )));
            }
            let Some(retry) = spare.take() else {
                return result.map_err(|error| {
                    Error::Transport(format!("upstream request: {}", error.text()))
                });
            };
            tracing::warn!(host = url.host_str(), "request through the proxy failed, retrying direct");
            let direct = self
                .pool
                .client_with(&self.spec(false, false), self.env)
                .await?;
            return self.send(&direct, retry).await.map_err(|error| {
                Error::Transport(format!(
                    "upstream request direct after proxy failure: {}",
                    error.text()
                ))
            });
        }
        result.map_err(|error| Error::Transport(format!("upstream request: {}", error.text())))
    }

    /// Go `DoRequest`: [`Self::do_request_once`] under the transient-retry policy. A 502/503/504
    /// answer is re-sent per policy; the last answer is returned whatever its status. A request
    /// whose body cannot be rebuilt is sent once.
    pub(crate) async fn do_request(
        &self,
        request: reqwest::Request,
    ) -> Result<reqwest::Response, Error> {
        if request.try_clone().is_none() {
            return self.do_request_once(request).await;
        }
        retry_transient_upstream(
            |result: &Result<reqwest::Response, Error>| match result {
                Ok(response) if !response.status().is_success() => Some(response.status().as_u16()),
                Err(Error::Upstream { status, .. }) => Some(*status),
                _ => None,
            },
            || {
                let attempt = request
                    .try_clone()
                    .expect("cloneable request checked above");
                self.do_request_once(attempt)
            },
        )
        .await
    }

    /// One physical attempt: no transient, proxy, TLS, or dead-keepalive replay.
    pub(crate) async fn send_once(
        &self,
        request: reqwest::Request,
    ) -> Result<reqwest::Response, Error> {
        let client = self
            .pool
            .client_with(&self.spec(true, false), self.env)
            .await?;
        let route = self.proxy_route(&request);
        let started = std::time::Instant::now();
        let result = crate::connect_budget::until_headers(
            self.header_timeout,
            client.execute(request),
        )
        .await;
        let result = match result {
            Err(_) => Err("timeout awaiting response headers".to_owned()),
            Ok(Err(error)) => Err(error_chain_text(&error)),
            Ok(Ok(response)) => Ok(response),
        };
        if let Some((via, proxy, target)) = route {
            let latency = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            let (status, error) = match &result {
                Ok(response) => (Some(response.status().as_u16()), None),
                Err(error) => (None, Some(error.as_str())),
            };
            crate::proxy_log::record(via, &proxy, &target, status, error, latency);
        }
        result.map_err(|error| Error::Transport(format!("upstream request: {error}")))
    }
}

pub(crate) enum SendError {
    HeaderTimeout,
    Transport(reqwest::Error),
}

impl SendError {
    fn text(&self) -> String {
        match self {
            Self::HeaderTimeout => "timeout awaiting response headers".into(),
            Self::Transport(error) => error_chain_text(error),
        }
    }
}

/// Go `UpstreamError.Error()`: the message a non-200 answer reports, with the body truncated and an
/// HTML error page named by its title instead of dumped.
pub fn upstream_error_text(status: u16, body: &[u8]) -> String {
    let body = String::from_utf8_lossy(body);
    let body = body.trim();
    if body.starts_with("<!DOCTYPE html") || body.starts_with("<html") {
        let lower = body.to_lowercase();
        if lower.contains("cloudflare") || lower.contains("attention required") {
            return format!(
                "upstream returned {status}: Cloudflare WAF challenge (Attention Required!): check User-Agent or network proxy"
            );
        }
        if let Some(start) = lower.find("<title>")
            && let Some(end) = lower[start..].find("</title>")
        {
            return format!(
                "upstream returned {status}: HTML page ({})",
                body[start + 7..start + end].trim()
            );
        }
        return format!("upstream returned {status}: HTML error page");
    }
    if body.len() > 512 {
        let mut cut = 512;
        while !body.is_char_boundary(cut) {
            cut -= 1;
        }
        return format!(
            "upstream returned {status}: {}... (truncated)",
            &body[..cut]
        );
    }
    if body.is_empty() {
        format!("upstream returned {status}")
    } else {
        format!("upstream returned {status}: {body}")
    }
}
