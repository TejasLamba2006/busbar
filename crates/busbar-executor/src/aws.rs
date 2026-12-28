//! AWS primitives Bedrock needs: SigV4 request signing and credential resolution.
//! Port of `internal/proxy/aws` (sigv4.go, credentials.go). SigV4 is hand-rolled because
//! runtime calls are query-less POSTs, the one paginated GET signs through
//! [`sign_query_request`]; the profile loader lives in
//! `aws_profile.rs` and is injectable so tests need no AWS account.

use std::collections::{BTreeMap, HashMap};
use std::pin::Pin;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use chrono::{DateTime, Utc};
use parking_lot::Mutex;
use regex::Regex;
use ring::{digest, hmac};
use tokio::sync::watch;

const SIGV4_ALGORITHM: &str = "AWS4-HMAC-SHA256";
const SIGV4_TERMINATOR: &str = "aws4_request";
const DATE_HEADER: &str = "x-amz-date";
const SECURITY_TOKEN_HEADER: &str = "x-amz-security-token";
const AUTHORIZATION_HEADER: &str = "Authorization";

/// A credential stops being trusted this long before it expires, so an in-flight request
/// cannot be signed with a key that dies mid-stream.
pub const REFRESH_LEAD: Duration = Duration::from_secs(5 * 60);
/// Cache bound for a credential with no declared expiry.
pub const NO_EXPIRY_TTL: Duration = Duration::from_secs(60);
/// Bound on one profile/SSO resolution.
pub const RESOLVE_TIMEOUT: Duration = Duration::from_secs(10);
/// Bedrock's fallback region.
pub const DEFAULT_REGION: &str = "us-east-1";

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct AwsError(pub String);

impl From<AwsError> for busbar_core::Error {
    fn from(error: AwsError) -> Self {
        busbar_core::Error::bad_request(error.0)
    }
}

type Result<T, E = AwsError> = std::result::Result<T, E>;

fn err<T>(message: impl Into<String>) -> Result<T> {
    Err(AwsError(message.into()))
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Credentials {
    pub access_key_id: String,
    pub secret_access_key: String,
    pub session_token: String,
}

/// One request to sign. `url` must already be escaped once.
#[derive(Debug, Clone)]
pub struct SignOptions {
    pub method: String,
    pub url: String,
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
    pub region: String,
    pub service: String,
    pub credentials: Credentials,
    /// S3-style services only; every other service double-encodes the path.
    pub single_encode_path: bool,
}

/// Percent-encodes per RFC 3986, leaving only the unreserved set alone.
pub fn escape_uri(value: &str) -> String {
    const UPPER_HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(value.len());
    for &byte in value.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push('%');
            out.push(char::from(UPPER_HEX[usize::from(byte >> 4)]));
            out.push(char::from(UPPER_HEX[usize::from(byte & 0x0f)]));
        }
    }
    out
}

fn sha256_hex(data: &[u8]) -> String {
    hex::encode(digest::digest(&digest::SHA256, data))
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key), data)
        .as_ref()
        .to_vec()
}

/// Every service except S3 expects each path segment escaped a second time, so a Bedrock
/// model id that reaches the wire as `...v1%3A0` is signed as `...v1%253A0`.
fn canonical_path(pathname: &str, single_encode_path: bool) -> String {
    if single_encode_path {
        return if pathname.is_empty() {
            "/".into()
        } else {
            pathname.into()
        };
    }
    let joined = pathname
        .split('/')
        .map(escape_uri)
        .collect::<Vec<_>>()
        .join("/");
    if joined.is_empty() {
        "/".into()
    } else {
        joined
    }
}

/// Canonical headers block plus the matching SignedHeaders list: names lowercased, values
/// trimmed with internal whitespace runs collapsed, both sorted by name.
pub fn canonical_headers(headers: &BTreeMap<String, String>) -> (String, String) {
    let mut sorted = BTreeMap::new();
    for (name, value) in headers {
        let collapsed = value.split_whitespace().collect::<Vec<_>>().join(" ");
        sorted.insert(name.to_lowercase(), collapsed);
    }
    let mut canonical = String::new();
    for (name, value) in &sorted {
        canonical.push_str(name);
        canonical.push(':');
        canonical.push_str(value);
        canonical.push('\n');
    }
    let signed = sorted.keys().cloned().collect::<Vec<_>>().join(";");
    (canonical, signed)
}

/// Signs with the wall clock and returns the headers to send.
///
/// host, x-amz-date and the security token are all part of SignedHeaders: omitting the
/// token from the signed set is the classic SignatureDoesNotMatch on STS/SSO identities.
pub fn sign_request(opts: &SignOptions) -> Result<BTreeMap<String, String>> {
    sign_request_at(opts, Utc::now())
}

pub fn sign_request_at(opts: &SignOptions, now: DateTime<Utc>) -> Result<BTreeMap<String, String>> {
    // Refused so a runtime call cannot silently sign parameters it does not mean to send.
    if let Some(query) = url::Url::parse(&opts.url)
        .ok()
        .and_then(|url| url.query().map(str::to_owned))
    {
        return err(format!(
            "aws: SigV4 signing does not support query strings (got {query:?}); move the \
             parameters into the request body, or use sign_query_request"
        ));
    }
    sign(opts, now)
}

/// [`sign_request`] for a URL with a query string, which is signed in canonical form.
pub fn sign_query_request(opts: &SignOptions) -> Result<BTreeMap<String, String>> {
    sign(opts, Utc::now())
}

