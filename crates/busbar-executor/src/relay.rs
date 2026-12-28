//! A client that carries the egress its connection was resolved to.
//!
//! An edge relay is not a CONNECT proxy: it takes the request on its own URL and forwards on
//! `x-relay-target` / `x-relay-path`. Go models it as a RoundTripper (`relayClient`) so every
//! caller leaves through it unchanged; reqwest has no such seam, so the relay is applied where
//! the request is started. Every call made on a connection's behalf (chat lanes, media lanes,
//! quota reads, probes) goes through [`EgressClient`], [`apply_relay`] or [`relay_hop`], the one
//! place that knows the wire shape.

use reqwest::{
    IntoUrl, Method, RequestBuilder, Url,
    header::{HeaderName, HeaderValue},
};
use serde_json::{Map, Value};

/// The connection-data key under which the chat layer hands an executor the edge relay that
/// fronts the connection (Go `ProviderConfig.RelayURL`). Executors build their own lane URL and
/// leave through [`EgressClient::for_conn`], which applies the relay to that final request.
pub const RELAY_KEY: &str = "relayUrl";

/// The edge relay fronting the connection, if any.
pub fn relay_of(data: &Map<String, Value>) -> Option<&str> {
    data.get(RELAY_KEY)
        .and_then(Value::as_str)
        .filter(|url| !url.is_empty())
}

/// Moves the dial to the relay and names the real URL: the relay forwards on `x-relay-target`
/// and `x-relay-path`. A request that already chose its own target (opencode-zen picks a lane
/// path per model) keeps it. Returns the URL to dial.
pub fn apply_relay(
    relay_url: &str,
    target_url: &str,
    headers: &mut Vec<(String, String)>,
) -> String {
    let has = |headers: &[(String, String)], name: &str| {
        headers
            .iter()
            .any(|(key, _)| key.eq_ignore_ascii_case(name))
    };
    if !has(headers, "x-relay-target")
        && let Ok(target) = Url::parse(target_url)
        && let Some(host) = target.host_str()
    {
        let authority = target
            .port()
            .map_or_else(|| host.to_owned(), |port| format!("{host}:{port}"));
        headers.push((
            "x-relay-target".into(),
            format!("{}://{authority}", target.scheme()),
        ));
        if !has(headers, "x-relay-path") {
            let mut path = target.path().to_owned();
            if path.is_empty() {
                path.push('/');
            }
            if let Some(query) = target.query() {
                path.push('?');
                path.push_str(query);
            }
            headers.push(("x-relay-path".into(), path));
        }
    }
    relay_url.to_owned()
}

/// The URL to dial and the headers to add so a request for `target` leaves through `relay`.
pub fn relay_hop(
    relay: &str,
    target: &str,
) -> Result<(Url, Vec<(HeaderName, HeaderValue)>), String> {
    let mut hop = Vec::new();
    let dialled = apply_relay(relay, target, &mut hop);
    let url = dialled.parse().map_err(|_| "invalid relay URL".to_owned())?;
    let headers = hop
        .into_iter()
        .map(|(name, value)| {
            Ok((
                HeaderName::try_from(name).map_err(|error| error.to_string())?,
                HeaderValue::from_str(&value).map_err(|_| "invalid relay header".to_owned())?,
            ))
        })
        .collect::<Result<_, String>>()?;
    Ok((url, headers))
}

/// A reqwest client plus the edge relay its requests must leave through, if any.
#[derive(Clone, Debug)]
pub struct EgressClient {
    client: reqwest::Client,
    relay: Option<String>,
}

impl EgressClient {
    /// `relay` is the edge relay's URL; `client` dials it (or the target when there is none).
    pub fn new(client: reqwest::Client, relay: Option<String>) -> Self {
        Self { client, relay }
    }

    pub fn direct(client: reqwest::Client) -> Self {
        Self::new(client, None)
    }

    /// The same relay around another underlying client.
    pub fn with_client(&self, client: reqwest::Client) -> Self {
        Self::new(client, self.relay.clone())
    }

    /// What this client really dials for a request addressed to `target`: the relay when there
    /// is one. SSRF validation, DNS pinning and proxy selection (`Egress`) judge this host.
    pub fn dial_url<'a>(&'a self, target: &'a str) -> &'a str {
        self.relay.as_deref().unwrap_or(target)
    }

