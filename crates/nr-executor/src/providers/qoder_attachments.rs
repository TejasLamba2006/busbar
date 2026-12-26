//! Qoder attachment rewrite and OSS image upload (Go `qoder_attachments.go`,
//! `qoder_attachments_wire.go`; upstream `shared/qoder/attachments.js`).
//!
//! Native qodercli PUTs image bytes to `/algo/api/v2/image/upload` (COSY-signed multipart) and
//! sends the returned OSS URL. Agents send data-URIs instead, which would turn a 10MB image
//! into a 30MB JSON body and a 413. This uploads inlined images (cached by sha256), stubs
//! non-image files, and caps leftover data-URIs so the chat JSON stays small.

use std::{collections::HashMap, sync::LazyLock};

use async_trait::async_trait;
use base64::Engine as _;
use regex::Regex;
use serde_json::{Map, Value, json};
use sha2::{Digest as _, Sha256};

use super::{
    qoder_cosy::{QoderCosyCreds, build_cosy_headers},
    qoder_credentials::Doer,
    qoder_endpoints::{self, Region},
    qoder_request::{
        BLOCK_DOCUMENT, BLOCK_FILE, BLOCK_IMAGE, BLOCK_IMAGE_URL, BLOCK_TEXT, file_name,
    },
};

/// Images above this are stubbed without an upload attempt (upstream `MAX_IMAGE_BYTES`, 10MB).
pub(crate) const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;
/// Drop remaining inlined binaries when the body would still exceed this (6 MiB).
pub(crate) const MAX_PAYLOAD_BYTES: usize = 6 * 1024 * 1024;
/// After a failed upload tiny data-URIs stay inline; anything larger is stubbed (512 KiB).
pub(crate) const INLINE_FALLBACK_MAX_BYTES: usize = 512 * 1024;

static IMAGE_MIME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^image/").expect("static regex"));
static DATA_URI: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)data:[^;]+;base64,[A-Za-z0-9+/=\s]+").expect("static regex"));

/// Go `qoderUploadFn`: an image uploader returning the OSS URL.
#[async_trait]
pub(crate) trait Uploader: Send + Sync {
    async fn upload(&self, buffer: &[u8], media_type: &str) -> Result<String, String>;
}

pub(crate) fn mime_ext(mime: &str) -> &'static str {
    let mime = mime.to_lowercase();
    if mime.contains("png") {
        "png"
    } else if mime.contains("jpeg") || mime.contains("jpg") {
        "jpg"
    } else if mime.contains("gif") {
        "gif"
    } else if mime.contains("webp") {
        "webp"
    } else if mime.contains("bmp") {
        "bmp"
    } else if mime.contains("pdf") {
        "pdf"
    } else {
        "bin"
    }
}

pub(crate) fn decoded_bytes(b64: &str) -> usize {
    b64.chars()
        .filter(|character| !matches!(character, ' ' | '\t' | '\n' | '\r'))
        .count()
        * 3
        / 4
}

pub(crate) fn stub_text(name: &str, mime: &str, size_bytes: usize, reason: &str) -> String {
    let label = [name, mime, "attachment"]
        .into_iter()
        .find(|label| !label.is_empty())
        .unwrap_or("attachment");
    let size = if size_bytes > 0 {
        format!(", {size_bytes} bytes")
    } else {
        String::new()
    };
    format!("[file omitted: {label}{size} — {reason}]")
}

/// Go `qoderBuildMultipartFile`: `(boundary, body)`.
pub(crate) fn build_multipart_file(
    data: &[u8],
    file_name: &str,
    media_type: &str,
) -> (String, Vec<u8>) {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let boundary = format!(
        "----9routerQoder{nanos:x}{}",
        &uuid::Uuid::new_v4().to_string()[..8]
    );
    let file_name = if file_name.is_empty() {
        format!("upload.{}", mime_ext(media_type))
    } else {
        file_name.to_owned()
    };
    let media_type = if media_type.is_empty() {
        "application/octet-stream"
    } else {
        media_type
    };
    let mut body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{file_name}\"\r\nContent-Type: {media_type}\r\n\r\n"
    )
    .into_bytes();
    body.extend_from_slice(data);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    (boundary, body)
}

