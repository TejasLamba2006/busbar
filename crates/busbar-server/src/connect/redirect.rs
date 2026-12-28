//! Go `connect_redirect.go`: the one HTTP client the connect flow may use.
//!
//! Redirects are followed here, not by the HTTP library: the policy has to see
//! the credential headers and the body of the request that is being redirected,
//! which a library redirect hook does not expose. The loop follows `net/http`:
//! 301/302/303 turn the request into a GET without a body, 307/308 replay the
//! method and body, and the `Cookie`/`Authorization` headers are dropped when the
//! host leaves the initial host's domain.

use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use http::{HeaderMap, Method, header};
use url::{Host, Url};

use super::{
    errors::{ConnectError, Kind},
    validate::{AssertPublic, ConnectEndpoint, default_assert_public, normalize_connect_host},
};

/// Bounds the whole redirect chain, not one hop.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// The hop ceiling: five is already unusual for an API endpoint.
pub const MAX_CONNECT_REDIRECTS: usize = 5;

/// No connect response is larger than a key list; a bigger body is a hostile server.
const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;

/// The trust boundary for a connect request: scheme, canonical hostname and
/// effective port. A different port is a different origin, even on one address.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Origin {
    pub scheme: String,
    pub host: String,
    pub port: String,
}

impl Origin {
    pub fn new(scheme: &str, host: &str, port: &str) -> Self {
        Self {
            scheme: scheme.to_owned(),
            host: host.to_owned(),
            port: port.to_owned(),
        }
    }
}

/// Go `OriginOf`: built the way the canonical form is, so a validated endpoint
/// and a redirect target are compared on equal terms.
pub fn origin_of(url: &Url) -> Origin {
    let host = match url.host() {
        Some(Host::Domain(domain)) => normalize_connect_host(domain),
        Some(Host::Ipv4(ip)) => ip.to_string(),
        Some(Host::Ipv6(ip)) => ip.to_string(),
        None => String::new(),
    };
    Origin {
        scheme: url.scheme().to_ascii_lowercase(),
        host,
        port: url
            .port_or_known_default()
            .map(|port| port.to_string())
            .unwrap_or_default(),
    }
}

/// A URL for an error message, without its userinfo: the password must never be printed.
pub fn redact_url(url: &Url) -> String {
    let mut clean = url.clone();
    let _ = clean.set_username("");
    let _ = clean.set_password(None);
    clean.to_string()
}

#[derive(Debug, Clone)]
pub struct ConnectRequest {
    pub method: Method,
    pub url: Url,
    pub headers: HeaderMap,
    /// Empty means no body.
    pub body: Vec<u8>,
}

impl ConnectRequest {
    pub fn new(method: Method, url: &str) -> Result<Self, ConnectError> {
        let url = Url::parse(url)
            .map_err(|error| ConnectError::new(Kind::InvalidUrl, format!("build request: {error}")))?;
        Ok(Self {
            method,
            url,
            headers: HeaderMap::new(),
            body: Vec::new(),
        })
    }

    fn header(&self, name: header::HeaderName) -> bool {
        self.headers.get(name).is_some_and(|value| !value.is_empty())
    }
}

#[derive(Debug, Clone)]
pub struct ConnectResponse {
    pub status: u16,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

/// Go `http.RoundTripper`: one request, one response, no redirect handling.
#[async_trait]
pub trait Transport: Send + Sync {
    async fn round_trip(&self, request: &ConnectRequest) -> Result<ConnectResponse, String>;
}

/// The production transport. The client is built on first use so that creating
/// a `ConnectClient` (as a dry run does) never loads TLS roots.
#[derive(Default)]
pub struct ReqwestTransport {
    client: std::sync::OnceLock<Result<reqwest::Client, String>>,
}

/// The error chain below the top-level reqwest message, which repeats the URL.
fn describe(error: &reqwest::Error) -> String {
    let mut parts = Vec::new();
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        parts.push(cause.to_string());
        source = cause.source();
    }
    if parts.is_empty() {
        error.to_string()
    } else {
        parts.join(": ")
    }
}

