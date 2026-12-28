//! Image input on Gemini Web: references are resolved to bytes (guarded against SSRF), uploaded
//! to the content-push service, and the returned paths ride slot 0 of the turn.

use base64::Engine;
use busbar_core::Error;
use busbar_resilience::netguard;
use serde_json::Value;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use super::payload::{Attachment, HeaderValues};
use super::session::{Session, TurnError, request_uuid};

pub const MAX_IMAGE_BYTES: usize = 20 << 20;
const REDIRECT_LIMIT: usize = 10;
const UPLOAD_TENANT: &str = "bard-storage";
const SSRF_REFUSAL: &str = "private address blocked by SSRF protection";
const REMOTE_IMAGE_UA: &str = super::payload::USER_AGENT;

pub fn failure(status: u16, message: impl Into<String>) -> Error {
    Error::Upstream {
        status,
        body: message.into(),
    }
}

#[derive(Debug, Clone)]
pub struct Image {
    pub data: Vec<u8>,
    pub mime: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageSource {
    pub url: String,
    pub name: String,
}

/// Reads every image reference out of one message's content, in any of the three spellings
/// clients send: OpenAI `image_url`, Claude `image`, Responses `input_image`.
pub fn image_sources(content: Option<&Value>) -> Vec<ImageSource> {
    let Some(Value::Array(blocks)) = content else {
        return Vec::new();
    };
    blocks.iter().filter_map(image_source_of).collect()
}

fn string_of(value: Option<&Value>) -> String {
    value.and_then(Value::as_str).unwrap_or_default().to_owned()
}

fn image_source_of(block: &Value) -> Option<ImageSource> {
    let url = match block.get("type").and_then(Value::as_str)? {
        "image_url" => {
            let direct = string_of(block.get("image_url"));
            if direct.is_empty() {
                string_of(block.pointer("/image_url/url"))
            } else {
                direct
            }
        }
        "input_image" => ["image_url", "url", "file_url"]
            .iter()
            .map(|key| string_of(block.get(key)))
            .find(|url| !url.is_empty())
            .unwrap_or_default(),
        "image" => {
            let source = block.get("source")?;
            let data = string_of(source.get("data"));
            if data.is_empty() {
                string_of(source.get("url"))
            } else {
                let mime = string_of(source.get("media_type"));
                let mime = if mime.is_empty() {
                    "image/png".to_owned()
                } else {
                    mime
                };
                format!("data:{mime};base64,{data}")
            }
        }
        _ => return None,
    };
    (!url.is_empty()).then_some(ImageSource {
        url,
        name: String::new(),
    })
}

pub fn image_name(name: &str, mime: &str) -> String {
    let trimmed = name.trim();
    if !trimmed.is_empty() {
        return trimmed
            .chars()
            .map(|c| {
                if matches!(c, '"' | '\r' | '\n') {
                    '_'
                } else {
                    c
                }
            })
            .collect();
    }
    let extension = if mime.contains("jpeg") || mime.contains("jpg") {
        ".jpg"
    } else if mime.contains("webp") {
        ".webp"
    } else if mime.contains("gif") {
        ".gif"
    } else {
        ".png"
    };
    format!("image{extension}")
}

fn decode_data_url(raw: &str, name: &str) -> Result<Image, Error> {
    let Some((header, payload)) = raw.split_once(',') else {
        return Err(failure(
            400,
            "gemini-web: the inline image is not a valid data URL",
        ));
    };
    let mut mime = "image/png".to_owned();
    if let Some(declared) = header.strip_prefix("data:") {
        let declared = declared.trim_end_matches(";base64");
        if !declared.is_empty() {
            mime = declared.to_owned();
        }
    }
    let data = base64::engine::general_purpose::STANDARD
        .decode(payload.trim())
        .map_err(|_| failure(400, "gemini-web: the inline image is not valid base64"))?;
    if data.len() > MAX_IMAGE_BYTES {
        return Err(too_large());
    }
    Ok(Image {
        name: image_name(name, &mime),
        data,
        mime,
    })
}

fn too_large() -> Error {
    failure(
        413,
        format!("gemini-web: an image larger than {MAX_IMAGE_BYTES} bytes is not accepted"),
    )
}

fn sniff_mime(data: &[u8]) -> &'static str {
    match data {
        [0x89, b'P', b'N', b'G', ..] => "image/png",
        [0xFF, 0xD8, 0xFF, ..] => "image/jpeg",
        [b'G', b'I', b'F', b'8', ..] => "image/gif",
        [
            b'R',
            b'I',
            b'F',
            b'F',
            _,
            _,
            _,
            _,
            b'W',
            b'E',
            b'B',
            b'P',
            ..,
        ] => "image/webp",
        _ => "application/octet-stream",
    }
}