/// Go `qoderExtractURLFromUploadResponse`.
pub(crate) fn extract_url_from_upload_response(body: &[u8]) -> String {
    let Ok(Value::Object(root)) = serde_json::from_slice::<Value>(body) else {
        return String::new();
    };
    let result = root
        .get("result")
        .and_then(Value::as_object)
        .unwrap_or(&root);
    for candidate in [
        result.get("imageUrls"),
        result.get("image_urls"),
        root.get("imageUrls"),
        root.get("image_urls"),
    ] {
        if let Some(url) = candidate
            .and_then(Value::as_array)
            .and_then(|urls| urls.first())
            .and_then(Value::as_str)
            .filter(|url| !url.is_empty())
        {
            return url.to_owned();
        }
    }
    for key in [
        "imageUrl",
        "image_url",
        "url",
        "ossUrl",
        "oss_url",
        "originalUrl",
        "originUrl",
        "link",
        "image",
    ] {
        for candidate in [result, &root] {
            if let Some(url) = candidate
                .get(key)
                .and_then(Value::as_str)
                .filter(|url| !url.is_empty())
            {
                return url.to_owned();
            }
        }
    }
    match root
        .get("body")
        .and_then(Value::as_str)
        .filter(|inner| !inner.is_empty())
    {
        Some(inner) => extract_url_from_upload_response(inner.as_bytes()),
        None => String::new(),
    }
}

/// Go `defaultQoderUploadImage`: PUT to the COSY-signed upload endpoint.
pub(crate) struct DefaultUploader<'a> {
    pub doer: &'a dyn Doer,
    pub creds: &'a QoderCosyCreds,
    pub region: Region,
}

#[async_trait]
impl Uploader for DefaultUploader<'_> {
    async fn upload(&self, buffer: &[u8], media_type: &str) -> Result<String, String> {
        let host = qoder_endpoints::inference_host(self.region, &self.creds.auth_token);
        let upload_url = format!(
            "https://{host}/algo{}?request_id={}",
            qoder_endpoints::IMAGE_UPLOAD_SIG_PATH,
            uuid::Uuid::new_v4()
        );
        let file_name = format!("image.{}", mime_ext(media_type));
        let (boundary, body) = build_multipart_file(buffer, &file_name, media_type);
        let signature_body = body.len().to_string();
        let mut headers = build_cosy_headers(
            &body,
            &upload_url,
            self.creds,
            Some(signature_body.as_bytes()),
        )
        .map_err(|error| format!("build upload COSY headers: {error}"))?;
        headers.insert("Accept".into(), "application/json".into());
        headers.insert(
            "Content-Type".into(),
            format!("multipart/form-data; boundary={boundary}"),
        );
        headers.insert(
            "AI-CLIENT-TIMESTAMP".into(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs()
                .to_string(),
        );
        headers.insert("Accept-Encoding".into(), "identity".into());
        let (status, response) = self
            .doer
            .send("PUT", &upload_url, &headers, Some(&body))
            .await
            .map_err(|error| format!("upload image: {error}"))?;
        if !(200..300).contains(&status) {
            return Err(format!(
                "HTTP {status}: {}",
                super::qoder_credentials::truncate(&String::from_utf8_lossy(&response), 180)
            ));
        }
        let url = extract_url_from_upload_response(&response);
        if url.is_empty() {
            return Err("upload response missing url".into());
        }
        Ok(url)
    }
}

struct UploadCtx<'a> {
    uploader: Option<&'a dyn Uploader>,
    cache: HashMap<String, String>,
}

struct UploadResult {
    url: String,
    keep: bool,
    bytes: usize,
}

impl UploadResult {
    fn stub(bytes: usize) -> Self {
        Self {
            url: String::new(),
            keep: false,
            bytes,
        }
    }
}

