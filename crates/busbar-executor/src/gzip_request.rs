use std::{
    collections::HashMap,
    io::Write,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

use rand::Rng;

use bytes::Bytes;
use flate2::{Compression, write::GzEncoder};
use http::{HeaderMap, StatusCode};

#[cfg(test)]
pub(crate) static TEST_TARGET_HOST: LazyLock<Mutex<Option<String>>> =
    LazyLock::new(|| Mutex::new(None));
#[cfg(test)]
pub(crate) static TEST_TARGET_LOCK: Mutex<()> = Mutex::new(());

const MIN_BODY_BYTES: usize = 4096;
const LATCH_TTL: Duration = Duration::from_secs(60 * 60);
const MAX_LATCHED_ORIGINS: usize = 64;

static LATCHES: LazyLock<Mutex<HashMap<String, Instant>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn latches() -> &'static Mutex<HashMap<String, Instant>> {
    &LATCHES
}

pub(crate) fn eligible(
    url: &str,
    proxy_url: Option<&str>,
    headers: &HeaderMap,
    body_len: usize,
) -> bool {
    if body_len < MIN_BODY_BYTES
        || proxy_url.is_some()
        || headers.contains_key(http::header::CONTENT_ENCODING)
    {
        return false;
    }
    let proxy_environment_configured = ["HTTP_PROXY", "http_proxy", "HTTPS_PROXY", "https_proxy"]
        .into_iter()
        .any(|key| std::env::var(key).is_ok_and(|value| !value.trim().is_empty()));
    if proxy_environment_configured
        || std::env::var("NODE_EXTRA_CA_CERTS").is_ok_and(|value| !value.trim().is_empty())
        || [
            "ROUTER_GZIP_REQUEST_BODIES",
            "OMNIROUTE_GZIP_REQUEST_BODIES",
        ]
        .into_iter()
        .any(|key| {
            std::env::var(key).is_ok_and(|value| {
                matches!(
                    value.trim().to_ascii_lowercase().as_str(),
                    "0" | "false" | "off" | "no"
                )
            })
        })
    {
        return false;
    }
    let Ok(parsed) = url::Url::parse(url) else {
        return false;
    };
    let target_host = parsed.host_str().unwrap_or_default();
    #[cfg(test)]
    let test_host = TEST_TARGET_HOST
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    #[cfg(not(test))]
    let test_host: Option<String> = None;
    let is_test_target = test_host
        .as_deref()
        .is_some_and(|host| host.eq_ignore_ascii_case(target_host));
    if !(target_host.eq_ignore_ascii_case("api.anthropic.com") || is_test_target)
        || !(parsed.scheme() == "https" || is_test_target && parsed.scheme() == "http")
        || (parsed.port().is_some_and(|port| port != 443) && !is_test_target)
    {
        return false;
    }
    let origin = parsed.origin().ascii_serialization();
    let now = Instant::now();
    let mut latches = latches()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    latches.retain(|_, until| *until > now);
    !latches.contains_key(&origin)
}

pub(crate) fn compress(body: &[u8]) -> std::io::Result<Bytes> {
    let signed = body.windows(10).enumerate().any(|(index, marker)| {
        marker.starts_with(b"cch=")
            && (index == 0 || !body[index - 1].is_ascii_alphanumeric() && body[index - 1] != b'_')
            && marker[4..9].iter().all(u8::is_ascii_hexdigit)
            && marker[9] == b';'
    });
    let mut encoder = GzEncoder::new(Vec::new(), Compression::new(3));
    encoder.write_all(body)?;
    if !signed {
        let mut rng = rand::rng();
        let padding_len = rng.random_range(0..=256);
        let mut padding = Vec::with_capacity(padding_len + 1);
        padding.push(b'\n');
        for _ in 0..padding_len {
            padding.push(if rng.random_bool(0.5) { b' ' } else { b'\t' });
        }
        encoder.write_all(&padding)?;
    }
    encoder.finish().map(Bytes::from)
}

pub(crate) fn refusal(status: u16, headers: &HeaderMap, body: &[u8]) -> bool {
    if status == StatusCode::UNSUPPORTED_MEDIA_TYPE.as_u16() {
        return true;
    }
    if !matches!(status, 400 | 403) {
        return false;
    }
    let is_anthropic = headers
        .get("request-id")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("req_"))
        || headers.contains_key("cf-ray");
    if !is_anthropic {
        return true;
    }
    status == 400
        && serde_json::from_slice::<serde_json::Value>(body)
            .ok()
            .and_then(|value| {
                value
                    .pointer("/error/message")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
            })
            .is_some_and(|message| {
                message.starts_with("The request body is not valid JSON")
                    || message.starts_with(
                        "Failed to parse request: could not parse request body as JSON",
                    )
            })
}

fn origin(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    Some(parsed.origin().ascii_serialization())
}

#[cfg_attr(not(test), expect(dead_code, reason = "Go gzip request tests reset per-host latches between cases"))]
pub(crate) fn reset_latches_for_test() {
    latches()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clear();
}

#[cfg(test)]
fn latched_for_test(url: &str) -> bool {
    let Some(origin) = origin(url) else {
        return false;
    };
    let now = Instant::now();
    let mut latches = latches()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    latches.retain(|_, until| *until > now);
    latches.contains_key(&origin)
}