#[async_trait]
impl Transport for ReqwestTransport {
    async fn round_trip(&self, request: &ConnectRequest) -> Result<ConnectResponse, String> {
        let client = self
            .client
            .get_or_init(|| {
                reqwest::Client::builder()
                    .redirect(reqwest::redirect::Policy::none())
                    .build()
                    .map_err(|error| error.to_string())
            })
            .as_ref()
            .map_err(Clone::clone)?;
        let mut builder = client
            .request(request.method.clone(), request.url.clone())
            .headers(request.headers.clone());
        if !request.body.is_empty() {
            builder = builder.body(request.body.clone());
        }
        let mut response = builder.send().await.map_err(|error| describe(&error))?;
        let status = response.status().as_u16();
        let headers = response.headers().clone();
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|error| describe(&error))? {
            if body.len() + chunk.len() > MAX_BODY_BYTES {
                return Err("response body too large".into());
            }
            body.extend_from_slice(&chunk);
        }
        Ok(ConnectResponse {
            status,
            headers,
            body,
        })
    }
}

/// Go's `url.Error` rendering: `Get "https://host": reason`. The URL is redacted.
fn transport_error(method: &Method, url: &Url, reason: impl std::fmt::Display) -> ConnectError {
    let method = method.as_str();
    let (first, rest) = method.split_at(1);
    ConnectError::other(format!(
        "{}{} \"{}\": {reason}",
        first.to_ascii_uppercase(),
        rest.to_ascii_lowercase(),
        redact_url(url)
    ))
}

fn req_has_credential(request: &ConnectRequest) -> bool {
    request.header(header::COOKIE) || request.header(header::AUTHORIZATION)
}

/// Any non-empty body counts: the cost of a false positive is one refused
/// redirect, the cost of a false negative is the password.
fn req_has_body(requests: &[&ConnectRequest]) -> bool {
    requests.iter().any(|request| !request.body.is_empty())
}

/// Go `redirectBehavior`: the method of the next hop and whether it carries the
/// body, or `None` when the response is not a followable redirect.
fn redirect_behavior(method: &Method, status: u16) -> Option<(Method, bool)> {
    match status {
        301..=303 => {
            let next = if method == Method::GET || method == Method::HEAD {
                method.clone()
            } else {
                Method::GET
            };
            Some((next, false))
        }
        307 | 308 => Some((method.clone(), true)),
        _ => None,
    }
}

fn is_domain_or_subdomain(sub: &str, parent: &str) -> bool {
    sub == parent || sub.strip_suffix(parent).is_some_and(|rest| rest.ends_with('.'))
}

/// Go `shouldCopyHeaderOnRedirect`: sensitive headers follow only within the
/// initial host's domain.
fn copy_headers(initial: &ConnectRequest, next: &Url, include_body: bool) -> HeaderMap {
    let same_domain = match (initial.url.host_str(), next.host_str()) {
        (Some(from), Some(to)) => {
            is_domain_or_subdomain(&to.to_ascii_lowercase(), &from.to_ascii_lowercase())
        }
        _ => false,
    };
    let mut headers = HeaderMap::new();
    for (name, value) in &initial.headers {
        let sensitive = [
            header::AUTHORIZATION,
            header::WWW_AUTHENTICATE,
            header::COOKIE,
            header::HeaderName::from_static("cookie2"),
        ]
        .contains(name);
        let body_header = [
            header::CONTENT_ENCODING,
            header::CONTENT_LANGUAGE,
            header::CONTENT_LOCATION,
            header::CONTENT_TYPE,
            header::CONTENT_LENGTH,
        ]
        .contains(name);
        if (sensitive && !same_domain) || (body_header && !include_body) {
            continue;
        }
        headers.append(name.clone(), value.clone());
    }
    headers
}