async fn upload_image_data(
    uctx: &mut UploadCtx<'_>,
    b64: &str,
    media_type: &str,
) -> Option<UploadResult> {
    let compact = b64
        .chars()
        .filter(|character| !matches!(character, ' ' | '\t' | '\n' | '\r'))
        .collect::<String>();
    if compact.is_empty() {
        return None;
    }
    let bytes = compact.len() * 3 / 4;
    if bytes > MAX_IMAGE_BYTES {
        return Some(UploadResult::stub(bytes));
    }
    let Ok(raw) = base64::engine::general_purpose::STANDARD.decode(&compact) else {
        return Some(UploadResult::stub(bytes));
    };
    let digest = hex::encode(Sha256::digest(&raw));
    if let Some(cached) = uctx.cache.get(&digest) {
        return Some(UploadResult {
            url: cached.clone(),
            keep: false,
            bytes,
        });
    }
    if let Some(uploader) = uctx.uploader
        && let Ok(url) = uploader.upload(&raw, media_type).await
        && !url.is_empty()
    {
        uctx.cache.insert(digest, url.clone());
        return Some(UploadResult {
            url,
            keep: false,
            bytes,
        });
    }
    if bytes <= INLINE_FALLBACK_MAX_BYTES {
        Some(UploadResult {
            url: String::new(),
            keep: true,
            bytes,
        })
    } else {
        Some(UploadResult::stub(bytes))
    }
}

/// Go `qoderParseDataURI`: `data:image/png;base64,...` into `(mime, base64)`.
pub(crate) fn parse_data_uri(uri: &str) -> Option<(&str, &str)> {
    if !uri.get(..5)?.eq_ignore_ascii_case("data:") {
        return None;
    }
    let rest = &uri[5..];
    let (mime, after) = rest.split_once(';')?;
    if !after.get(..7)?.eq_ignore_ascii_case("base64,") {
        return None;
    }
    Some((mime, &after[7..]))
}

fn image_block(url: &str) -> Value {
    json!({"type": BLOCK_IMAGE_URL, "image_url": {"url": url}})
}

fn text_block(text: String) -> Value {
    json!({"type": BLOCK_TEXT, "text": text})
}

fn image_url_text(block: &Value) -> String {
    match block.get("image_url") {
        Some(Value::String(url)) => url.clone(),
        Some(Value::Object(object)) => object
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        _ => String::new(),
    }
}

/// Replaces every data URI in `text` above the inline budget with a stub.
fn strip_large_data_uris(text: &str) -> String {
    DATA_URI
        .replace_all(text, |captures: &regex::Captures<'_>| {
            let matched = &captures[0];
            let (mime, bytes) = match parse_data_uri(matched.trim()) {
                Some((mime, b64)) => (mime, decoded_bytes(b64)),
                None => ("", matched.len()),
            };
            if bytes <= INLINE_FALLBACK_MAX_BYTES {
                matched.to_owned()
            } else {
                stub_text(
                    "",
                    mime,
                    bytes,
                    "inlined data URI stripped from Qoder context",
                )
            }
        })
        .into_owned()
}