fn sign(opts: &SignOptions, now: DateTime<Utc>) -> Result<BTreeMap<String, String>> {
    if opts.credentials.access_key_id.is_empty() || opts.credentials.secret_access_key.is_empty() {
        return err("aws: SigV4 signing requires both AccessKeyID and SecretAccessKey");
    }
    if opts.region.is_empty() {
        return err("aws: SigV4 signing requires a region");
    }
    if opts.service.is_empty() {
        return err("aws: SigV4 signing requires a service name");
    }
    let parsed = url::Url::parse(&opts.url).map_err(|error| {
        AwsError(format!(
            "aws: request URL {:?} must be absolute: {error}",
            opts.url
        ))
    })?;
    let Some(host) = parsed.host_str() else {
        return err(format!("aws: request URL {:?} must be absolute", opts.url));
    };
    let mut pairs: Vec<(String, String)> = parsed
        .query_pairs()
        .map(|(name, value)| (escape_uri(&name), escape_uri(&value)))
        .collect();
    pairs.sort();
    let query = pairs
        .iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect::<Vec<_>>()
        .join("&");
    let host = parsed
        .port()
        .map_or_else(|| host.to_owned(), |port| format!("{host}:{port}"));

    let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
    let date_stamp = now.format("%Y%m%d").to_string();
    let payload_hash = sha256_hex(&opts.body);

    let mut headers = opts.headers.clone();
    headers.insert("host".into(), host);
    headers.insert(DATE_HEADER.into(), amz_date.clone());
    if !opts.credentials.session_token.is_empty() {
        headers.insert(
            SECURITY_TOKEN_HEADER.into(),
            opts.credentials.session_token.clone(),
        );
    }
    let (canonical, signed) = canonical_headers(&headers);
    let canonical_request = [
        opts.method.to_uppercase(),
        canonical_path(parsed.path(), opts.single_encode_path),
        query,
        canonical,
        signed.clone(),
        payload_hash,
    ]
    .join("\n");
    // Go's strings.Join leaves a trailing newline after the canonical headers block.
    let scope = [
        date_stamp.as_str(),
        &opts.region,
        &opts.service,
        SIGV4_TERMINATOR,
    ]
    .join("/");
    let string_to_sign = [
        SIGV4_ALGORITHM,
        &amz_date,
        &scope,
        &sha256_hex(canonical_request.as_bytes()),
    ]
    .join("\n");

    let mut key = hmac_sha256(
        format!("AWS4{}", opts.credentials.secret_access_key).as_bytes(),
        date_stamp.as_bytes(),
    );
    key = hmac_sha256(&key, opts.region.as_bytes());
    key = hmac_sha256(&key, opts.service.as_bytes());
    key = hmac_sha256(&key, SIGV4_TERMINATOR.as_bytes());
    let signature = hex::encode(hmac_sha256(&key, string_to_sign.as_bytes()));

    headers.insert(
        AUTHORIZATION_HEADER.into(),
        format!(
            "{SIGV4_ALGORITHM} Credential={}/{scope}, SignedHeaders={signed}, Signature={signature}",
            opts.credentials.access_key_id
        ),
    );
    Ok(headers)
}

// ---------------------------------------------------------------------------------
// Credential resolution
// ---------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialMode {
    /// Keys carried on the connection itself; nothing is refreshable.
    Static,
    /// Defers to the local AWS config so `aws sso login --profile X` sessions are picked up.
    Profile,
}

/// Provider data of one Bedrock connection as the resolver needs it.
#[derive(Debug, Clone, Default)]
pub struct ProfileInput {
    pub access_key_id: String,
    /// The connection's API key: the AWS secret access key.
    pub secret_access_key: String,
    pub session_token: String,
    /// When set, wins over any stray static keys.
    pub profile: String,
    pub region: String,
}

#[derive(Debug, Clone)]
pub struct Resolved {
    pub credentials: Credentials,
    pub region: String,
    pub mode: CredentialMode,
    /// When this entry stops being trusted; `None` for static keys.
    pub expires_at: Option<DateTime<Utc>>,
}

pub type LoaderFuture =
    Pin<Box<dyn Future<Output = Result<(Credentials, Option<DateTime<Utc>>), String>> + Send>>;
/// Resolves one AWS profile to credentials; the seam tests drive.
pub type Loader = Arc<dyn Fn(String) -> LoaderFuture + Send + Sync>;
type EnvFn = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;
type NowFn = Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>;

// The region lands in the Bedrock hostname, so anything but a real region shape would ship
// signed traffic to an attacker-chosen origin.
static REGION_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z0-9][a-z0-9-]{0,30}$").expect("region pattern"));
static PROFILE_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_@+.%: -]{1,64}$").expect("profile pattern"));

enum Entry {
    /// A resolution is running; waiters block on the receiver until its sender drops.
    Inflight(watch::Receiver<()>),
    Ready {
        credentials: Credentials,
        expires: DateTime<Utc>,
    },
}

/// Caches resolved profile credentials. Static resolution is never cached: a rotated
/// secret must be visible and connections sharing a key id must not share secrets.
#[derive(Clone)]
pub struct Resolver {
    load: Loader,
    env: EnvFn,
    now: NowFn,
    cache: Arc<Mutex<HashMap<String, Entry>>>,
    resolve_timeout: Duration,
}

