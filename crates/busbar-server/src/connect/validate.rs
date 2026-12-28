//! Go `connect_url.go`: the validation steps a server URL passes before any
//! request is built. The parse follows Go's `net/url` on the points the steps
//! depend on (userinfo, host, port, path), because the `url` crate's WHATWG
//! parser would answer differently for several of them (`https://@host`,
//! `host:0443`, `%2e%2e`).

use std::{future::Future, net::IpAddr, pin::Pin, sync::Arc};

use super::errors::{ConnectError, Kind};

/// Go `DryRunStep8Notice`, printed when the DNS/SSRF step was skipped.
pub const DRY_RUN_STEP8_NOTICE: &str =
    "Kiểm tra DNS/SSRF (bước 8): BỎ QUA — cần mạng, không chạy trong --dry-run.";

pub type GuardFuture<'a> = Pin<Box<dyn Future<Output = Result<(), ConnectError>> + Send + 'a>>;

/// Step 8: reports whether a URL's host may be contacted. A trait object so a
/// test can inject a stub instead of resolving DNS.
pub trait PublicGuard: Send + Sync {
    fn check<'a>(&'a self, url: &'a str) -> GuardFuture<'a>;
}

pub type AssertPublic = Arc<dyn PublicGuard>;

struct Production;

impl PublicGuard for Production {
    fn check<'a>(&'a self, url: &'a str) -> GuardFuture<'a> {
        Box::pin(async move {
            busbar_api::media::clientconfig::assert_public_url(url)
                .await
                .map_err(|reason| ConnectError::new(Kind::BlockedHost, reason))
        })
    }
}

struct SyncFn<F>(F);

impl<F: Fn(&str) -> Result<(), ConnectError> + Send + Sync> PublicGuard for SyncFn<F> {
    fn check<'a>(&'a self, url: &'a str) -> GuardFuture<'a> {
        let verdict = (self.0)(url);
        Box::pin(async move { verdict })
    }
}

/// Go `DefaultAssertPublic`: the existing SSRF guard, which resolves DNS.
pub fn default_assert_public() -> AssertPublic {
    Arc::new(Production)
}

/// A guard from a plain closure.
pub fn guard_fn<F>(f: F) -> AssertPublic
where
    F: Fn(&str) -> Result<(), ConnectError> + Send + Sync + 'static,
{
    Arc::new(SyncFn(f))
}

#[derive(Clone, Default)]
pub struct ConnectUrlOptions {
    /// Plaintext HTTP, on a loopback host only.
    pub allow_insecure: bool,
    /// Skips step 8, the only step that touches the network.
    pub dry_run: bool,
    /// `None` means the production guard.
    pub assert_public: Option<AssertPublic>,
}

/// One canonical URL, and the one thing that was deliberately not checked.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ConnectEndpoint {
    /// `scheme://host[:port]`, no trailing slash: the only form later code may
    /// build a request from.
    pub url: String,
    /// True under dry-run for a public host: step 8 did not run.
    pub step8_skipped: bool,
}

struct Parsed {
    userinfo: bool,
    host: String,
    port: String,
    query: String,
    fragment: String,
    path: String,
}

fn unhex(c: u8) -> Option<u8> {
    char::from(c).to_digit(16).map(|d| d as u8)
}

/// Go `unescape`: percent-decoding that refuses a malformed escape and, for a
/// host, the ASCII characters and escapes a host name cannot hold.
fn unescape(s: &str, host: bool) -> Result<String, String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if c == b'%' {
            let pair = bytes.get(i + 1..i + 3).and_then(|pair| {
                Some((unhex(pair[0])?, unhex(pair[1])?))
            });
            let Some((hi, lo)) = pair else {
                let end = (i + 3).min(bytes.len());
                return Err(format!(
                    "invalid URL escape {:?}",
                    String::from_utf8_lossy(&bytes[i..end])
                ));
            };
            if host && hi < 8 && &bytes[i..i + 3] != b"%25" {
                return Err(format!(
                    "invalid URL escape {:?}",
                    String::from_utf8_lossy(&bytes[i..i + 3])
                ));
            }
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        if host && c < 0x80 && !host_char_ok(c) {
            return Err(format!("invalid character {:?} in host name", char::from(c)));
        }
        out.push(c);
        i += 1;
    }
    Ok(String::from_utf8_lossy(&out).into_owned())
}