/// The client for every request in the connect flow. There is no cookie jar: a
/// jar replays cookies on its own, across requests this code never inspected, so
/// the cookie is attached per request by the code that knows the origin.
pub struct ConnectClient {
    transport: Arc<dyn Transport>,
    allowed: Origin,
    assert_public: AssertPublic,
}

impl ConnectClient {
    /// Go `NewConnectClient`. `assert_public` is the step-8 seam; `None` means the
    /// production guard, applied to every redirect hop.
    pub fn new(
        transport: Option<Arc<dyn Transport>>,
        endpoint: &ConnectEndpoint,
        assert_public: Option<AssertPublic>,
    ) -> Self {
        Self {
            transport: transport.unwrap_or_else(|| Arc::new(ReqwestTransport::default())),
            allowed: Url::parse(&endpoint.url)
                .map(|url| origin_of(&url))
                .unwrap_or_default(),
            assert_public: assert_public.unwrap_or_else(default_assert_public),
        }
    }

    pub fn timeout(&self) -> Duration {
        CONNECT_TIMEOUT
    }

    /// Go `DoConnect`: sends one request, follows redirects through the policy
    /// and returns errors whose URLs are redacted.
    pub async fn do_request(&self, request: ConnectRequest) -> Result<ConnectResponse, ConnectError> {
        let method = request.method.clone();
        let url = request.url.clone();
        match tokio::time::timeout(CONNECT_TIMEOUT, self.follow(request)).await {
            Ok(result) => result,
            Err(_) => Err(transport_error(
                &method,
                &url,
                "context deadline exceeded (Client.Timeout exceeded while awaiting headers)",
            )),
        }
    }