/// Refuses a URL whose host is (or resolves to) a private, loopback or link-local address.
/// A host that does not resolve is let through: the dial fails on its own.
pub async fn assert_public_url(raw: &str) -> Result<(), String> {
    let url = url::Url::parse(raw).map_err(|error| error.to_string())?;
    let addresses: Vec<IpAddr> = match url.host().ok_or("URL host is missing")? {
        url::Host::Ipv4(ip) => vec![IpAddr::V4(ip)],
        url::Host::Ipv6(ip) => vec![IpAddr::V6(ip)],
        url::Host::Domain(host) => {
            match tokio::net::lookup_host((host, url.port_or_known_default().unwrap_or(80))).await {
                Ok(found) => found.map(|address| address.ip()).collect(),
                Err(_) => Vec::new(),
            }
        }
    };
    if addresses.into_iter().any(netguard::is_private_ip) {
        return Err(SSRF_REFUSAL.into());
    }
    Ok(())
}

/// Judges one redirect hop of a remote image fetch: a public entry point must not be able to
/// walk the gateway into an internal address.
pub async fn redirect_guard(target: &str, hops_so_far: usize) -> Result<(), String> {
    if hops_so_far >= REDIRECT_LIMIT {
        return Err(format!("stopped after {REDIRECT_LIMIT} redirects"));
    }
    assert_public_url(target)
        .await
        .map_err(|error| format!("redirect refused: {target}: {error}"))
}

/// Connect-time guard: resolves like the system but drops private addresses, closing the
/// DNS-rebind window between the pre-flight check and the dial.
struct StrictDns;