    /// Starts a request for `url`; behind a relay it is addressed to the relay, naming `url` in
    /// the relay headers. An unusable URL or relay surfaces as the builder's own error on send,
    /// never as a request that skipped the relay.
    pub fn request(&self, method: Method, url: impl IntoUrl) -> RequestBuilder {
        let Some(relay) = &self.relay else {
            return self.client.request(method, url);
        };
        let hop = url
            .into_url()
            .map_err(|error| error.to_string())
            .and_then(|target| relay_hop(relay, target.as_str()));
        match hop {
            Ok((url, headers)) => headers
                .into_iter()
                .fold(self.client.request(method, url), |request, (name, value)| {
                    request.header(name, value)
                }),
            Err(_) => self.client.request(method, ""),
        }
    }

    pub fn get(&self, url: impl IntoUrl) -> RequestBuilder {
        self.request(Method::GET, url)
    }

    pub fn post(&self, url: impl IntoUrl) -> RequestBuilder {
        self.request(Method::POST, url)
    }

    pub fn put(&self, url: impl IntoUrl) -> RequestBuilder {
        self.request(Method::PUT, url)
    }

    pub fn delete(&self, url: impl IntoUrl) -> RequestBuilder {
        self.request(Method::DELETE, url)
    }
}

impl From<reqwest::Client> for EgressClient {
    fn from(client: reqwest::Client) -> Self {
        Self::direct(client)
    }
}

impl From<std::sync::Arc<reqwest::Client>> for EgressClient {
    fn from(client: std::sync::Arc<reqwest::Client>) -> Self {
        Self::direct((*client).clone())
    }
}

/// What a helper that talks to a provider on a connection's behalf needs of its client, so one
/// body serves a plain client and an [`EgressClient`] alike.
pub trait Dial {
    fn request(&self, method: Method, url: impl IntoUrl) -> RequestBuilder;

    fn get(&self, url: impl IntoUrl) -> RequestBuilder {
        self.request(Method::GET, url)
    }

    fn post(&self, url: impl IntoUrl) -> RequestBuilder {
        self.request(Method::POST, url)
    }
}

impl Dial for reqwest::Client {
    fn request(&self, method: Method, url: impl IntoUrl) -> RequestBuilder {
        reqwest::Client::request(self, method, url)
    }
}

impl<T: Dial> Dial for std::sync::Arc<T> {
    fn request(&self, method: Method, url: impl IntoUrl) -> RequestBuilder {
        (**self).request(method, url)
    }
}

impl Dial for EgressClient {
    fn request(&self, method: Method, url: impl IntoUrl) -> RequestBuilder {
        EgressClient::request(self, method, url)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// A loopback HTTP server that records the head of the last request and answers 200.
    async fn recording_server() -> (String, Arc<Mutex<String>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(String::new()));
        let record = seen.clone();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut buffer = vec![0; 8192];
                let read = stream.read(&mut buffer).await.unwrap_or(0);
                *record.lock().unwrap() = String::from_utf8_lossy(&buffer[..read]).to_lowercase();
                let _ = stream
                    .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok")
                    .await;
            }
        });
        (url, seen)
    }

    #[tokio::test]
    async fn relay_client_dials_the_relay_and_names_the_target() {
        let (relay, seen) = recording_server().await;
        let client = EgressClient::new(reqwest::Client::new(), Some(relay));
        let response = client
            .post("https://provider.example:8443/v1/render?x=1")
            .body("payload")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        let head = seen.lock().unwrap().clone();
        assert!(head.starts_with("post / http/1.1"), "{head}");
        assert!(head.contains("x-relay-target: https://provider.example:8443"), "{head}");
        assert!(head.contains("x-relay-path: /v1/render?x=1"), "{head}");
    }

    #[tokio::test]
    async fn plain_client_leaves_the_request_untouched() {
        let (origin, seen) = recording_server().await;
        let client = EgressClient::direct(reqwest::Client::new());
        client.get(format!("{origin}/ping")).send().await.unwrap();
        let head = seen.lock().unwrap().clone();
        assert!(head.starts_with("get /ping http/1.1"), "{head}");
        assert!(!head.contains("x-relay-target"), "{head}");
    }

    #[tokio::test]
    async fn relay_with_unusable_target_sends_nothing() {
        let (relay, seen) = recording_server().await;
        let client = EgressClient::new(reqwest::Client::new(), Some(relay));
        assert!(client.get("not a url").send().await.is_err());
        assert!(seen.lock().unwrap().is_empty());
    }
}