    async fn follow(&self, first: ConnectRequest) -> Result<ConnectResponse, ConnectError> {
        let mut sent = vec![first];
        loop {
            let current = &sent[sent.len() - 1];
            let response = self
                .transport
                .round_trip(current)
                .await
                .map_err(|reason| transport_error(&current.method, &current.url, reason))?;
            let Some((method, include_body)) = redirect_behavior(&current.method, response.status)
            else {
                return Ok(response);
            };
            let location = response
                .headers
                .get(header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .filter(|value| !value.is_empty());
            // A 3xx without a Location is returned as is, like net/http.
            let Some(location) = location else {
                return Ok(response);
            };
            let target = current.url.join(location).map_err(|_| {
                transport_error(&current.method, &current.url, "failed to parse Location header")
            })?;
            let initial = &sent[0];
            let next = ConnectRequest {
                method,
                headers: copy_headers(initial, &target, include_body),
                body: if include_body { initial.body.clone() } else { Vec::new() },
                url: target,
            };
            if let Err(error) = self.check_redirect(&next, &sent).await {
                let text = transport_error(&current.method, &next.url, &error).to_string();
                return Err(ConnectError::with_kind(error.kind(), text));
            }
            sent.push(next);
        }
    }

    /// Go `ConnectRedirectPolicy`. Both rules are invariants: a downgrade is
    /// never allowed, and the origin never changes while a credential is
    /// attached, in a header or in the body (net/http replays a 307/308 body
    /// verbatim to the new origin, and the password travels in the body). The
    /// previous request is inspected as well, because the headers of the new
    /// one are already stripped on a hostname change.
    async fn check_redirect(
        &self,
        next_request: &ConnectRequest,
        via: &[ConnectRequest],
    ) -> Result<(), ConnectError> {
        if via.len() >= MAX_CONNECT_REDIRECTS {
            return Err(ConnectError::new(
                Kind::TooManyRedirects,
                format!("stopped after {MAX_CONNECT_REDIRECTS} redirects"),
            ));
        }
        let previous = &via[via.len() - 1];
        let (prev, next) = (&previous.url, &next_request.url);

        // (a) Never downgrade.
        if prev.scheme().eq_ignore_ascii_case("https") && !next.scheme().eq_ignore_ascii_case("https") {
            return Err(ConnectError::new(
                Kind::RedirectDowngrade,
                format!("{} -> {}", redact_url(prev), redact_url(next)),
            ));
        }
        // (a2) A Location is server-controlled: a userinfo there would make the
        // client send credentials to a host the user never named.
        if !next.username().is_empty() || next.password().is_some() {
            return Err(ConnectError::new(Kind::UserinfoNotAllowed, "redirect target"));
        }
        let next_origin = origin_of(next);
        // (b) Never change origin while carrying a credential.
        if next_origin != self.allowed
            && (req_has_credential(next_request)
                || req_has_credential(previous)
                || req_has_body(&[next_request, previous]))
        {
            return Err(ConnectError::new(
                Kind::RedirectCrossOrigin,
                format!("{} -> {}", redact_url(prev), redact_url(next)),
            ));
        }
        // (c) Every hop is validated the way the first URL was: step 8 is the
        // only layer that resolves DNS.
        if next_origin != self.allowed
            && let Err(error) = self.assert_public.check(next.as_str()).await
        {
            return Err(ConnectError::new(
                Kind::BlockedHost,
                format!("redirect target {}: {error}", redact_url(next)),
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    };

    use super::*;
    use crate::connect::{
        testsupport::{redirect, respond, serve},
        validate::guard_fn,
    };

    fn endpoint(url: &str) -> ConnectEndpoint {
        ConnectEndpoint {
            url: url.trim_end_matches('/').to_owned(),
            step8_skipped: false,
        }
    }

    fn allow_all_public() -> Option<AssertPublic> {
        Some(guard_fn(|_| Ok(())))
    }

    fn client_for(url: &str) -> ConnectClient {
        ConnectClient::new(None, &endpoint(url), allow_all_public())
    }

    fn get(url: &str) -> ConnectRequest {
        ConnectRequest::new(Method::GET, url).unwrap()
    }

    fn with_credential(url: &str) -> ConnectRequest {
        let mut request = get(url);
        request.headers.insert(header::COOKIE, "auth_token=SECRET".parse().unwrap());
        request.headers.insert(header::AUTHORIZATION, "Bearer TOKEN".parse().unwrap());
        request
    }

    fn counter() -> (Arc<AtomicUsize>, Arc<AtomicUsize>) {
        let hits = Arc::new(AtomicUsize::new(0));
        (hits.clone(), hits)
    }

    type Answer = Box<dyn Fn(&ConnectRequest) -> Result<ConnectResponse, String> + Send + Sync>;

    /// Answers from a closure and keeps every URL it was asked for.
    struct Stub {
        answer: Answer,
        seen: Mutex<Vec<String>>,
    }

    impl Stub {
        fn new(
            answer: impl Fn(&ConnectRequest) -> Result<ConnectResponse, String> + Send + Sync + 'static,
        ) -> Arc<Self> {
            Arc::new(Self {
                answer: Box::new(answer),
                seen: Mutex::new(Vec::new()),
            })
        }
        fn seen(&self) -> Vec<String> {
            self.seen.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl Transport for Stub {
        async fn round_trip(&self, request: &ConnectRequest) -> Result<ConnectResponse, String> {
            self.seen.lock().unwrap().push(request.url.to_string());
            (self.answer)(request)
        }
    }

    fn stub_redirect(status: u16, location: &str) -> Result<ConnectResponse, String> {
        let mut headers = HeaderMap::new();
        headers.insert(header::LOCATION, location.parse().unwrap());
        Ok(ConnectResponse { status, headers, body: Vec::new() })
    }

    fn stub_ok() -> Result<ConnectResponse, String> {
        Ok(ConnectResponse { status: 200, headers: HeaderMap::new(), body: Vec::new() })
    }

    // The checks run before the request leaves, so an https origin is exercised
    // through a stub transport rather than a TLS server.
    // go: internal/clientconfig/connect_redirect_test.go::TestConnectRedirect_RejectsHTTPSDowngrade
    #[tokio::test]
    async fn connect_redirect_rejects_https_downgrade() {
        let stub = Stub::new(|request| {
            if request.url.scheme() == "https" {
                stub_redirect(302, "http://127.0.0.1:9/next")
            } else {
                stub_ok()
            }
        });
        let client = ConnectClient::new(
            Some(stub.clone()),
            &endpoint("https://localhost:8443"),
            allow_all_public(),
        );
        let error = client.do_request(with_credential("https://localhost:8443")).await.unwrap_err();
        assert!(error.is(Kind::RedirectDowngrade), "{error}");
        assert_eq!(stub.seen(), ["https://localhost:8443/"], "plaintext server was reached");
    }

    // go: internal/clientconfig/connect_redirect_test.go::TestConnectRedirect_RejectsDowngradeOnSecondHop
    #[tokio::test]
    async fn connect_redirect_rejects_downgrade_on_second_hop() {
        let stub = Stub::new(|request| match request.url.path() {
            "/first" => stub_redirect(302, "/second"),
            "/second" => stub_redirect(302, "http://127.0.0.1:9/down"),
            _ => stub_ok(),
        });
        let client = ConnectClient::new(
            Some(stub.clone()),
            &endpoint("https://localhost:8443"),
            allow_all_public(),
        );
        let error = client
            .do_request(with_credential("https://localhost:8443/first"))
            .await
            .unwrap_err();
        assert!(error.is(Kind::RedirectDowngrade), "{error}");
        assert_eq!(
            stub.seen(),
            ["https://localhost:8443/first", "https://localhost:8443/second"]
        );
    }

    // Net/http strips headers on a hostname change and on nothing else, so this
    // is the only thing standing between the cookie and server B.
    // go: internal/clientconfig/connect_redirect_test.go::TestConnectRedirect_RejectsPortChangeWithCredential
    #[tokio::test]
    async fn connect_redirect_rejects_port_change_with_credential() {
        let (b_hits, b_count) = counter();
        let b = serve(move |_| {
            b_count.fetch_add(1, Ordering::SeqCst);
            async { respond(200, "") }
        })
        .await;
        let a = serve(move |_| {
            let location = format!("{b}/stolen");
            async move { redirect(302, &location) }
        })
        .await;
        let error = client_for(&a).do_request(with_credential(&a)).await.unwrap_err();
        assert!(error.is(Kind::RedirectCrossOrigin), "{error}");
        assert_eq!(b_hits.load(Ordering::SeqCst), 0, "second origin was reached");
    }

    // go: internal/clientconfig/connect_redirect_test.go::TestConnectRedirect_RejectsHostnameChangeWithCredential
    #[tokio::test]
    async fn connect_redirect_rejects_hostname_change_with_credential() {
        let b = serve(|_| async { respond(200, "") }).await;
        let b_port = Url::parse(&b).unwrap().port().unwrap();
        let a = serve(move |_| {
            let location = format!("http://localhost:{b_port}/stolen");
            async move { redirect(302, &location) }
        })
        .await;
        let error = client_for(&a).do_request(with_credential(&a)).await.unwrap_err();
        assert!(error.is(Kind::RedirectCrossOrigin), "{error}");
    }

    // The ceiling is five, lower than net/http's ten.
    // go: internal/clientconfig/connect_redirect_test.go::TestConnectRedirect_StopsAfterFiveHops
    #[tokio::test]
    async fn connect_redirect_stops_after_five_hops() {
        let (hits, count) = counter();
        let srv = serve(move |_| {
            let n = count.fetch_add(1, Ordering::SeqCst) + 1;
            async move {
                if n > 10 {
                    respond(200, "")
                } else {
                    redirect(302, "/loop")
                }
            }
        })
        .await;
        let error = client_for(&srv).do_request(get(&srv)).await.unwrap_err();
        assert!(error.is(Kind::TooManyRedirects), "{error}");
        assert!(hits.load(Ordering::SeqCst) <= 5, "server saw {} requests", hits.load(Ordering::SeqCst));
    }

    // The policy blocks the leak, not redirects themselves.
    // go: internal/clientconfig/connect_redirect_test.go::TestConnectRedirect_AllowsSameOriginWithoutCredential
    #[tokio::test]
    async fn connect_redirect_allows_same_origin_without_credential() {
        let (finals, count) = counter();
        let srv = serve(move |request| {
            let path = request.uri().path().to_owned();
            if path == "/final" {
                count.fetch_add(1, Ordering::SeqCst);
            }
            async move {
                if path == "/start" {
                    redirect(302, "/final")
                } else {
                    respond(200, "")
                }
            }
        })
        .await;
        let response = client_for(&srv)
            .do_request(get(&format!("{srv}/start")))
            .await
            .expect("same-origin redirect refused");
        assert_eq!(response.status, 200);
        assert_eq!(finals.load(Ordering::SeqCst), 1);
    }

    // There is no jar to configure in Rust, so the property is checked on the
    // wire: the target sees an empty header even on a same-origin redirect.
    // go: internal/clientconfig/connect_redirect_test.go::TestConnectRedirect_JarIsNilSoCookiesDoNotSurvive
    #[tokio::test]
    async fn connect_redirect_cookies_do_not_survive_without_a_jar() {
        let seen = Arc::new(Mutex::new((String::new(), String::new())));
        let record = seen.clone();
        let srv = serve(move |request| {
            let path = request.uri().path().to_owned();
            let value = |name: header::HeaderName| {
                request
                    .headers()
                    .get(name)
                    .and_then(|value| value.to_str().ok())
                    .unwrap_or_default()
                    .to_owned()
            };
            if path == "/target" {
                *record.lock().unwrap() = (value(header::COOKIE), value(header::AUTHORIZATION));
            }
            async move {
                if path == "/start" {
                    redirect(302, "/target")
                } else {
                    respond(200, "")
                }
            }
        })
        .await;
        client_for(&srv).do_request(get(&format!("{srv}/start"))).await.expect("redirect failed");
        let (cookie, authorization) = seen.lock().unwrap().clone();
        assert!(cookie.is_empty() && authorization.is_empty(), "target saw {cookie:?} {authorization:?}");
    }

    // go: internal/clientconfig/connect_redirect_test.go::TestConnectClient_Timeout
    #[test]
    fn connect_client_timeout() {
        let client = ConnectClient::new(None, &ConnectEndpoint::default(), allow_all_public());
        assert_eq!(client.timeout(), CONNECT_TIMEOUT);
        assert_eq!(client.allowed, Origin::default());
    }

    // go: internal/clientconfig/connect_redirect_test.go::TestOriginOf
    #[test]
    fn origin_of_cases() {
        for (raw, want) in [
            ("https://example.com/a", Origin::new("https", "example.com", "443")),
            ("https://example.com:443/a", Origin::new("https", "example.com", "443")),
            ("HTTPS://Example.COM./", Origin::new("https", "example.com", "443")),
            ("http://127.0.0.1:20128", Origin::new("http", "127.0.0.1", "20128")),
            ("http://[::1]:20128", Origin::new("http", "::1", "20128")),
            ("http://example.com", Origin::new("http", "example.com", "80")),
        ] {
            assert_eq!(origin_of(&Url::parse(raw).unwrap()), want, "{raw}");
        }
    }

    // go: internal/clientconfig/connect_redirect_test.go::TestReqHasCredential
    #[test]
    fn req_has_credential_cases() {
        for (cookie, bearer, want) in [
            ("", "", false),
            ("auth_token=x", "", true),
            ("", "Bearer x", true),
            ("auth_token=x", "Bearer x", true),
        ] {
            let mut request = get("https://example.com/");
            if !cookie.is_empty() {
                request.headers.insert(header::COOKIE, cookie.parse().unwrap());
            }
            if !bearer.is_empty() {
                request.headers.insert(header::AUTHORIZATION, bearer.parse().unwrap());
            }
            assert_eq!(req_has_credential(&request), want, "{cookie:?} {bearer:?}");
        }
    }

    // The dashboard password travels in the request BODY, and a 307/308 replays
    // the body to the target: a header-only check let it reach a host the user
    // never named.
    // go: internal/clientconfig/connect_redirect_test.go::TestConnectRedirect_RejectsBodyCredentialReplay
    #[tokio::test]
    async fn connect_redirect_rejects_body_credential_replay() {
        let (evil_hits, count) = counter();
        let evil_body = Arc::new(Mutex::new(String::new()));
        let record = evil_body.clone();
        let evil = serve(move |request| {
            count.fetch_add(1, Ordering::SeqCst);
            let record = record.clone();
            async move {
                let bytes = axum::body::to_bytes(request.into_body(), 1 << 16).await.unwrap();
                *record.lock().unwrap() = String::from_utf8_lossy(&bytes).into_owned();
                respond(200, "")
            }
        })
        .await;
        let gw = serve(move |_| {
            let location = format!("{evil}/collect");
            async move { redirect(307, &location) }
        })
        .await;
        let mut request = ConnectRequest::new(Method::POST, &format!("{gw}/api/auth/login")).unwrap();
        request.body = br#"{"password":"S3CRET-DASHBOARD-PW"}"#.to_vec();
        let error = client_for(&gw).do_request(request).await.unwrap_err();
        assert!(error.is(Kind::RedirectCrossOrigin), "{error}");
        assert_eq!(evil_hits.load(Ordering::SeqCst), 0);
        assert!(!evil_body.lock().unwrap().contains("S3CRET-DASHBOARD-PW"));
    }

    // A redirect target must be validated the way the first URL was.
    // go: internal/clientconfig/connect_redirect_test.go::TestConnectRedirect_RunsTargetThroughSSRFGuard
    #[tokio::test]
    async fn connect_redirect_runs_target_through_ssrf_guard() {
        let (internal_hits, count) = counter();
        let internal = serve(move |_| {
            count.fetch_add(1, Ordering::SeqCst);
            async { respond(200, "") }
        })
        .await;
        let gw = serve({
            let internal = internal.clone();
            move |_| {
                let location = format!("{internal}/latest/meta-data/");
                async move { redirect(302, &location) }
            }
        })
        .await;
        let guarded = Arc::new(Mutex::new(Vec::<String>::new()));
        let record = guarded.clone();
        let internal_host = Url::parse(&internal).unwrap().authority().to_owned();
        let guard = guard_fn(move |url| {
            record.lock().unwrap().push(url.to_owned());
            if url.contains(&internal_host) {
                Err(ConnectError::other("blocked URL: internal host"))
            } else {
                Ok(())
            }
        });
        let client = ConnectClient::new(None, &endpoint(&gw), Some(guard));
        let error = client.do_request(get(&gw)).await.unwrap_err();
        assert!(error.is(Kind::BlockedHost), "{error}");
        assert_eq!(internal_hits.load(Ordering::SeqCst), 0);
        assert!(!guarded.lock().unwrap().is_empty(), "the SSRF guard was never called");
    }

    // The error lands in the CLI's stderr and in every log that captured it.
    // go: internal/clientconfig/connect_redirect_test.go::TestConnectRedirect_ErrorsDoNotEchoUserinfo
    #[tokio::test]
    async fn connect_redirect_errors_do_not_echo_userinfo() {
        let evil = serve(|_| async { respond(200, "") }).await;
        let evil_host = Url::parse(&evil).unwrap().authority().to_owned();
        let gw = serve(move |_| {
            let location = format!("http://admin:S3CRET-TOKEN@{evil_host}/collect");
            async move { redirect(307, &location) }
        })
        .await;
        let error = client_for(&gw).do_request(get(&gw)).await.unwrap_err();
        assert!(!error.to_string().contains("S3CRET-TOKEN"), "error echoed the password: {error}");
        assert!(error.is(Kind::UserinfoNotAllowed), "{error}");
    }
}