impl reqwest::dns::Resolve for StrictDns {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_owned();
        Box::pin(async move {
            let addresses: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0))
                .await?
                .filter(|address| !netguard::is_private_ip(address.ip()))
                .collect();
            if addresses.is_empty() {
                return Err(SSRF_REFUSAL.into());
            }
            Ok(Box::new(addresses.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

/// The origin the connection was configured with is the operator's own host, not a
/// caller-controlled target.
pub fn configured_image_origin(parsed: &url::Url, configured_origin: &str) -> bool {
    if configured_origin.is_empty() {
        return false;
    }
    parsed.origin().ascii_serialization() == configured_origin.trim_end_matches('/')
}

fn image_client(configured: bool, proxy: Option<&str>) -> Result<reqwest::Client, Error> {
    let mut builder = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(20))
        .connect_timeout(Duration::from_secs(10));
    if !configured {
        builder = builder.dns_resolver(Arc::new(StrictDns));
    }
    if let Some(proxy) = proxy.filter(|proxy| !proxy.is_empty()) {
        builder =
            builder.proxy(reqwest::Proxy::all(proxy).map_err(|error| {
                failure(502, format!("gemini-web: invalid egress proxy: {error}"))
            })?);
    }
    // A caller-supplied URL keeps its dial-time address guard, which a proxy would bypass.
    if configured {
        builder = crate::egress::with_outbound_proxy(builder);
    }
    builder.build().map_err(|error| {
        failure(
            502,
            format!("gemini-web: the image could not be fetched: {error}"),
        )
    })
}

/// Turns one reference into bytes. A caller-supplied URL is judged before the dial and at every
/// redirect hop; the configured origin keeps its own (unguarded-by-SSRF) path.
pub async fn resolve_image(
    source: &ImageSource,
    configured_origin: &str,
    proxy: Option<&str>,
) -> Result<Option<Image>, Error> {
    let raw = source.url.trim();
    if raw.is_empty() {
        return Ok(None);
    }
    if raw.starts_with("data:") {
        return decode_data_url(raw, &source.name).map(Some);
    }
    let parsed = url::Url::parse(raw)
        .ok()
        .filter(|parsed| parsed.has_host())
        .ok_or_else(|| failure(400, "gemini-web: the image URL could not be read"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(failure(
            400,
            "gemini-web: only http and https image URLs are supported",
        ));
    }
    let configured = configured_image_origin(&parsed, configured_origin);
    if !configured && assert_public_url(raw).await.is_err() {
        return Err(failure(
            403,
            format!("gemini-web: the image could not be fetched: {SSRF_REFUSAL}"),
        ));
    }
    let client = image_client(configured, proxy)?;
    let mut target = raw.to_owned();
    let mut hops = 0;
    let response = loop {
        let response = client
            .get(&target)
            .header("user-agent", REMOTE_IMAGE_UA)
            .header(
                "accept",
                "image/avif,image/webp,image/apng,image/*,*/*;q=0.8",
            )
            .send()
            .await
            .map_err(|error| {
                failure(
                    502,
                    format!("gemini-web: the image could not be fetched: {error}"),
                )
            })?;
        if !response.status().is_redirection() {
            break response;
        }
        let Some(next) = response
            .headers()
            .get(http::header::LOCATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|location| response.url().join(location).ok())
        else {
            break response;
        };
        hops += 1;
        if let Err(error) = redirect_guard(next.as_str(), hops).await {
            return Err(failure(
                502,
                format!("gemini-web: the image could not be fetched: {error}"),
            ));
        }
        target = next.to_string();
    };
    if response.status().as_u16() != 200 {
        return Err(failure(
            502,
            format!(
                "gemini-web: the image URL answered HTTP {}",
                response.status().as_u16()
            ),
        ));
    }
    let content_type = response
        .headers()
        .get(http::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let data = response.bytes().await.map_err(|error| {
        failure(
            502,
            format!("gemini-web: the image could not be read: {error}"),
        )
    })?;
    if data.len() > MAX_IMAGE_BYTES {
        return Err(too_large());
    }
    let mime = content_type
        .filter(|mime| !mime.is_empty())
        .unwrap_or_else(|| sniff_mime(&data).to_owned());
    Ok(Some(Image {
        name: image_name(&source.name, &mime),
        data: data.to_vec(),
        mime,
    }))
}

pub async fn collect_images(
    messages: &[Value],
    configured_origin: &str,
    proxy: Option<&str>,
) -> Result<Vec<Image>, Error> {
    let mut images = Vec::new();
    for message in messages {
        for source in image_sources(message.get("content")) {
            if let Some(image) = resolve_image(&source, configured_origin, proxy).await? {
                images.push(image);
            }
        }
    }
    Ok(images)
}

fn multipart_body(boundary: &str, image: &Image) -> Vec<u8> {
    let mut body = Vec::with_capacity(image.data.len() + 256);
    body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    body.extend_from_slice(
        format!(
            "Content-Disposition: form-data; name=\"file\"; filename=\"{}\"\r\nContent-Type: {}\r\n\r\n",
            image.name, image.mime
        )
        .as_bytes(),
    );
    body.extend_from_slice(&image.data);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    body
}

fn path_of(answer: &[u8]) -> Result<String, String> {
    let path = String::from_utf8_lossy(&answer[..answer.len().min(1 << 20)])
        .trim()
        .to_owned();
    if path.starts_with('/') {
        Ok(path)
    } else {
        Err("gemini-web: the upload answer carried no path".into())
    }
}

impl Session {
    pub async fn upload_image(&self, image: &Image) -> Result<Attachment, Error> {
        let primary = match self.upload_multipart(image).await {
            Ok(attachment) => return Ok(attachment),
            Err(error) => error,
        };
        match self.upload_resumable(image).await {
            Ok(attachment) => Ok(attachment),
            Err(fallback) => Err(failure(
                502,
                format!(
                    "gemini-web: the image could not be uploaded ({primary}; the fallback upload failed too: {fallback})"
                ),
            )),
        }
    }

    async fn upload_multipart(&self, image: &Image) -> Result<Attachment, TurnError> {
        let boundary = format!("----GeminiWebUpload{}", request_uuid());
        let content_type = format!("multipart/form-data; boundary={boundary}");
        let mut headers = HeaderValues::new();
        headers.insert("origin".into(), self.endpoints.origin.clone());
        headers.insert("referer".into(), format!("{}/", self.endpoints.origin));
        headers.insert("sec-fetch-site".into(), "cross-site".into());
        headers.insert("x-tenant-id".into(), UPLOAD_TENANT.into());
        headers.insert("push-id".into(), self.push_id().await);
        let response = self
            .xhr(
                &self.endpoints.upload,
                multipart_body(&boundary, image),
                &content_type,
                headers,
                None,
            )
            .await?;
        let status = response.status().as_u16();
        let answer = response.bytes().await.map_err(|error| {
            TurnError::Other(format!("gemini-web: read the upload answer: {error}"))
        })?;
        if status != 200 {
            return Err(TurnError::Other(format!(
                "gemini-web: the upload answered HTTP {status}"
            )));
        }
        Ok(Attachment {
            path: path_of(&answer).map_err(TurnError::Other)?,
            name: image.name.clone(),
        })
    }

    async fn upload_resumable(&self, image: &Image) -> Result<Attachment, TurnError> {
        let content_type = "application/x-www-form-urlencoded;charset=UTF-8";
        let mut headers = HeaderValues::new();
        headers.insert("origin".into(), self.endpoints.origin.clone());
        headers.insert("referer".into(), format!("{}/", self.endpoints.origin));
        headers.insert("sec-fetch-site".into(), "same-site".into());
        headers.insert("x-tenant-id".into(), UPLOAD_TENANT.into());
        headers.insert("push-id".into(), self.push_id().await);
        let mut start = headers.clone();
        start.insert("x-goog-upload-command".into(), "start".into());
        start.insert("x-goog-upload-protocol".into(), "resumable".into());
        start.insert(
            "x-goog-upload-header-content-length".into(),
            image.data.len().to_string(),
        );
        let response = self
            .xhr(
                &self.endpoints.upload_fallback,
                format!("File name: {}", image.name).into_bytes(),
                content_type,
                start,
                None,
            )
            .await?;
        let status = response.status().as_u16();
        if status != 200 {
            return Err(TurnError::Other(format!(
                "gemini-web: the resumable upload answered HTTP {status}"
            )));
        }
        let upload_url = response
            .headers()
            .get("x-goog-upload-url")
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
            .filter(|url| !url.is_empty())
            .ok_or_else(|| {
                TurnError::Other("gemini-web: the resumable upload returned no target URL".into())
            })?;
        let mut finish = headers;
        finish.insert("x-goog-upload-command".into(), "upload, finalize".into());
        finish.insert("x-goog-upload-offset".into(), "0".into());
        let response = self
            .xhr(&upload_url, image.data.clone(), content_type, finish, None)
            .await?;
        let status = response.status().as_u16();
        let answer = response.bytes().await.map_err(|error| {
            TurnError::Other(format!("gemini-web: read the upload answer: {error}"))
        })?;
        if status != 200 {
            return Err(TurnError::Other(format!(
                "gemini-web: the resumable upload answered HTTP {status}"
            )));
        }
        Ok(Attachment {
            path: path_of(&answer).map_err(TurnError::Other)?,
            name: image.name.clone(),
        })
    }
}

/// Uploads every image the conversation names, before the turn is sent: an image the site
/// cannot resolve would otherwise be answered without, as if the client had never sent it.
pub async fn upload_attachments(
    session: &Session,
    messages: &[Value],
    proxy: Option<&str>,
) -> Result<Vec<Attachment>, Error> {
    let images = collect_images(messages, &session.endpoints.origin, proxy).await?;
    let mut attachments = Vec::with_capacity(images.len());
    for image in &images {
        attachments.push(session.upload_image(image).await?);
    }
    Ok(attachments)
}

#[cfg(test)]
mod go_tests {
    use super::*;

    // go: internal/proxy/executor/gemini_web_image_ssrf_test.go::TestGeminiWebImageClientGuardsBothTransports
    #[tokio::test]
    async fn image_clients_block_private_remote_and_allow_configured_origin() {
        let loopback = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = loopback.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(loopback, axum::Router::new().route("/image", axum::routing::get(|| async { (http::StatusCode::OK, "image") }))).await.unwrap();
        });
        let url = format!("http://{address}/image");
        let source = ImageSource { url: url.clone(), name: "image.png".into() };
        assert!(resolve_image(&source, "", None).await.is_err());
        let resolved = resolve_image(&source, &format!("http://{address}"), None).await.unwrap().expect("configured origin image");
        assert_eq!(resolved.data, b"image");
        server.abort();
    }
}