/// Clears the in-flight marker on every exit path, including a cancelled caller, so one
/// abandoned resolution can never wedge the profile.
struct Leader {
    cache: Arc<Mutex<HashMap<String, Entry>>>,
    key: String,
    ready: Option<(Credentials, DateTime<Utc>)>,
    _done: watch::Sender<()>,
}

impl Drop for Leader {
    fn drop(&mut self) {
        let mut cache = self.cache.lock();
        cache.remove(&self.key);
        if let Some((credentials, expires)) = self.ready.take() {
            cache.insert(
                self.key.clone(),
                Entry::Ready {
                    credentials,
                    expires,
                },
            );
        }
    }
}

impl Default for Resolver {
    fn default() -> Self {
        Self::new()
    }
}

impl Resolver {
    pub fn new() -> Self {
        Self::with_loader(
            Arc::new(|profile| Box::pin(crate::aws_profile::load_profile(profile))),
            Arc::new(|key| std::env::var(key).ok()),
            Arc::new(Utc::now),
        )
    }

    pub fn with_loader(load: Loader, env: EnvFn, now: NowFn) -> Self {
        Self {
            load,
            env,
            now,
            cache: Arc::default(),
            resolve_timeout: RESOLVE_TIMEOUT,
        }
    }

    #[cfg(test)]
    fn with_resolve_timeout(mut self, timeout: Duration) -> Self {
        self.resolve_timeout = timeout;
        self
    }

    pub fn detect_mode(input: &ProfileInput) -> CredentialMode {
        if input.profile.trim().is_empty() {
            CredentialMode::Static
        } else {
            CredentialMode::Profile
        }
    }

    /// Connection setting, then AWS_REGION, then AWS_DEFAULT_REGION, then Bedrock's default.
    /// The profile's own region is deliberately not read: silently sending traffic to a
    /// region the operator did not choose is worse than making them state it.
    pub fn resolve_region(&self, input: &ProfileInput) -> Result<String> {
        let candidates = [
            (Some(input.region.clone()), "the connection region setting"),
            (
                (self.env)("AWS_REGION"),
                "the AWS_REGION environment variable",
            ),
            (
                (self.env)("AWS_DEFAULT_REGION"),
                "the AWS_DEFAULT_REGION environment variable",
            ),
            (Some(DEFAULT_REGION.to_owned()), "the built-in default"),
        ];
        for (value, source) in candidates {
            let Some(value) = value.filter(|value| !value.is_empty()) else {
                continue;
            };
            // Trim first: a trailing space pasted into the dashboard is a typo to absorb.
            let region = value.trim();
            if !REGION_PATTERN.is_match(region) {
                return err(format!(
                    "aws: invalid region {value:?} from {source}; a region looks like \
                     \"us-east-1\": lowercase letters, digits and hyphens only. It is used to \
                     build the Bedrock hostname, so anything else is rejected rather than sent \
                     to an unintended host"
                ));
            }
            return Ok(region.to_owned());
        }
        err("aws: no region could be resolved")
    }

    /// Usable credentials plus the region to sign for. The region is resolved per call and
    /// never cached with the credentials, so connections on one profile cannot swap scopes.
    pub async fn resolve(&self, input: &ProfileInput) -> Result<Resolved> {
        let region = self.resolve_region(input)?;
        let mode = Self::detect_mode(input);
        if mode == CredentialMode::Static {
            return Ok(Resolved {
                credentials: read_static(input)?,
                region,
                mode,
                expires_at: None,
            });
        }
        let profile = input.profile.trim();
        if !PROFILE_PATTERN.is_match(profile) {
            return err(format!(
                "aws: invalid AWS profile name {:?}; use the profile's name as it appears in \
                 ~/.aws/config or ~/.aws/credentials: letters, digits, spaces and %_@+.%: and \
                 a hyphen, up to 64 characters",
                input.profile
            ));
        }
        let (credentials, expires) = self.resolve_profile(profile).await?;
        Ok(Resolved {
            credentials,
            region,
            mode,
            expires_at: Some(expires),
        })
    }

    async fn resolve_profile(&self, profile: &str) -> Result<(Credentials, DateTime<Utc>)> {
        let key = format!("profile:{profile}");
        let (guard_sender, now) = loop {
            let now = (self.now)();
            let waiter;
            {
                let mut cache = self.cache.lock();
                match cache.get(&key) {
                    Some(Entry::Ready {
                        credentials,
                        expires,
                    }) if *expires > now => {
                        return Ok((credentials.clone(), *expires));
                    }
                    Some(Entry::Inflight(receiver)) => waiter = receiver.clone(),
                    _ => {
                        let (sender, receiver) = watch::channel(());
                        cache.insert(key.clone(), Entry::Inflight(receiver));
                        break (sender, now);
                    }
                }
            }
            // Returns once the leader's sender drops; the loop then re-checks the cache
            // or re-coalesces behind a winning waiter.
            let mut waiter = waiter;
            let _ = waiter.changed().await;
        };
        let mut leader = Leader {
            cache: self.cache.clone(),
            key,
            ready: None,
            _done: guard_sender,
        };
        let (credentials, expiry) = self.load_profile(profile).await?;
        // The caller is told when the credential STOPS BEING TRUSTED, not when AWS says it
        // dies: the refresh lead keeps an in-flight request from outliving its key.
        let trusted_until = expires_at_for(expiry, now);
        leader.ready = Some((credentials.clone(), trusted_until));
        Ok((credentials, trusted_until))
    }