fn host_char_ok(c: u8) -> bool {
    c.is_ascii_alphanumeric() || b"-_.~!$&'()*+,;=:[]<>\"".contains(&c)
}

fn valid_userinfo(s: &str) -> bool {
    s.chars()
        .all(|c| c.is_ascii_alphanumeric() || "-._:~!$&'()*+,;=%@".contains(c))
}

fn valid_optional_port(s: &str) -> bool {
    s.strip_prefix(':')
        .is_some_and(|digits| digits.bytes().all(|b| b.is_ascii_digit()))
}

fn parse_host(host: &str) -> Result<String, String> {
    let colon_port = if host.starts_with('[') {
        let end = host.rfind(']').ok_or("missing ']' in host")?;
        &host[end + 1..]
    } else {
        host.rfind(':').map_or("", |i| &host[i..])
    };
    if !colon_port.is_empty() && !valid_optional_port(colon_port) {
        return Err(format!("invalid port {colon_port:?} after host"));
    }
    unescape(host, true)
}

/// Go `URL.Hostname` / `URL.Port` over the decoded host.
fn split_host_port(host_port: &str) -> (String, String) {
    let mut host = host_port;
    let mut port = "";
    if let Some(colon) = host_port.rfind(':')
        && valid_optional_port(&host_port[colon..])
    {
        host = &host_port[..colon];
        port = &host_port[colon + 1..];
    }
    let host = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    (host.to_owned(), port.to_owned())
}

/// Go `url.Parse` for a string that starts `http://` or `https://`.
fn parse_url(raw: &str) -> Result<Parsed, String> {
    if raw.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err("invalid control character in URL".into());
    }
    let (head, fragment) = raw.split_once('#').unwrap_or((raw, ""));
    unescape(fragment, false)?;
    let after_scheme = head
        .split_once("://")
        .map_or(head, |(_, rest)| rest);
    let (rest, query) = if after_scheme.ends_with('?') && after_scheme.matches('?').count() == 1 {
        (&after_scheme[..after_scheme.len() - 1], "")
    } else {
        after_scheme.split_once('?').unwrap_or((after_scheme, ""))
    };
    let (authority, path_raw) = rest.find('/').map_or((rest, ""), |i| rest.split_at(i));
    let (userinfo, host_part) = match authority.rfind('@') {
        Some(i) => {
            if !valid_userinfo(&authority[..i]) {
                return Err("net/url: invalid userinfo".into());
            }
            (true, &authority[i + 1..])
        }
        None => (false, authority),
    };
    let host_port = parse_host(host_part)?;
    let (host, port) = split_host_port(&host_port);
    Ok(Parsed {
        userinfo,
        host,
        port,
        query: query.to_owned(),
        fragment: fragment.to_owned(),
        path: unescape(path_raw, false)?,
    })
}

/// Text before `://` that may be a scheme: only the part before the first
/// `/ ? # @ :` can be one; the rest may be a password and never reaches an
/// error message.
pub fn scheme_hint(prefix: &str) -> &str {
    prefix
        .find(['/', '?', '#', '@', ':'])
        .map_or(prefix, |j| &prefix[..j])
}

/// Lower case, trailing dots removed: identical to the SSRF guard's `normalizeHost`.
pub fn normalize_connect_host(host: &str) -> String {
    host.trim_end_matches('.').to_lowercase()
}

/// `localhost`, or a literal address that is loopback. 0.0.0.0 is not: it means
/// "every interface".
pub fn is_loopback_host(host: &str) -> bool {
    if host == "localhost" {
        return true;
    }
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => ip.is_loopback(),
        Ok(IpAddr::V6(ip)) => {
            ip.is_loopback() || ip.to_ipv4_mapped().is_some_and(|mapped| mapped.is_loopback())
        }
        Err(_) => false,
    }
}

/// The Host field, dropping the port when it is the scheme's default.
fn canonical_host_port(host: &str, port: &str, scheme: &str) -> String {
    let port = if (scheme == "https" && port == "443") || (scheme == "http" && port == "80") {
        ""
    } else {
        port
    };
    let bracketed = if host.contains(':') {
        format!("[{host}]")
    } else {
        host.to_owned()
    };
    if port.is_empty() {
        bracketed
    } else {
        format!("{bracketed}:{port}")
    }
}

