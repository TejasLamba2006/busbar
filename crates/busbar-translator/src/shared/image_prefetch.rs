//! Safe remote image inlining with transport supplied by the caller.

use base64::{Engine as _, engine::general_purpose::STANDARD};
use futures::future::join_all;
use serde_json::Value;
use std::net::IpAddr;
use std::time::Duration;
use url::Url;

pub const STATUS_BAD_REQUEST: u16 = 400;
pub const STATUS_BAD_GATEWAY: u16 = 502;
pub const STATUS_GATEWAY_TIMEOUT: u16 = 504;
pub const STATUS_CLIENT_CLOSED_REQUEST: u16 = 499;
pub const DEFAULT_MAX_IMAGES: usize = 4;
/// Go `defaultPrefetchOptions`: the raw size whose base64 form fits 20 MiB.
pub const DEFAULT_MAX_BYTES: usize = max_raw_size_for_base64_limit(20 << 20) as usize;
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(15);

/// Largest raw payload that can be base64-encoded within a byte limit.
pub const fn max_raw_size_for_base64_limit(limit_bytes: u64) -> u64 {
    limit_bytes / 4 * 3
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrefetchError {
    InvalidScheme,
    SsrfBlocked,
    UnsupportedMime,
    PayloadExceeded,
    Network,
    Timeout,
    Canceled,
}
impl PrefetchError {
    pub fn status(self) -> u16 {
        match self {
            Self::InvalidScheme
            | Self::SsrfBlocked
            | Self::UnsupportedMime
            | Self::PayloadExceeded => STATUS_BAD_REQUEST,
            Self::Timeout => STATUS_GATEWAY_TIMEOUT,
            Self::Canceled => STATUS_CLIENT_CLOSED_REQUEST,
            Self::Network => STATUS_BAD_GATEWAY,
        }
    }
    pub fn category(self) -> &'static str {
        match self {
            Self::InvalidScheme => "invalid_scheme",
            Self::SsrfBlocked => "ssrf_blocked",
            Self::UnsupportedMime => "unsupported_mime",
            Self::PayloadExceeded => "payload_exceeded",
            Self::Network => "egress_network_error",
            Self::Timeout => "gateway_timeout",
            Self::Canceled => "downstream_canceled",
        }
    }
}

#[derive(Debug, Clone)]
pub struct PrefetchOptions {
    pub max_images: usize,
    pub max_bytes: usize,
    pub timeout: Duration,
    pub allow_loopback: bool,
}
impl Default for PrefetchOptions {
    fn default() -> Self {
        Self {
            max_images: DEFAULT_MAX_IMAGES,
            max_bytes: DEFAULT_MAX_BYTES,
            timeout: DEFAULT_TIMEOUT,
            allow_loopback: false,
        }
    }
}

#[derive(Debug)]
pub struct FetchResponse {
    pub status: u16,
    pub content_type: String,
    pub body: Vec<u8>,
    pub content_length: Option<u64>,
}

/// Performs HTTP fetches. Implementations must re-check resolved peer addresses
/// and each redirect target; URL validation here only covers the literal host.
pub trait ImageFetcher: Send + Sync {
    /// Implementations must restrict redirects to at most three and validate each hop.
    fn fetch(
        &self,
        url: Url,
        timeout: Duration,
    ) -> impl Future<Output = Result<FetchResponse, PrefetchError>> + Send;
}

pub fn validate_prefetch_url(raw: &str, allow_loopback: bool) -> Result<Url, PrefetchError> {
    let url = Url::parse(raw).map_err(|_| PrefetchError::InvalidScheme)?;
    if !matches!(url.scheme(), "https" | "http") || url.host_str().is_none() {
        return Err(PrefetchError::InvalidScheme);
    }
    let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
    if host == "metadata.google.internal" || host == "localhost" && !allow_loopback {
        return Err(PrefetchError::SsrfBlocked);
    }
    if host.contains('%') {
        return Err(PrefetchError::SsrfBlocked);
    }
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = host.parse::<IpAddr>() {
        if private_or_reserved(ip) && !(allow_loopback && ip.is_loopback()) {
            return Err(PrefetchError::SsrfBlocked);
        }
        if url.scheme() != "https" && !(allow_loopback && ip.is_loopback()) {
            return Err(PrefetchError::InvalidScheme);
        }
    } else if url.scheme() != "https" {
        return Err(PrefetchError::InvalidScheme);
    }
    Ok(url)
}