    async fn load_profile(&self, profile: &str) -> Result<(Credentials, Option<DateTime<Utc>>)> {
        let loaded =
            tokio::time::timeout(self.resolve_timeout, (self.load)(profile.to_owned())).await;
        let (credentials, expiry) = match loaded {
            Err(_) => {
                return err(format!(
                    "aws: resolving AWS profile {profile:?} timed out after {}s",
                    self.resolve_timeout.as_secs()
                ));
            }
            Ok(Err(cause)) => {
                // The usual cause is an expired or absent SSO session; point at the fix.
                return err(format!(
                    "aws: could not resolve AWS credentials for profile {profile:?}: {cause}; \
                     if this profile uses IAM Identity Center, run: aws sso login --profile {profile}"
                ));
            }
            Ok(Ok(loaded)) => loaded,
        };
        if credentials.access_key_id.is_empty() || credentials.secret_access_key.is_empty() {
            return err(format!(
                "aws: AWS profile {profile:?} resolved without usable credentials; check that \
                 the profile exists in ~/.aws/config and grants Bedrock access"
            ));
        }
        Ok((credentials, expiry))
    }
}

/// A credential with no declared expiry gets a short floor rather than "now", so the hot
/// path does not re-read `~/.aws` on every request.
fn expires_at_for(expiry: Option<DateTime<Utc>>, now: DateTime<Utc>) -> DateTime<Utc> {
    match expiry {
        None => now + NO_EXPIRY_TTL,
        Some(expiry) => expiry - REFRESH_LEAD,
    }
}