pub(crate) fn latch(url: &str) {
    let Some(origin) = origin(url) else { return };
    let now = Instant::now();
    let mut latches = latches()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    latches.retain(|_, until| *until > now);
    if latches.len() >= MAX_LATCHED_ORIGINS
        && let Some(key) = latches.keys().next().cloned()
    {
        latches.remove(&key);
    }
    latches.insert(origin, now + LATCH_TTL);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request_compression_disabled_by_environment() -> bool {
        ["HTTP_PROXY", "http_proxy", "HTTPS_PROXY", "https_proxy"]
            .into_iter()
            .any(|key| std::env::var(key).is_ok_and(|value| !value.trim().is_empty()))
            || std::env::var("NODE_EXTRA_CA_CERTS").is_ok_and(|value| !value.trim().is_empty())
            || ["ROUTER_GZIP_REQUEST_BODIES", "OMNIROUTE_GZIP_REQUEST_BODIES"]
                .into_iter()
                .any(|key| {
                    std::env::var(key).is_ok_and(|value| {
                        matches!(value.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no")
                    })
                })
    }

    #[test]
    fn request_compression_requires_official_direct_large_body() {
        let _guard = TEST_TARGET_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *TEST_TARGET_HOST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        let headers = HeaderMap::new();
        reset_latches_for_test();
        *TEST_TARGET_HOST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some("api.anthropic.com".into());
        assert_eq!(
            eligible("https://api.anthropic.com/v1/messages", None, &headers, MIN_BODY_BYTES),
            !request_compression_disabled_by_environment()
        );
        *TEST_TARGET_HOST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some("127.0.0.1".into());
        let loopback = "http://127.0.0.1:1234/v1/messages";
        assert_eq!(eligible(loopback, None, &headers, MIN_BODY_BYTES), !request_compression_disabled_by_environment());
        *TEST_TARGET_HOST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some("other.example".into());
        assert!(!eligible(loopback, None, &headers, MIN_BODY_BYTES));
        *TEST_TARGET_HOST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        assert!(!eligible(
            "https://api.anthropic.com/v1/messages",
            None,
            &headers,
            MIN_BODY_BYTES - 1
        ));
        assert!(!eligible(
            "https://API.ANTHROPIC.COM:443/v1/messages",
            None,
            &headers,
            MIN_BODY_BYTES - 1
        ));
        assert!(!eligible(
            "https://sub.api.anthropic.com/v1/messages",
            None,
            &headers,
            MIN_BODY_BYTES
        ));
        assert!(!eligible(
            "https://api.anthropic.com/v1/messages",
            Some("http://proxy"),
            &headers,
            MIN_BODY_BYTES
        ));
        let mut encoded = HeaderMap::new();
        encoded.insert(http::header::CONTENT_ENCODING, "br".parse().unwrap());
        assert!(!eligible(
            "https://api.anthropic.com/v1/messages",
            None,
            &encoded,
            MIN_BODY_BYTES
        ));
    }

    #[test]
    fn test_target_host_seam_matches_go_behavior() {
        let _guard = TEST_TARGET_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let headers = HeaderMap::new();
        reset_latches_for_test();
        *TEST_TARGET_HOST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some("localhost".into());
        assert!(eligible(
            "http://localhost:1234/v1/messages",
            None,
            &headers,
            MIN_BODY_BYTES
        ));
        *TEST_TARGET_HOST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some("127.0.0.1".into());
        reset_latches_for_test();
        assert!(eligible(
            "http://127.0.0.1:1234/v1/messages",
            None,
            &headers,
            MIN_BODY_BYTES
        ));
        *TEST_TARGET_HOST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some("other.example".into());
        reset_latches_for_test();
        assert!(!eligible(
            "http://127.0.0.1:1234/v1/messages",
            None,
            &headers,
            MIN_BODY_BYTES
        ));
        *TEST_TARGET_HOST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }

    #[test]
    fn compression_round_trips_and_rejection_distinguishes_validation() {
        let signed = b"{\"model\":\"test\",\"system\":\"cch=abcde;\"}";
        let compressed_signed = compress(signed).unwrap();
        let mut decoder = flate2::read::GzDecoder::new(compressed_signed.as_ref());
        let mut decoded_signed = Vec::new();
        std::io::Read::read_to_end(&mut decoder, &mut decoded_signed).unwrap();
        assert_eq!(decoded_signed, signed);
        let body = vec![b'x'; MIN_BODY_BYTES];
        let compressed = compress(&body).unwrap();
        let mut decoder = flate2::read::GzDecoder::new(compressed.as_ref());
        let mut decoded = Vec::new();
        std::io::Read::read_to_end(&mut decoder, &mut decoded).unwrap();
        assert!(decoded.starts_with(&body));
        let padding = &decoded[MIN_BODY_BYTES..];
        assert!((1..=257).contains(&padding.len()));
        assert_eq!(padding[0], b'\n');
        assert!(padding[1..].iter().all(|byte| matches!(byte, b' ' | b'\t')));
        assert!(refusal(415, &HeaderMap::new(), b""));
        reset_latches_for_test();
        assert!(!latched_for_test("https://api.anthropic.com/v1/messages"));
        latch("https://api.anthropic.com/v1/messages");
        assert!(latched_for_test("https://api.anthropic.com/v1/messages"));
        assert!(!latched_for_test("https://other.example/v1/messages"));
        assert!(!refusal(429, &HeaderMap::new(), b""));
        let mut headers = HeaderMap::new();
        headers.insert("request-id", "req_123".parse().unwrap());
        assert!(!refusal(
            400,
            &headers,
            br#"{"error":{"message":"invalid model"}}"#
        ));
        assert!(refusal(
            400,
            &headers,
            br#"{"error":{"message":"The request body is not valid JSON"}}"#
        ));
    }
}