/// The nine validation steps: returns the canonical endpoint. Steps 0-7 are
/// pure; step 8 resolves DNS, runs only for a public host and is skipped under
/// dry-run.
pub async fn validate_connect_url(
    raw: &str,
    opts: &ConnectUrlOptions,
) -> Result<ConnectEndpoint, ConnectError> {
    // Step 0: normalise, then parse once.
    let raw = raw.replace('\0', "");
    let raw = raw.trim();
    let raw = if let Some(i) = raw.find("://") {
        // A scheme was typed: honour it so it can be refused by name.
        match raw[..i].to_lowercase().as_str() {
            "http" | "https" => raw.to_owned(),
            _ => {
                return Err(ConnectError::new(
                    Kind::UnsupportedScheme,
                    format!("{:?}", scheme_hint(&raw[..i])),
                ));
            }
        }
    } else {
        // Default to https, never http. "host:port" has no "://" and keeps its port.
        format!("https://{raw}")
    };
    let scheme = raw
        .split_once("://")
        .map_or("", |(scheme, _)| scheme)
        .to_lowercase();
    // The parse error is built from the reason only: the raw input may hold a password.
    let parsed = parse_url(&raw).map_err(|reason| ConnectError::new(Kind::InvalidUrl, reason))?;

    // Step 2: no userinfo, ever.
    if parsed.userinfo {
        return Err(ConnectError::bare(Kind::UserinfoNotAllowed));
    }
    // Step 3: no query, no fragment.
    if !parsed.query.is_empty() || !parsed.fragment.is_empty() {
        return Err(ConnectError::bare(Kind::QueryFragmentNotAllowed));
    }
    // Step 4: no path. The decoded path is compared, so "%2e%2e" is caught.
    if !parsed.path.is_empty() && parsed.path != "/" {
        return Err(ConnectError::bare(Kind::PathNotAllowed));
    }
    let host = parsed.host;
    if host.is_empty() {
        return Err(ConnectError::new(Kind::InvalidUrl, "empty host"));
    }
    // Step 5: port: no leading zero, not zero, inside 1-65535.
    let port = parsed.port;
    if !port.is_empty() {
        let in_range = port.parse::<u32>().is_ok_and(|n| (1..=65535).contains(&n));
        if (port.len() > 1 && port.starts_with('0')) || !in_range {
            return Err(ConnectError::new(Kind::InvalidPort, format!("{port:?}")));
        }
    }
    // Step 6: ASCII only; net/http would convert to punycode after every
    // decision here, which is where a homograph lives.
    if !host.is_ascii() {
        return Err(ConnectError::new(Kind::NonAsciiHostname, format!("{host:?}")));
    }
    let host = normalize_connect_host(&host);
    if host.is_empty() {
        return Err(ConnectError::new(Kind::InvalidUrl, "empty host"));
    }
    // Step 7: the HTTPS rule. The two conditions stay separate: --allow-insecure
    // relaxes plaintext only for a loopback destination.
    let loopback = is_loopback_host(&host);
    if scheme == "http" {
        if !loopback {
            return Err(ConnectError::new(
                Kind::InsecureConnection,
                "use https for a public host",
            ));
        }
        if !opts.allow_insecure {
            return Err(ConnectError::new(
                Kind::InsecureConnection,
                "retry with --allow-insecure for a loopback host",
            ));
        }
    }
    let url = format!("{scheme}://{}", canonical_host_port(&host, &port, &scheme));

    // Step 8: SSRF guard, public hosts only. Loopback is the point of the command.
    if loopback {
        return Ok(ConnectEndpoint {
            url,
            step8_skipped: false,
        });
    }
    if opts.dry_run {
        return Ok(ConnectEndpoint {
            url,
            step8_skipped: true,
        });
    }
    let guard = opts.assert_public.clone().unwrap_or_else(default_assert_public);
    match guard.check(&url).await {
        Ok(()) => Ok(ConnectEndpoint {
            url,
            step8_skipped: false,
        }),
        Err(error) if error.is(Kind::BlockedHost) => Err(error),
        Err(error) => Err(ConnectError::new(Kind::BlockedHost, error)),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    /// The step-8 stub every validation test uses unless the case is about
    /// step 8 itself: calling it fails the test.
    fn no_network() -> AssertPublic {
        guard_fn(|url| panic!("step 8 called with {url:?} — this case must stop before it"))
    }

    fn allow_public() -> AssertPublic {
        guard_fn(|_| Ok(()))
    }

    struct Case {
        name: &'static str,
        raw: &'static str,
        allow_insecure: bool,
        public: bool,
        want: Option<&'static str>,
        err: Option<Kind>,
    }

    fn accept(name: &'static str, raw: &'static str, want: &'static str) -> Case {
        Case { name, raw, allow_insecure: false, public: true, want: Some(want), err: None }
    }

    fn accept_loopback(name: &'static str, raw: &'static str, want: &'static str) -> Case {
        Case { name, raw, allow_insecure: true, public: false, want: Some(want), err: None }
    }

    fn reject(name: &'static str, raw: &'static str, err: Kind) -> Case {
        Case { name, raw, allow_insecure: false, public: false, want: None, err: Some(err) }
    }

    fn reject_insecure(name: &'static str, raw: &'static str, err: Kind) -> Case {
        Case { allow_insecure: true, ..reject(name, raw, err) }
    }

    // go: internal/clientconfig/connect_url_test.go::TestValidateConnectURL_RejectsAndAccepts
    #[tokio::test]
    async fn validate_connect_url_rejects_and_accepts() {
        let cases = [
            reject("U1 userinfo rejected", "https://user:pass@example.com/", Kind::UserinfoNotAllowed),
            reject("U1b percent-encoded userinfo rejected", "https://user%40x:pass@example.com/", Kind::UserinfoNotAllowed),
            reject("U2 query rejected", "https://example.com/?a=b", Kind::QueryFragmentNotAllowed),
            reject("U3 fragment rejected", "https://example.com/#top", Kind::QueryFragmentNotAllowed),
            reject("U3b query and fragment rejected", "https://example.com/?a=b#c", Kind::QueryFragmentNotAllowed),
            reject("U4 path rejected", "https://example.com/admin", Kind::PathNotAllowed),
            reject("U4b percent-decoded traversal rejected", "https://example.com/%2e%2e/", Kind::PathNotAllowed),
            accept("empty path accepted", "https://example.com", "https://example.com"),
            accept("single slash accepted", "https://example.com/", "https://example.com"),
            reject("U5 leading-zero port rejected", "https://example.com:0443/", Kind::InvalidPort),
            reject("U6 port zero rejected", "https://example.com:0/", Kind::InvalidPort),
            reject("port above 65535 rejected", "https://example.com:99999/", Kind::InvalidPort),
            reject("U7 unicode hostname rejected", "https://\u{e9}xample.com/", Kind::NonAsciiHostname),
            // The real Cyrillic "а" (U+0430): converting to punycode instead of
            // refusing would let it through.
            reject("U8 Cyrillic homograph rejected", "https://ex\u{430}mple.com/", Kind::NonAsciiHostname),
            reject("U9 ftp scheme rejected", "ftp://example.com/", Kind::UnsupportedScheme),
            reject("javascript scheme rejected", "javascript://x.example.com/", Kind::UnsupportedScheme),
            accept("U10 public host accepted", "https://gateway.example.com/", "https://gateway.example.com"),
            accept("U11 uppercase scheme and host canonicalised", "HTTPS://EXAMPLE.COM", "https://example.com"),
            accept("U12 trailing dot stripped", "https://example.com./", "https://example.com"),
            accept("default port dropped", "https://example.com:443/", "https://example.com"),
            accept("non-default port kept", "https://example.com:8443/", "https://example.com:8443"),
            reject("U13 loopback http without flag rejected", "http://127.0.0.1:20128", Kind::InsecureConnection),
            accept_loopback("U14 loopback http with flag accepted", "http://127.0.0.1:20128", "http://127.0.0.1:20128"),
            reject_insecure("U14b public http with flag still rejected", "http://example.com", Kind::InsecureConnection),
            reject("public http without flag rejected", "http://example.com", Kind::InsecureConnection),
            accept_loopback("U15 IPv6 loopback accepted", "http://[::1]:20128", "http://[::1]:20128"),
            accept_loopback("U15b IPv4-mapped loopback accepted", "http://[::ffff:127.0.0.1]:20128", "http://[::ffff:127.0.0.1]:20128"),
            reject_insecure("U15c unspecified address is not loopback", "http://0.0.0.0:20128", Kind::InsecureConnection),
            reject("localhost over http needs the flag", "http://localhost:20128", Kind::InsecureConnection),
            reject_insecure("loopback with leading-zero port rejected", "http://127.0.0.1:020128", Kind::InvalidPort),
            accept("U17 missing scheme defaults to https", "gateway.example.com", "https://gateway.example.com"),
            Case { public: false, ..accept("bare host with port keeps the port", "localhost:20128", "https://localhost:20128") },
            reject("empty input rejected", "   ", Kind::InvalidUrl),
            reject("scheme only rejected", "https://", Kind::InvalidUrl),
            reject("host of dots rejected", "https://./", Kind::InvalidUrl),
            accept("NUL byte stripped before parse", "https://exa\0mple.com/", "https://example.com"),
            accept("surrounding whitespace trimmed", "  https://example.com/  ", "https://example.com"),
        ];
        for case in cases {
            let opts = ConnectUrlOptions {
                allow_insecure: case.allow_insecure,
                dry_run: false,
                assert_public: Some(if case.public { allow_public() } else { no_network() }),
            };
            let got = validate_connect_url(case.raw, &opts).await;
            match (case.err, got) {
                (Some(kind), Err(error)) => {
                    assert!(error.is(kind), "{}: err = {error}, want {kind:?}", case.name);
                }
                (Some(kind), Ok(endpoint)) => {
                    panic!("{}: accepted {endpoint:?}, want {kind:?}", case.name)
                }
                (None, Err(error)) => panic!("{}: {error}", case.name),
                (None, Ok(endpoint)) => {
                    assert_eq!(Some(endpoint.url.as_str()), case.want, "{}", case.name);
                }
            }
        }
    }

    // go: internal/clientconfig/connect_url_test.go::TestValidateConnectURL_Step8BlocksPublicHost
    #[tokio::test]
    async fn validate_connect_url_step8_blocks_public_host() {
        let called = Arc::new(AtomicUsize::new(0));
        let counter = called.clone();
        let opts = ConnectUrlOptions {
            assert_public: Some(guard_fn(move |url| {
                counter.fetch_add(1, Ordering::SeqCst);
                assert_eq!(url, "https://rebind.example.com", "step 8 wants the canonical form");
                Err(ConnectError::other("resolves to 127.0.0.1"))
            })),
            ..Default::default()
        };
        let error = validate_connect_url("https://rebind.example.com/", &opts)
            .await
            .unwrap_err();
        assert!(error.is(Kind::BlockedHost), "{error}");
        assert_eq!(called.load(Ordering::SeqCst), 1);
        assert!(error.to_string().contains("127.0.0.1"), "guard's reason lost: {error}");
    }

    // go: internal/clientconfig/connect_url_test.go::TestValidateConnectURL_Step8WrapIsNotDoubled
    #[tokio::test]
    async fn validate_connect_url_step8_wrap_is_not_doubled() {
        let opts = ConnectUrlOptions {
            assert_public: Some(guard_fn(|_| Err(ConnectError::bare(Kind::BlockedHost)))),
            ..Default::default()
        };
        let error = validate_connect_url("https://x.example.com/", &opts)
            .await
            .unwrap_err();
        assert!(error.is(Kind::BlockedHost));
        let n = error.to_string().matches(Kind::BlockedHost.sentinel()).count();
        assert_eq!(n, 1, "sentinel repeated in {error}");
    }

    // go: internal/clientconfig/connect_url_test.go::TestValidateConnectURL_Step8NotCalledForLoopback
    #[tokio::test]
    async fn validate_connect_url_step8_not_called_for_loopback() {
        let opts = ConnectUrlOptions {
            allow_insecure: true,
            assert_public: Some(no_network()),
            ..Default::default()
        };
        validate_connect_url("http://127.0.0.1:20128", &opts)
            .await
            .expect("loopback endpoint refused");
    }

    // go: internal/clientconfig/connect_url_test.go::TestValidateConnectURL_DryRunSkipsStep8
    #[tokio::test]
    async fn validate_connect_url_dry_run_skips_step8() {
        let opts = ConnectUrlOptions {
            dry_run: true,
            assert_public: Some(guard_fn(|_| panic!("dry-run reached DNS"))),
            ..Default::default()
        };
        let got = validate_connect_url("https://gateway.example.com/", &opts)
            .await
            .expect("dry-run refused a valid URL");
        assert!(got.step8_skipped, "the caller cannot print the step-8 notice");
        assert_eq!(got.url, "https://gateway.example.com");
    }

    // go: internal/clientconfig/connect_url_test.go::TestValidateConnectURL_DryRunStillRejects
    #[tokio::test]
    async fn validate_connect_url_dry_run_still_rejects() {
        let opts = ConnectUrlOptions { dry_run: true, ..Default::default() };
        let error = validate_connect_url("https://user:pass@x.example.com/", &opts)
            .await
            .unwrap_err();
        assert!(error.is(Kind::UserinfoNotAllowed), "{error}");
    }

    // go: internal/clientconfig/connect_url_test.go::TestIsLoopbackHost
    #[test]
    fn is_loopback_host_cases() {
        for (host, want) in [
            ("localhost", true),
            ("127.0.0.1", true),
            ("127.1.2.3", true),
            ("::1", true),
            ("::ffff:127.0.0.1", true),
            ("0.0.0.0", false), // "every interface", not "this machine"
            ("example.com", false),
            ("", false),
        ] {
            assert_eq!(is_loopback_host(host), want, "{host:?}");
        }
    }

    // The legacy numeric IPv4 spellings are 127.0.0.1 to getaddrinfo but are not
    // loopback here, so plaintext is refused with or without --allow-insecure.
    // go: internal/clientconfig/connect_url_test.go::TestLegacyIPv4Spellings_FailClosed
    #[tokio::test]
    async fn legacy_ipv4_spellings_fail_closed() {
        for host in ["2130706433", "127.1", "0177.0.0.1", "0x7f000001"] {
            assert!(!is_loopback_host(host), "{host} must not be loopback");
            for allow_insecure in [true, false] {
                let opts = ConnectUrlOptions { allow_insecure, ..Default::default() };
                let error = validate_connect_url(&format!("http://{host}/"), &opts)
                    .await
                    .unwrap_err();
                assert!(error.is(Kind::InsecureConnection), "{host}: {error}");
            }
        }
    }

    // go: internal/clientconfig/connect_url_test.go::TestLegacyIPv4Spellings_BlockedWhenTheyResolveToLoopback
    #[tokio::test]
    async fn legacy_ipv4_spellings_blocked_when_they_resolve_to_loopback() {
        for host in ["2130706433", "127.1", "0177.0.0.1", "0x7f000001"] {
            let opts = ConnectUrlOptions {
                assert_public: Some(guard_fn(|_| {
                    Err(ConnectError::other("blocked URL: hostname resolves to an internal host"))
                })),
                ..Default::default()
            };
            let error = validate_connect_url(&format!("https://{host}/"), &opts)
                .await
                .unwrap_err();
            assert!(error.is(Kind::BlockedHost), "{host}: {error}");
        }
    }

    // go: internal/clientconfig/connect_url_redact_test.go::TestValidateConnectURL_SchemeHintRedactsPassword
    #[tokio::test]
    async fn validate_connect_url_scheme_hint_redacts_password() {
        for raw in [
            "admin:supersecret@host://api",
            "http:supersecret@host://api",
            "https:supersecret@host://api",
            ":supersecret@host://api",
        ] {
            let opts = ConnectUrlOptions { assert_public: Some(no_network()), ..Default::default() };
            let error = validate_connect_url(raw, &opts).await.unwrap_err();
            assert!(error.is(Kind::UnsupportedScheme), "{raw}: {error}");
            assert!(!error.to_string().contains("supersecret"), "{raw}: leaked {error}");
        }
    }

    // The canonical host must equal what the SSRF guard's normalizer produces for the same name.
    // go: internal/clientconfig/connect_url_test.go::TestNormalizeConnectHost_MatchesHandlerutilShape
    #[test]
    fn normalize_connect_host_matches_handlerutil_shape() {
        for (input, want) in [
            ("LocalHost.", "localhost"),
            ("EXAMPLE.COM...", "example.com"),
            ("example.com", "example.com"),
            (".", ""),
        ] {
            assert_eq!(normalize_connect_host(input), want, "{input:?}");
            assert_eq!(busbar_api::handlerutil::ssrf::normalize_host(input), want, "{input:?}");
        }
    }

    // go: internal/clientconfig/connect_url_redact_test.go::TestSchemeHint_StopsAtColon
    #[test]
    fn scheme_hint_stops_at_colon() {
        for (prefix, want) in [
            ("admin:supersecret@host", "admin"),
            (":supersecret@host", ""),
            ("ftp", "ftp"),
        ] {
            assert_eq!(scheme_hint(prefix), want, "{prefix}");
        }
    }
}