fn private_or_reserved(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, c, d] = ip.octets();
            ip.is_private()
                || ip.is_loopback()
                || ip.is_link_local()
                || ip.is_unspecified()
                || ip.is_broadcast()
                || a == 0
                || a >= 224
                || (a == 100 && (64..=127).contains(&b))
                || (a == 192 && b == 0 && c == 0)
                || (a == 192 && b == 0 && c == 2)
                || (a == 192 && b == 88 && c == 99)
                || (a == 198 && (b == 18 || b == 19))
                || (a == 198 && b == 51 && c == 100)
                || (a == 203 && b == 0 && c == 113)
                || (a == 255 && b == 255 && c == 255 && d == 255)
        }
        IpAddr::V6(ip) => {
            let segments = ip.segments();
            ip.is_loopback()
                || ip.is_unspecified()
                || ip.is_unique_local()
                || ip.is_unicast_link_local()
                || (segments[0] & 0xffc0) == 0xfe80
                || (segments[0] & 0xffc0) == 0xfec0
                || (segments[0] & 0xff00) == 0xff00
                || (segments[0] & 0xfe00) == 0x2000 && segments[1] == 0x0db8
                || ip
                    .to_ipv4_mapped()
                    .is_some_and(|v4| private_or_reserved(IpAddr::V4(v4)))
        }
    }
}

pub fn validate_prefetch_mime(content_type: &str) -> Result<&'static str, PrefetchError> {
    let mime = content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    match mime.as_str() {
        "image/jpeg" => Ok("image/jpeg"),
        "image/png" => Ok("image/png"),
        "image/webp" => Ok("image/webp"),
        "image/gif" => Ok("image/gif"),
        _ => Err(PrefetchError::UnsupportedMime),
    }
}

pub fn prefetch_mime_type(declared: &str, bytes: &[u8]) -> Result<&'static str, PrefetchError> {
    validate_prefetch_mime(declared)?;
    let sniffed = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        "image/jpeg"
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        "image/gif"
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "image/webp"
    } else {
        return Err(PrefetchError::UnsupportedMime);
    };
    validate_prefetch_mime(sniffed)
}

/// Fetches and rewrites remote images in OpenAI/Responses/Claude content blocks.
pub async fn prefetch_inline_images<F: ImageFetcher>(
    body: &[u8],
    options: &PrefetchOptions,
    fetcher: &F,
) -> Vec<u8> {
    let Ok(mut root) = serde_json::from_slice::<Value>(body) else {
        return body.to_vec();
    };
    let Some(object) = root.as_object() else {
        return body.to_vec();
    };
    let key = if object.contains_key("messages") {
        "messages"
    } else if object.contains_key("input") {
        "input"
    } else {
        return body.to_vec();
    };
    let max_images = if options.max_images == 0 {
        DEFAULT_MAX_IMAGES
    } else {
        options.max_images
    };
    let max_bytes = if options.max_bytes == 0 {
        DEFAULT_MAX_BYTES
    } else {
        options.max_bytes
    };
    let mut urls = Vec::new();
    {
        let Some(items) = object.get(key).and_then(Value::as_array) else {
            return body.to_vec();
        };
        for (item_index, item) in items.iter().enumerate() {
            collect_item(item, vec![item_index], &mut urls);
        }
    }
    let mut rewritten = false;
    let mut fetched = 0;
    let mut offset = 0;
    while offset < urls.len() && fetched < max_images {
        let width = (max_images - fetched).min(urls.len() - offset);
        let wave = &urls[offset..offset + width];
        let results = join_all(wave.iter().map(|(_, raw)| async move {
            let url = validate_prefetch_url(raw, options.allow_loopback)?;
            let response = fetcher
                .fetch(
                    url,
                    if options.timeout.is_zero() {
                        DEFAULT_TIMEOUT
                    } else {
                        options.timeout
                    },
                )
                .await?;
            if !(200..300).contains(&response.status) {
                return Err(PrefetchError::Network);
            }
            if response
                .content_length
                .is_some_and(|length| length > max_bytes as u64)
                || response.body.len() > max_bytes
            {
                return Err(PrefetchError::PayloadExceeded);
            }
            let mime = prefetch_mime_type(&response.content_type, &response.body)?;
            Ok((mime, STANDARD.encode(&response.body)))
        }))
        .await;
        for ((path, _), result) in wave.iter().zip(results) {
            let Ok((mime, encoded)) = result else {
                continue;
            };
            if let Some(block) = root
                .get_mut(key)
                .and_then(|items| value_at_path_mut(items, path))
            {
                if block.pointer("/source/type").and_then(Value::as_str) == Some("url") {
                    block["source"] =
                        serde_json::json!({"type":"base64","media_type":mime,"data":encoded});
                } else if let Some(image_url) = block.get_mut("image_url") {
                    let data_url = Value::String(format!("data:{mime};base64,{encoded}"));
                    if let Some(object) = image_url.as_object_mut() {
                        object.insert("url".into(), data_url);
                    } else {
                        *image_url = data_url;
                    }
                } else {
                    continue;
                }
            } else {
                continue;
            }
            rewritten = true;
            fetched += 1;
        }
        offset += width;
    }
    if !rewritten {
        return body.to_vec();
    }
    serde_json::to_vec(&root).unwrap_or_else(|_| body.to_vec())
}