async fn rewrite_block(block: &Value, uctx: &mut UploadCtx<'_>) -> Option<Value> {
    let block_type = block
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default();
    match block_type {
        BLOCK_IMAGE_URL => {
            let raw = image_url_text(block);
            if raw.is_empty() {
                return None;
            }
            if raw.starts_with("http://") || raw.starts_with("https://") {
                return Some(image_block(&raw));
            }
            let Some((mime, b64)) = parse_data_uri(&raw) else {
                return Some(text_block(stub_text(
                    "attachment",
                    "",
                    0,
                    "unreadable data URI",
                )));
            };
            if !IMAGE_MIME.is_match(mime) {
                return Some(text_block(stub_text(
                    "file",
                    mime,
                    decoded_bytes(b64),
                    "non-image bytes are not inlined into Qoder context",
                )));
            }
            let upload = upload_image_data(uctx, b64, mime).await;
            if let Some(upload) = &upload {
                if !upload.url.is_empty() {
                    return Some(image_block(&upload.url));
                }
                if upload.keep {
                    return Some(image_block(&raw));
                }
            }
            return Some(text_block(stub_text(
                "image",
                mime,
                upload.map_or(0, |upload| upload.bytes),
                "upload failed; not inlined",
            )));
        }
        BLOCK_IMAGE => {
            let source = block.get("source").and_then(Value::as_object);
            let source_type = source
                .and_then(|source| source.get("type"))
                .and_then(Value::as_str);
            if source_type == Some("url")
                && let Some(url) = source
                    .and_then(|source| source.get("url"))
                    .and_then(Value::as_str)
                    .filter(|url| !url.is_empty())
            {
                return Some(image_block(url));
            }
            if source_type == Some("base64") {
                let data = source
                    .and_then(|source| source.get("data"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let mime = source
                    .and_then(|source| source.get("media_type"))
                    .and_then(Value::as_str)
                    .filter(|mime| !mime.is_empty())
                    .unwrap_or("image/png");
                let upload = upload_image_data(uctx, data, mime).await;
                if let Some(upload) = &upload {
                    if !upload.url.is_empty() {
                        return Some(image_block(&upload.url));
                    }
                    if upload.keep {
                        return Some(image_block(&format!("data:{mime};base64,{data}")));
                    }
                }
                return Some(text_block(stub_text(
                    "image",
                    mime,
                    upload.map_or(0, |upload| upload.bytes),
                    "upload failed; not inlined",
                )));
            }
        }
        BLOCK_FILE => {
            let file = block.get("file").and_then(Value::as_object);
            let name = file_name(block);
            let data_uri = file
                .and_then(|file| file.get("file_data"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            let (mut mime, mut b64) = (String::new(), String::new());
            if !data_uri.is_empty() {
                if let Some((found_mime, found_b64)) = parse_data_uri(data_uri) {
                    mime = found_mime.to_owned();
                    b64 = found_b64.to_owned();
                } else if !data_uri.starts_with("data:") {
                    b64 = data_uri.to_owned();
                }
            }
            if mime.is_empty()
                && let Some(format) = file
                    .and_then(|file| file.get("format"))
                    .and_then(Value::as_str)
            {
                mime = format.to_owned();
            }
            if mime.is_empty() {
                mime = "application/octet-stream".into();
            }
            if !b64.is_empty()
                && IMAGE_MIME.is_match(&mime)
                && let Some(upload) = upload_image_data(uctx, &b64, &mime).await
                && !upload.url.is_empty()
            {
                return Some(image_block(&upload.url));
            }
            return Some(text_block(stub_text(
                &name,
                &mime,
                decoded_bytes(&b64),
                "Qoder reads documents via its file API, not inlined bytes",
            )));
        }
        BLOCK_DOCUMENT => {
            let source = block.get("source").and_then(Value::as_object);
            let name = block
                .get("title")
                .and_then(Value::as_str)
                .filter(|title| !title.is_empty())
                .unwrap_or("document");
            let data = source
                .and_then(|source| source.get("data"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            if source
                .and_then(|source| source.get("type"))
                .and_then(Value::as_str)
                == Some("base64")
                && !data.is_empty()
            {
                let mime = source
                    .and_then(|source| source.get("media_type"))
                    .and_then(Value::as_str)
                    .filter(|mime| !mime.is_empty())
                    .unwrap_or("application/pdf");
                if IMAGE_MIME.is_match(mime)
                    && let Some(upload) = upload_image_data(uctx, data, mime).await
                    && !upload.url.is_empty()
                {
                    return Some(image_block(&upload.url));
                }
                return Some(text_block(stub_text(
                    name,
                    mime,
                    decoded_bytes(data),
                    "Qoder reads documents via its file API, not inlined bytes",
                )));
            }
        }
        _ => {}
    }
    if let Some(text) = block.get("text").and_then(Value::as_str)
        && text.contains("data:")
        && text.len() > 8192
    {
        let mut copy = block.clone();
        copy["text"] = Value::String(strip_large_data_uris(text));
        return Some(copy);
    }
    Some(block.clone())
}

async fn rewrite_content(content: &Value, uctx: &mut UploadCtx<'_>) -> Value {
    match content {
        Value::String(text) if text.contains("data:") && text.len() > 8192 => {
            Value::String(strip_large_data_uris(text))
        }
        Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                if item.is_object() {
                    if let Some(next) = rewrite_block(item, uctx).await {
                        out.push(next);
                    }
                } else {
                    out.push(item.clone());
                }
            }
            if out.is_empty() {
                Value::String(String::new())
            } else {
                Value::Array(out)
            }
        }
        other => other.clone(),
    }
}

fn strip_remaining_data_uris(messages: &mut [Value]) {
    let stub = |matched: &str| stub_text("", "", matched.len(), "payload over Qoder size budget");
    for message in messages.iter_mut().filter_map(Value::as_object_mut) {
        match message.get("content") {
            Some(Value::String(content)) if content.contains("data:") => {
                let next = DATA_URI
                    .replace_all(content, |captures: &regex::Captures<'_>| stub(&captures[0]))
                    .into_owned();
                message.insert("content".into(), Value::String(next));
            }
            Some(Value::Array(blocks)) => {
                let mut next = Vec::with_capacity(blocks.len());
                for block in blocks {
                    if block.get("type").and_then(Value::as_str) == Some(BLOCK_IMAGE_URL)
                        && image_url_text(block).starts_with("data:")
                    {
                        next.push(text_block(stub_text(
                            "image",
                            "",
                            0,
                            "payload over Qoder size budget",
                        )));
                        continue;
                    }
                    if let Some(text) = block.get("text").and_then(Value::as_str)
                        && text.contains("data:")
                    {
                        let mut copy = block.clone();
                        copy["text"] = Value::String(
                            DATA_URI
                                .replace_all(text, |captures: &regex::Captures<'_>| {
                                    stub(&captures[0])
                                })
                                .into_owned(),
                        );
                        next.push(copy);
                        continue;
                    }
                    next.push(block.clone());
                }
                message.insert("content".into(), Value::Array(next));
            }
            _ => {}
        }
    }
}

/// Go `QoderAttachmentStats`.
#[derive(Debug, Default)]
pub(crate) struct Stats {
    pub image_urls: Vec<String>,
    pub uploaded: usize,
    pub stubbed: usize,
}

/// Go `RewriteQoderMessageAttachments`: rewrites OpenAI-shaped messages in place; uploads
/// data-URI images, stubs non-image files, and enforces payload budgets.
pub(crate) async fn rewrite_message_attachments(
    messages: &mut Vec<Value>,
    uploader: Option<&dyn Uploader>,
) -> Stats {
    let mut stats = Stats::default();
    if messages.is_empty() {
        return stats;
    }
    let mut uctx = UploadCtx {
        uploader,
        cache: HashMap::new(),
    };
    for message in messages.iter_mut() {
        let Some(object) = message.as_object_mut() else {
            continue;
        };
        fold_images_sidecar(object);
        let content = object.get("content").cloned().unwrap_or(Value::Null);
        object.insert("content".into(), rewrite_content(&content, &mut uctx).await);
    }
    for message in messages.iter() {
        let Some(blocks) = message.get("content").and_then(Value::as_array) else {
            continue;
        };
        for block in blocks {
            match block.get("type").and_then(Value::as_str) {
                Some(BLOCK_IMAGE_URL) => {
                    let raw = image_url_text(block);
                    let lower = raw.to_lowercase();
                    if lower.starts_with("http://") || lower.starts_with("https://") {
                        stats.image_urls.push(raw);
                    }
                }
                Some(BLOCK_TEXT)
                    if block
                        .get("text")
                        .and_then(Value::as_str)
                        .is_some_and(|text| text.starts_with("[file omitted:")) =>
                {
                    stats.stubbed += 1;
                }
                _ => {}
            }
        }
    }
    stats.uploaded = stats.image_urls.len();
    if serde_json::to_vec(messages).map_or(0, |encoded| encoded.len()) > MAX_PAYLOAD_BYTES {
        strip_remaining_data_uris(messages);
    }
    stats
}

/// Ollama-style `images` sidecar: folded into content so normalization sees the blocks.
fn fold_images_sidecar(message: &mut Map<String, Value>) {
    let extras = match message.get("images").and_then(Value::as_array) {
        Some(images) if !images.is_empty() => images
            .iter()
            .filter_map(Value::as_str)
            .filter(|image| !image.is_empty())
            .map(image_block)
            .collect::<Vec<_>>(),
        _ => return,
    };
    let content = match message.get("content") {
        Some(Value::Array(blocks)) => Value::Array(blocks.iter().cloned().chain(extras).collect()),
        Some(Value::String(text)) => Value::Array(
            std::iter::once(text_block(text.clone()))
                .chain(extras)
                .collect(),
        ),
        _ => Value::Array(extras),
    };
    message.insert("content".into(), content);
    message.remove("images");
}
