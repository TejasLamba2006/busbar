//! The three HTTP calls a Zed completion makes (token mint, catalogue, completion) leave through
//! the connection's own egress: proxy pool, TLS fallback and the transient-retry policy (Go
//! `proxy.DoRequest`).

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http::{HeaderMap, Method};
use busbar_core::{Error, Result};

use crate::pool::HttpPool;
use crate::proxy::Egress;
use crate::{ExecRequest, shared_http_pool};

pub(super) struct Net {
    pub origin: String,
    pool: Arc<HttpPool>,
    proxy_url: Option<String>,
    allow_private: bool,
    /// The edge relay fronting the connection; every call leaves through it.
    relay: Option<String>,
}

impl Net {
    pub(super) fn new(req: &ExecRequest, origin: String) -> Self {
        Self {
            relay: crate::relay::relay_of(&req.conn_data).map(str::to_owned),
            ..Self::with(
                origin,
                req.proxy_url.clone(),
                crate::ssrf::private_networking_allowed(&req.conn_data),
            )
        }
    }

    pub(super) fn with(origin: String, proxy_url: Option<String>, allow_private: bool) -> Self {
        Self {
            origin,
            pool: shared_http_pool(),
            proxy_url,
            allow_private,
            relay: None,
        }
    }

    /// One request to `origin + path`. Any HTTP status is an answer; only transport failure is `Err`.
    pub(super) async fn send(
        &self,
        method: Method,
        path: &str,
        headers: HeaderMap,
        body: Option<Vec<u8>>,
    ) -> Result<reqwest::Response> {
        let url = format!("{}{path}", self.origin);
        let dialled = self.relay.as_deref().unwrap_or(&url);
        let client = self
            .pool
            .client(self.proxy_url.as_deref(), "rustls", dialled, self.allow_private)
            .await?;
        let client = crate::relay::EgressClient::new((*client).clone(), self.relay.clone());
        let mut builder = client.request(method, &url).headers(headers);
        if let Some(body) = body {
            builder = builder.body(body);
        }
        let request = builder
            .build()
            .map_err(|error| Error::bad_request(format!("zed: invalid request: {error}")))?;
        Egress::new(
            &self.pool,
            self.proxy_url.as_deref(),
            "rustls",
            dialled,
            self.allow_private,
        )
        .do_request(request)
        .await
    }
}

/// The body of `response`, refusing anything past `limit` bytes or any gap longer than `idle`.
pub(super) async fn read_bounded(
    mut response: reqwest::Response,
    limit: usize,
    idle: Duration,
) -> Result<Bytes> {
    let mut body = Vec::new();
    while let Some(chunk) = tokio::time::timeout(idle, response.chunk())
        .await
        .map_err(|_| Error::Transport("stream stall timeout".into()))?
        .map_err(|error| Error::Transport(format!("zed: read response: {error}")))?
    {
        if body.len() + chunk.len() > limit {
            return Err(Error::Transport(format!(
                "zed: response body exceeds {limit} bytes"
            )));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(Bytes::from(body))
}