type ImagePath = Vec<usize>;
fn collect_item(item: &Value, path: ImagePath, out: &mut Vec<(ImagePath, String)>) {
    let blocks = item
        .get("content")
        .and_then(Value::as_array)
        .or_else(|| item.get("input").and_then(Value::as_array));
    let Some(blocks) = blocks else { return };
    for (index, block) in blocks.iter().enumerate() {
        let kind = block
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let mut block_path = path.clone();
        block_path.push(index);
        let raw = match kind {
            "image_url" => block
                .pointer("/image_url/url")
                .and_then(Value::as_str)
                .or_else(|| block.get("image_url").and_then(Value::as_str)),
            "input_image" => block.get("image_url").and_then(Value::as_str),
            "image" => block
                .pointer("/source/url")
                .and_then(Value::as_str)
                .filter(|_| block.pointer("/source/type").and_then(Value::as_str) == Some("url")),
            _ => None,
        };
        if let Some(url) =
            raw.filter(|url| url.starts_with("http://") || url.starts_with("https://"))
        {
            out.push((block_path, url.to_owned()));
        } else if kind == "tool_result" {
            collect_item(block, block_path, out);
        }
    }
}
fn value_at_path_mut<'a>(items: &'a mut Value, path: &[usize]) -> Option<&'a mut Value> {
    let (first, rest) = path.split_first()?;
    let mut value = items.get_mut(*first)?;
    for index in rest {
        let blocks = if value.get("content").is_some() {
            value.get_mut("content")?
        } else {
            value.get_mut("input")?
        };
        value = blocks.get_mut(*index)?;
    }
    Some(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Padded base64 byte length of `raw_len` raw bytes.
    fn estimate_base64_payload_size(raw_len: u64) -> u64 {
        raw_len.div_ceil(3) * 4
    }

    #[test]
    fn base64_size_calculation_matches_padding_boundaries() {
        assert_eq!(
            (0..=6)
                .map(estimate_base64_payload_size)
                .collect::<Vec<_>>(),
            [0, 4, 4, 4, 8, 8, 8]
        );
        for limit in [5 << 20, 10 << 20, 20 << 20] {
            let raw = max_raw_size_for_base64_limit(limit);
            assert!(estimate_base64_payload_size(raw) <= limit);
            assert!(estimate_base64_payload_size(raw + 4) > limit);
        }
    }

    #[test]
    fn rejects_private_targets_and_non_https_remote_hosts() {
        assert_eq!(
            validate_prefetch_url("http://127.0.0.1/a", false).err(),
            Some(PrefetchError::SsrfBlocked)
        );
        assert_eq!(
            validate_prefetch_url("http://example.com/a", false).err(),
            Some(PrefetchError::InvalidScheme)
        );
        assert!(validate_prefetch_url("https://example.com/a", false).is_ok());
    }
    #[test]
    fn mime_allowlist_and_magic_bytes_both_apply() {
        assert_eq!(
            prefetch_mime_type("image/png", b"\x89PNG\r\n\x1a\n"),
            Ok("image/png")
        );
        assert_eq!(
            prefetch_mime_type("image/svg+xml", b"<svg/>"),
            Err(PrefetchError::UnsupportedMime)
        );
        assert_eq!(prefetch_mime_type("image/png", b"GIF89a"), Ok("image/gif"));
    }

    #[test]
    fn rejects_reserved_metadata_addresses_but_keeps_public_boundaries() {
        for address in ["100.64.0.1", "100.100.100.200", "192.0.0.192", "198.18.0.1"] {
            assert_eq!(
                validate_prefetch_url(&format!("https://{address}/a"), false).err(),
                Some(PrefetchError::SsrfBlocked)
            );
        }
        for address in ["100.63.255.255", "100.128.0.1", "1.1.1.1"] {
            assert!(validate_prefetch_url(&format!("https://{address}/a"), false).is_ok());
        }
    }

    struct StaticFetcher;
    impl ImageFetcher for StaticFetcher {
        async fn fetch(&self, _: Url, _: Duration) -> Result<FetchResponse, PrefetchError> {
            Ok(FetchResponse {
                status: 200,
                content_type: "image/png".into(),
                body: b"\x89PNG\r\n\x1a\n".to_vec(),
                content_length: None,
            })
        }
    }

    #[tokio::test]
    async fn rewrites_image_url_and_preserves_large_numbers() {
        let input = br#"{"messages":[{"content":[{"type":"image_url","image_url":{"url":"https://images.example/a"}}]}],"seed":9007199254740993}"#;
        let output =
            prefetch_inline_images(input, &PrefetchOptions::default(), &StaticFetcher).await;
        let value: Value = serde_json::from_slice(&output).unwrap_or(Value::Null);
        assert_eq!(
            value["messages"][0]["content"][0]["image_url"]["url"],
            "data:image/png;base64,iVBORw0KGgo="
        );
        assert_eq!(value["seed"], 9007199254740993_u64);
    }
}