fn read_static(input: &ProfileInput) -> Result<Credentials> {
    let access_key_id = input.access_key_id.trim();
    let secret = input.secret_access_key.trim();
    if access_key_id.is_empty() || secret.is_empty() {
        return err(
            "aws: Bedrock static credentials are incomplete; set the AWS secret access key as \
             the provider API key and the AWS access key id as the access key id, or set a \
             profile to use a local AWS profile instead",
        );
    }
    // Temporary keys (ASIA…) are useless without their session token; say so up front
    // instead of letting AWS answer SignatureDoesNotMatch.
    if access_key_id.starts_with("ASIA") && input.session_token.trim().is_empty() {
        return err(
            "aws: this looks like a temporary AWS access key (ASIA…) but no session token was \
             provided; add one, or use a profile so credentials are resolved and refreshed \
             automatically",
        );
    }
    Ok(Credentials {
        access_key_id: access_key_id.to_owned(),
        secret_access_key: secret.to_owned(),
        session_token: input.session_token.trim().to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicI64, Ordering};

    const PIN_SIGNING_TIME: &str = "2015-08-30T12:36:00Z";
    const PIN_ACCESS_KEY_ID: &str = "AKIDEXAMPLE";
    const PIN_SECRET: &str = "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY";
    const PIN_IAM_AUTHZ: &str = "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/iam/aws4_request, SignedHeaders=content-length;content-type;host;x-amz-date, Signature=afcae41d2eaf39c1b479fff3b5ae64d6806f975e7b6efb60038301a42c8dcb14";
    const PIN_BEDROCK_AUTHZ: &str = "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/bedrock/aws4_request, SignedHeaders=content-type;host;x-amz-date, Signature=53d28679a943780f541a376e6ae08bb2b10379169a756a881a166d63132c94ab";

    fn pinned_time() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(PIN_SIGNING_TIME)
            .unwrap()
            .with_timezone(&Utc)
    }

    fn pin_credentials() -> Credentials {
        Credentials {
            access_key_id: PIN_ACCESS_KEY_ID.into(),
            secret_access_key: PIN_SECRET.into(),
            session_token: String::new(),
        }
    }

    fn headers(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    fn iam_sign_options() -> SignOptions {
        SignOptions {
            method: "POST".into(),
            url: "https://iam.amazonaws.com/".into(),
            headers: headers(&[
                (
                    "Content-Type",
                    "application/x-www-form-urlencoded; charset=utf-8",
                ),
                ("Content-Length", "35"),
            ]),
            body: b"Action=ListUsers&Version=2010-05-08".to_vec(),
            region: "us-east-1".into(),
            service: "iam".into(),
            credentials: pin_credentials(),
            single_encode_path: false,
        }
    }

    fn bedrock_sign_options() -> SignOptions {
        SignOptions {
            method: "POST".into(),
            url: "https://bedrock-runtime.us-east-1.amazonaws.com/model/us.anthropic.claude-sonnet-4-20250514-v1%3A0/invoke-with-response-stream".into(),
            headers: headers(&[("Content-Type", "application/json")]),
            body: br#"{"anthropic_version":"bedrock-2023-05-31","messages":[]}"#.to_vec(),
            region: "us-east-1".into(),
            service: "bedrock".into(),
            credentials: pin_credentials(),
            single_encode_path: false,
        }
    }

    // go: internal/proxy/aws/sigv4_test.go::TestSignRequestPinnedSignatures
    #[test]
    fn sign_request_pinned_signatures() {
        for (opts, want) in [
            (iam_sign_options(), PIN_IAM_AUTHZ),
            (bedrock_sign_options(), PIN_BEDROCK_AUTHZ),
        ] {
            let signed = sign_request_at(&opts, pinned_time()).unwrap();
            assert_eq!(signed["Authorization"], want);
        }
    }

    // go: internal/proxy/aws/sigv4_test.go::TestSignRequestDateHeader
    #[test]
    fn sign_request_date_header() {
        let signed = sign_request_at(&iam_sign_options(), pinned_time()).unwrap();
        assert_eq!(signed["x-amz-date"], "20150830T123600Z");
    }

    // go: internal/proxy/aws/sigv4_test.go::TestSignRequestSignsSessionToken
    #[test]
    fn sign_request_signs_session_token() {
        let mut opts = bedrock_sign_options();
        opts.credentials.session_token = "FwoGZXIvYXdzEExample".into();
        let signed = sign_request_at(&opts, pinned_time()).unwrap();
        assert_eq!(signed["x-amz-security-token"], "FwoGZXIvYXdzEExample");
        assert!(
            signed["Authorization"]
                .contains("SignedHeaders=content-type;host;x-amz-date;x-amz-security-token")
        );
    }

    // go: internal/proxy/aws/sigv4_test.go::TestSignRequestHostIsSigned
    #[test]
    fn sign_request_host_is_signed() {
        let signed = sign_request_at(&bedrock_sign_options(), pinned_time()).unwrap();
        assert_eq!(signed["host"], "bedrock-runtime.us-east-1.amazonaws.com");
    }

    // go: internal/proxy/aws/sigv4_test.go::TestSignRequestPathEncodingSwitchIsLive
    #[test]
    fn sign_request_path_encoding_switch_is_live() {
        let doubled = bedrock_sign_options();
        let mut single = bedrock_sign_options();
        single.single_encode_path = true;
        let a = sign_request_at(&doubled, pinned_time()).unwrap();
        let b = sign_request_at(&single, pinned_time()).unwrap();
        assert_ne!(a["Authorization"], b["Authorization"]);
    }

    // go: internal/proxy/aws/sigv4_test.go::TestSignRequestRejectsBadInput
    #[test]
    fn sign_request_rejects_bad_input() {
        type Mutate = fn(&mut SignOptions);
        let cases: [(&str, Mutate, &str); 6] = [
            (
                "missing secret",
                |o| {
                    o.credentials = Credentials {
                        access_key_id: "AKIA".into(),
                        ..Default::default()
                    }
                },
                "AccessKeyID and SecretAccessKey",
            ),
            (
                "missing key id",
                |o| {
                    o.credentials = Credentials {
                        secret_access_key: "secret".into(),
                        ..Default::default()
                    }
                },
                "AccessKeyID and SecretAccessKey",
            ),
            ("missing region", |o| o.region.clear(), "requires a region"),
            (
                "missing service",
                |o| o.service.clear(),
                "requires a service name",
            ),
            (
                "relative URL",
                |o| o.url = "/model/x/invoke".into(),
                "must be absolute",
            ),
            (
                "query string",
                |o| o.url.push_str("?b=2&a=a%20b"),
                "does not support query strings",
            ),
        ];
        for (name, mutate, want) in cases {
            let mut opts = iam_sign_options();
            mutate(&mut opts);
            let error = sign_request_at(&opts, pinned_time()).expect_err(name);
            assert!(error.0.contains(want), "{name}: {error}");
        }
    }

    // The AWS SigV4 test suite's `get-vanilla-query-order-key-case`.
    #[test]
    fn query_string_is_signed_in_canonical_order() {
        let opts = SignOptions {
            method: "GET".into(),
            url: "http://example.amazonaws.com/?Param2=value2&Param1=value1".into(),
            headers: BTreeMap::new(),
            body: Vec::new(),
            region: "us-east-1".into(),
            service: "service".into(),
            credentials: Credentials {
                access_key_id: "AKIDEXAMPLE".into(),
                secret_access_key: "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY".into(),
                session_token: String::new(),
            },
            single_encode_path: false,
        };
        let now = DateTime::parse_from_rfc3339("2015-08-30T12:36:00Z").unwrap().with_timezone(&Utc);
        let signed = sign(&opts, now).unwrap();
        assert!(
            signed["Authorization"].ends_with(
                "Signature=b97d918cfa904a5beff61c982a1b6f458b799221646efd99d3219ec94cdf2500"
            ),
            "{}",
            signed["Authorization"]
        );
    }

    // go: internal/proxy/aws/sigv4_test.go::TestEscapeURI
    #[test]
    fn escape_uri_cases() {
        assert_eq!(
            escape_uri("us.anthropic.claude-sonnet-4-20250514-v1:0"),
            "us.anthropic.claude-sonnet-4-20250514-v1%3A0"
        );
        assert_eq!(escape_uri("a!b'c(d)e*f"), "a%21b%27c%28d%29e%2Af");
        assert_eq!(escape_uri("abcXYZ019-_.~"), "abcXYZ019-_.~");
        assert_eq!(escape_uri("a b"), "a%20b");
    }

    // go: internal/proxy/aws/sigv4_test.go::TestCanonicalHeaders
    #[test]
    fn canonical_headers_collapse_and_sort() {
        let (canonical, signed) = canonical_headers(&headers(&[
            ("X-Amz-Date", "  20150830T123600Z  "),
            ("Content-Type", "application/json"),
            ("HOST", "bedrock-runtime.us-east-1.amazonaws.com"),
            ("X-Custom", "a   b\t\tc"),
            ("Empty-Content", ""),
        ]));
        assert_eq!(
            signed,
            "content-type;empty-content;host;x-amz-date;x-custom"
        );
        assert_eq!(
            canonical,
            "content-type:application/json\nempty-content:\nhost:bedrock-runtime.us-east-1.amazonaws.com\nx-amz-date:20150830T123600Z\nx-custom:a b c\n"
        );
    }

    // go: internal/proxy/aws/sigv4_test.go::TestSignRequestUsesWallClock
    #[test]
    fn sign_request_uses_wall_clock() {
        let signed = sign_request(&bedrock_sign_options()).unwrap();
        let parsed =
            chrono::NaiveDateTime::parse_from_str(&signed["x-amz-date"], "%Y%m%dT%H%M%SZ").unwrap();
        let delta = Utc::now().naive_utc() - parsed;
        assert!(delta >= chrono::Duration::zero() && delta <= chrono::Duration::minutes(1));
        assert!(signed["Authorization"].starts_with("AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/"));
    }

    // ---- credentials ----

    struct Stub {
        creds: Credentials,
        expiry: Option<DateTime<Utc>>,
        error: Option<String>,
        calls: Arc<AtomicI64>,
        block: Option<Arc<tokio::sync::Notify>>,
        gate: Arc<std::sync::atomic::AtomicBool>,
    }

    impl Stub {
        fn new() -> Self {
            Self {
                creds: Credentials::default(),
                expiry: None,
                error: None,
                calls: Arc::default(),
                block: None,
                gate: Arc::default(),
            }
        }
        fn loader(&self) -> Loader {
            let creds = self.creds.clone();
            let expiry = self.expiry;
            let error = self.error.clone();
            let calls = self.calls.clone();
            let block = self.block.clone();
            let gate = self.gate.clone();
            Arc::new(move |_profile| {
                let (creds, error, calls, block, gate) = (
                    creds.clone(),
                    error.clone(),
                    calls.clone(),
                    block.clone(),
                    gate.clone(),
                );
                Box::pin(async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    if block.is_some() {
                        while !gate.load(Ordering::SeqCst) {
                            tokio::time::sleep(Duration::from_millis(1)).await;
                        }
                    }
                    match error {
                        Some(error) => Err(error),
                        None => Ok((creds, expiry)),
                    }
                })
            })
        }
    }

    fn fixed_now(at: DateTime<Utc>) -> NowFn {
        Arc::new(move || at)
    }

    fn env_from(pairs: &[(&str, &str)]) -> EnvFn {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).into(), (*v).into()))
            .collect();
        Arc::new(move |key| map.get(key).cloned())
    }

    fn base_time() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-10-10T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    fn resolver(stub: &Stub, env: &[(&str, &str)], now: DateTime<Utc>) -> Resolver {
        Resolver::with_loader(stub.loader(), env_from(env), fixed_now(now))
    }

    fn input(
        access: &str,
        secret: &str,
        session: &str,
        profile: &str,
        region: &str,
    ) -> ProfileInput {
        ProfileInput {
            access_key_id: access.into(),
            secret_access_key: secret.into(),
            session_token: session.into(),
            profile: profile.into(),
            region: region.into(),
        }
    }

    fn profile_input(profile: &str) -> ProfileInput {
        input("", "", "", profile, "")
    }

    // go: internal/proxy/aws/credentials_test.go::TestDetectMode
    #[test]
    fn detect_mode_cases() {
        assert_eq!(
            Resolver::detect_mode(&input("AKIAEXAMPLE", "secret", "", "prod", "")),
            CredentialMode::Profile
        );
        assert_eq!(
            Resolver::detect_mode(&input("AKIA", "secret", "", "   ", "")),
            CredentialMode::Static
        );
        assert_eq!(
            Resolver::detect_mode(&input("AKIA", "secret", "", "", "")),
            CredentialMode::Static
        );
    }

    // go: internal/proxy/aws/credentials_test.go::TestResolveRegion
    #[test]
    fn resolve_region_cases() {
        let stub = Stub::new();
        let env_both = [
            ("AWS_REGION", "eu-west-1"),
            ("AWS_DEFAULT_REGION", "us-west-2"),
        ];
        let ok = |env: &[(&str, &str)], region: &str| {
            resolver(&stub, env, base_time()).resolve_region(&input("", "", "", "", region))
        };
        assert_eq!(ok(&env_both, "ap-southeast-3").unwrap(), "ap-southeast-3");
        assert_eq!(ok(&env_both, "").unwrap(), "eu-west-1");
        assert_eq!(ok(&[], "").unwrap(), DEFAULT_REGION);
        assert_eq!(ok(&[], "  us-east-2  ").unwrap(), "us-east-2");
        assert!(
            ok(&[], "evil.com/x")
                .unwrap_err()
                .0
                .contains("build the Bedrock hostname")
        );
        assert!(
            ok(&[], "US-EAST-1")
                .unwrap_err()
                .0
                .contains("lowercase letters, digits and hyphens")
        );
        assert!(
            ok(&[], &"a".repeat(40))
                .unwrap_err()
                .0
                .contains("invalid region")
        );
        assert!(
            ok(&[("AWS_REGION", "not a region")], "")
                .unwrap_err()
                .0
                .contains("AWS_REGION environment variable")
        );
    }

    // go: internal/proxy/aws/credentials_test.go::TestResolveStatic
    #[tokio::test]
    async fn resolve_static_cases() {
        let mut stub = Stub::new();
        stub.error = Some("the static path must not reach the profile loader".into());
        let r = resolver(&stub, &[], Utc::now());
        let good = r
            .resolve(&input(
                "AKIAIOSFODNN7EXAMPLE",
                "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY",
                "",
                "",
                "",
            ))
            .await
            .unwrap();
        assert_eq!(good.credentials.access_key_id, "AKIAIOSFODNN7EXAMPLE");
        assert_eq!(good.credentials.session_token, "");
        assert_eq!(good.mode, CredentialMode::Static);
        assert!(good.expires_at.is_none());
        let sts = r
            .resolve(&input(
                "ASIAIOSFODNN7EXAMPLE",
                "secret",
                "FwoGZXIvYXdzEExample",
                "",
                "",
            ))
            .await
            .unwrap();
        assert_eq!(sts.credentials.session_token, "FwoGZXIvYXdzEExample");
        let cases = [
            (
                input("ASIAIOSFODNN7EXAMPLE", "secret", "", "", ""),
                "temporary AWS access key",
            ),
            (
                input("AKIAIOSFODNN7EXAMPLE", "", "", "", ""),
                "static credentials are incomplete",
            ),
            (
                input("", "secret", "", "", ""),
                "static credentials are incomplete",
            ),
        ];
        for (case, want) in cases {
            let error = r.resolve(&case).await.unwrap_err();
            assert!(error.0.contains(want), "{error}");
        }
        assert_eq!(stub.calls.load(Ordering::SeqCst), 0);
    }

    // go: internal/proxy/aws/credentials_test.go::TestResolveStaticIsNotCached
    #[tokio::test]
    async fn resolve_static_is_not_cached() {
        let stub = Stub::new();
        let r = resolver(&stub, &[], base_time());
        let first = r.resolve(&input("AKIA1", "old", "", "", "")).await.unwrap();
        let second = r.resolve(&input("AKIA1", "new", "", "", "")).await.unwrap();
        assert_ne!(
            first.credentials.secret_access_key,
            second.credentials.secret_access_key
        );
    }

    // go: internal/proxy/aws/credentials_test.go::TestResolveProfile
    #[tokio::test]
    async fn resolve_profile_trusts_until_refresh_lead() {
        let now = base_time();
        let expiry = now + chrono::Duration::hours(2);
        let mut stub = Stub::new();
        stub.creds = Credentials {
            access_key_id: "ASIAFROMSSO".into(),
            secret_access_key: "secret".into(),
            session_token: "token".into(),
        };
        stub.expiry = Some(expiry);
        let got = resolver(&stub, &[], now)
            .resolve(&input("", "", "", "prod", "eu-central-1"))
            .await
            .unwrap();
        assert_eq!(got.mode, CredentialMode::Profile);
        assert_eq!(got.credentials.access_key_id, "ASIAFROMSSO");
        assert_eq!(got.credentials.session_token, "token");
        assert_eq!(got.region, "eu-central-1");
        assert_eq!(
            got.expires_at,
            Some(expiry - chrono::Duration::from_std(REFRESH_LEAD).unwrap())
        );
    }

    // go: internal/proxy/aws/credentials_test.go::TestResolveProfileCachesUntilExpiry
    #[tokio::test]
    async fn resolve_profile_caches_until_expiry() {
        let mut stub = Stub::new();
        stub.creds = Credentials {
            access_key_id: "ASIA1".into(),
            secret_access_key: "secret".into(),
            session_token: String::new(),
        };
        let current = Arc::new(Mutex::new(base_time()));
        let clock = current.clone();
        let r = Resolver::with_loader(
            stub.loader(),
            env_from(&[]),
            Arc::new(move || *clock.lock()),
        );
        for _ in 0..3 {
            r.resolve(&profile_input("prod")).await.unwrap();
        }
        assert_eq!(stub.calls.load(Ordering::SeqCst), 1);
        *current.lock() = base_time()
            + chrono::Duration::from_std(NO_EXPIRY_TTL).unwrap()
            + chrono::Duration::seconds(1);
        r.resolve(&profile_input("prod")).await.unwrap();
        assert_eq!(stub.calls.load(Ordering::SeqCst), 2);
    }

    // go: internal/proxy/aws/credentials_test.go::TestResolveProfileRejectsBadInput
    #[tokio::test]
    async fn resolve_profile_rejects_bad_input() {
        let mut stub = Stub::new();
        stub.error = Some("must not be reached".into());
        let r = resolver(&stub, &[], Utc::now());
        for profile in ["../../etc/passwd", "prod; rm -rf /", &"a".repeat(65)] {
            let error = r.resolve(&profile_input(profile)).await.unwrap_err();
            assert!(error.0.contains("invalid AWS profile name"), "{error}");
        }
        assert_eq!(stub.calls.load(Ordering::SeqCst), 0);
    }

    // go: internal/proxy/aws/credentials_test.go::TestResolveProfileDoesNotCacheFailures
    #[tokio::test]
    async fn resolve_profile_does_not_cache_failures() {
        let mut stub = Stub::new();
        stub.error = Some("expired SSO token".into());
        let r = resolver(&stub, &[], base_time());
        let error = r.resolve(&profile_input("prod")).await.unwrap_err();
        assert!(error.0.contains("aws sso login --profile prod"), "{error}");
        assert!(r.resolve(&profile_input("prod")).await.is_err());
        assert_eq!(stub.calls.load(Ordering::SeqCst), 2);
    }

    // go: internal/proxy/aws/credentials_test.go::TestResolveProfileCollapsesConcurrentRequests
    #[tokio::test]
    async fn resolve_profile_collapses_concurrent_requests() {
        let mut stub = Stub::new();
        stub.creds = Credentials {
            access_key_id: "ASIA1".into(),
            secret_access_key: "secret".into(),
            session_token: String::new(),
        };
        stub.block = Some(Arc::default());
        let r = resolver(&stub, &[], base_time());
        let tasks: Vec<_> = (0..12)
            .map(|_| {
                let r = r.clone();
                tokio::spawn(async move { r.resolve(&profile_input("prod")).await })
            })
            .collect();
        while stub.calls.load(Ordering::SeqCst) < 1 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        stub.gate.store(true, Ordering::SeqCst);
        for task in tasks {
            task.await.unwrap().unwrap();
        }
        assert_eq!(stub.calls.load(Ordering::SeqCst), 1);
    }

    // go: internal/proxy/aws/credentials_test.go::TestResolveProfileKeepsRegionPerConnection
    #[tokio::test]
    async fn resolve_profile_keeps_region_per_connection() {
        let mut stub = Stub::new();
        stub.creds = Credentials {
            access_key_id: "ASIA1".into(),
            secret_access_key: "secret".into(),
            session_token: String::new(),
        };
        stub.block = Some(Arc::default());
        let r = resolver(&stub, &[], base_time());
        let tasks: Vec<_> = ["us-east-1", "eu-west-1"]
            .into_iter()
            .map(|region| {
                let r = r.clone();
                tokio::spawn(async move { r.resolve(&input("", "", "", "prod", region)).await })
            })
            .collect();
        while stub.calls.load(Ordering::SeqCst) < 1 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        stub.gate.store(true, Ordering::SeqCst);
        let mut regions = Vec::new();
        for task in tasks {
            regions.push(task.await.unwrap().unwrap().region);
        }
        assert_eq!(regions, ["us-east-1", "eu-west-1"]);
    }

    // go: internal/proxy/aws/credentials_test.go::TestResolveProfileTimeout
    #[tokio::test]
    async fn resolve_profile_timeout() {
        assert_eq!(RESOLVE_TIMEOUT, Duration::from_secs(10));
        let load: Loader = Arc::new(|_| Box::pin(std::future::pending()));
        let r = Resolver::with_loader(load, env_from(&[]), fixed_now(Utc::now()))
            .with_resolve_timeout(Duration::from_millis(50));
        let start = std::time::Instant::now();
        let error = r.resolve(&profile_input("prod")).await.unwrap_err();
        assert!(error.0.contains("timed out"), "{error}");
        assert!(start.elapsed() >= Duration::from_millis(50));
    }

    // go: internal/proxy/aws/credentials_test.go::TestResolveHonoursCallerCancellation
    #[tokio::test]
    async fn resolve_honours_caller_cancellation() {
        let load: Loader = Arc::new(|_| Box::pin(std::future::pending()));
        let r = Resolver::with_loader(load, env_from(&[]), fixed_now(Utc::now()));
        let start = std::time::Instant::now();
        let outcome =
            tokio::time::timeout(Duration::from_millis(20), r.resolve(&profile_input("prod")))
                .await;
        assert!(outcome.is_err(), "cancelled caller must stop waiting");
        assert!(start.elapsed() < RESOLVE_TIMEOUT);
        // The abandoned resolution must not wedge or poison the profile entry.
        assert!(r.cache.lock().is_empty());
    }

    // go: internal/proxy/aws/credentials_retry_test.go::TestResolveProfile_WaiterRetriesCleanlyAfterLeaderFailure
    #[tokio::test]
    async fn resolve_profile_waiter_retries_cleanly_after_leader_failure() {
        let calls = Arc::new(AtomicI64::new(0));
        let release = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let load: Loader = {
            let (calls, release) = (calls.clone(), release.clone());
            Arc::new(move |_| {
                let (calls, release) = (calls.clone(), release.clone());
                Box::pin(async move {
                    if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                        while !release.load(Ordering::SeqCst) {
                            tokio::time::sleep(Duration::from_millis(1)).await;
                        }
                        return Err("transient sso failure".to_owned());
                    }
                    Ok((
                        Credentials {
                            access_key_id: "AKIARETRY".into(),
                            secret_access_key: "secret-retry".into(),
                            session_token: String::new(),
                        },
                        None,
                    ))
                })
            })
        };
        let r = Resolver::with_loader(load, env_from(&[]), fixed_now(base_time()));
        let leader = {
            let r = r.clone();
            tokio::spawn(async move { r.resolve(&profile_input("prod")).await })
        };
        while calls.load(Ordering::SeqCst) < 1 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        let waiters: Vec<_> = (0..3)
            .map(|_| {
                let r = r.clone();
                tokio::spawn(async move { r.resolve(&profile_input("prod")).await })
            })
            .collect();
        tokio::time::sleep(Duration::from_millis(30)).await;
        release.store(true, Ordering::SeqCst);
        assert!(leader.await.unwrap().is_err());
        for waiter in waiters {
            assert_eq!(
                waiter.await.unwrap().unwrap().credentials.access_key_id,
                "AKIARETRY"
            );
        }
    }
}
