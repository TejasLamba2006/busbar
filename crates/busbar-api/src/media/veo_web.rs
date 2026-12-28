//! veoaifree.com free media generator, ported from Go `veoaifree_web.go` (upstream
//! `open-sse/executors/veoaifree-web.js`): a WordPress AJAX API with no credentials (rate limited
//! to ~6 requests/hour per IP). This file holds the session, nonce, AJAX and artifact-guard
//! plumbing plus the image lane; the video lane is in `veo_video.rs`. Image: the nano-banana
//! generator answering URLs or raw base64 parts. Every artifact host is resolved and checked
//! against private ranges before the download, and the mp4 magic is verified.

use std::{collections::BTreeMap, net::IpAddr, sync::LazyLock, time::Duration};

use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use regex::Regex;
use serde_json::{Value, json};

use super::uc_web_session::read_limited;

pub(super) const MAX_POLLS: usize = 30; // 10 minutes
const FETCH_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_ARTIFACT: usize = 100 << 20;
const MAX_REDIRECTS: usize = 3;
pub(super) const READY_TRIES: usize = 12;
const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/149.0.0.0 Safari/537.36";

static NONCE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"nonce":"([a-f0-9]+)"#).expect("constant regex"));

/// The site endpoints and cadence: fixed HTTPS origins and a 20s poll gap in production, injectable
/// so tests aim them at a fake site and run the polling loop fast. `allow_private_hosts` exists
/// because those fakes are loopback servers the SSRF guard would otherwise refuse; since they
/// cannot speak TLS it also admits `http://` artifact URLs.
#[derive(Clone, Debug)]
pub(crate) struct VeoEndpoints {
    pub base_url: String,
    pub ajax_url: String,
    pub poll_interval: Duration,
    pub ready_wait: Duration,
    pub allow_private_hosts: bool,
    /// Never follows redirects: artifact downloads follow them by hand, the AJAX calls never redirect.
    pub client: reqwest::Client,
}

impl VeoEndpoints {
    pub(crate) fn production() -> Self {
        Self {
            base_url: "https://veoaifree.com".to_owned(),
            ajax_url: "https://veoaifree.com/wp-admin/admin-ajax.php".to_owned(),
            poll_interval: Duration::from_secs(20),
            ready_wait: Duration::from_secs(5),
            allow_private_hosts: false,
            client: no_redirect_client(),
        }
    }
}

pub(crate) fn no_redirect_client() -> reqwest::Client {
    busbar_executor::egress::with_outbound_proxy(
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(FETCH_TIMEOUT),
    )
    .build()
    .unwrap_or_default()
}

/// The cookie jar the AJAX flow accumulates.
#[derive(Default)]
pub(super) struct Session {
    cookies: BTreeMap<String, String>,
}

impl Session {
    pub(super) fn cookie_header(&self) -> String {
        self.cookies
            .iter()
            .map(|(name, value)| format!("{name}={value}"))
            .collect::<Vec<_>>()
            .join("; ")
    }

    fn merge(&mut self, response: &reqwest::Response) {
        for value in response.headers().get_all("set-cookie") {
            if let Some((name, value)) = value
                .to_str()
                .ok()
                .and_then(|value| value.split(';').next())
                .and_then(|pair| pair.split_once('='))
                && !value.is_empty()
            {
                self.cookies.insert(name.trim().to_owned(), value.trim().to_owned());
            }
        }
    }
}

/// Issues one session request with the browser identity headers.
pub(super) async fn send(
    endpoints: &VeoEndpoints,
    session: &mut Session,
    method: reqwest::Method,
    target: &str,
    form: Option<String>,
) -> Result<reqwest::Response, reqwest::Error> {
    let mut request = endpoints
        .client
        .request(method, target)
        .timeout(FETCH_TIMEOUT)
        .header("user-agent", USER_AGENT)
        .header("referer", format!("{}/", endpoints.base_url));
    if let Some(form) = form {
        request = request
            .header("content-type", "application/x-www-form-urlencoded")
            .header("origin", &endpoints.base_url)
            .body(form);
    }
    let cookie = session.cookie_header();
    if !cookie.is_empty() {
        request = request.header("cookie", cookie);
    }
    let response = request.send().await?;
    session.merge(&response);
    Ok(response)
}

/// Scrapes the CSRF nonce off the homepage.
pub(super) async fn fetch_nonce(endpoints: &VeoEndpoints, session: &mut Session) -> Result<String, String> {
    let response = send(endpoints, session, reqwest::Method::GET, &endpoints.base_url, None)
        .await
        .map_err(|cause| format!("veoaifree homepage fetch failed: {cause}"))?;
    let html = read_limited(response, 5 << 20).await.map_err(|cause| cause.to_string())?;
    NONCE
        .captures(&String::from_utf8_lossy(&html))
        .and_then(|capture| capture.get(1))
        .map(|nonce| nonce.as_str().to_owned())
        .ok_or_else(|| {
            "failed to extract CSRF nonce from veoaifree.com (site layout changed or rate limited)".to_owned()
        })
}

/// Posts one admin-ajax action and answers the raw text body.
pub(super) async fn post_ajax(
    endpoints: &VeoEndpoints,
    session: &mut Session,
    nonce: &str,
    params: &[(&str, &str)],
) -> Result<String, String> {
    // The query encoder sorts by key, as Go's `url.Values.Encode` does.
    let mut fields: BTreeMap<&str, &str> = BTreeMap::from([("action", "veo_video_generator"), ("nonce", nonce)]);
    fields.extend(params.iter().copied());
    let form = url::form_urlencoded::Serializer::new(String::new()).extend_pairs(fields).finish();
    let response = send(endpoints, session, reqwest::Method::POST, &endpoints.ajax_url, Some(form))
        .await
        .map_err(|cause| cause.to_string())?;
    let body = read_limited(response, 10 << 20).await.map_err(|cause| cause.to_string())?;
    Ok(String::from_utf8_lossy(&body).into_owned())
}

/// Upstream's "0"/error sniff on AJAX answers.
pub(super) fn rejected(result: &str) -> bool {
    let trimmed = result.trim();
    trimmed.is_empty() || trimmed == "0" || trimmed.to_lowercase().contains("error")
}

/// Maps the size parameter onto the plugin's enum values.
pub(super) fn aspect(size: &str, prefix: &str) -> String {
    let value = size.to_lowercase();
    let suffix = if value.contains("9:16") || value.contains("portrait") {
        "PORTRAIT"
    } else if value.contains("1:1") || value.contains("square") {
        "SQUARE"
    } else {
        "LANDSCAPE"
    };
    format!("{prefix}_{suffix}")
}

/// The first 120 characters of an upstream answer, for error messages.
pub(super) fn first_chars(text: &str) -> String {
    text.chars().take(120).collect()
}

/// A retryable artifact fetch (202/404/409/425) versus a final failure.
#[derive(Debug)]
pub(super) enum DownloadError {
    NotReady(u16),
    Failed(String),
}

impl std::fmt::Display for DownloadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotReady(status) => write!(f, "artifact not available yet (HTTP {status})"),
            Self::Failed(message) => f.write_str(message),
        }
    }
}

fn failed(message: impl Into<String>) -> DownloadError {
    DownloadError::Failed(message.into())
}

/// Upstream's private-range list, IPv4 and IPv6; an unparseable address counts as private.
pub(super) fn is_private_addr(addr: &str) -> bool {
    let raw = addr.trim_matches(['[', ']']).to_lowercase();
    let raw = raw.strip_prefix("::ffff:").unwrap_or(&raw);
    busbar_resilience::netguard::parse_ip(raw).is_none_or(busbar_resilience::netguard::is_private_ip)
}

/// Refuses artifact hosts that are or resolve to private addresses: the AJAX answers are
/// attacker-controllable strings, so the download must not become an SSRF hop into the operator's
/// network.
pub(super) async fn assert_public_host(endpoints: &VeoEndpoints, hostname: &str) -> Result<(), String> {
    if endpoints.allow_private_hosts {
        return Ok(());
    }
    let bare = hostname.trim_matches(['[', ']']);
    if bare.parse::<IpAddr>().is_ok() {
        return if is_private_addr(bare) { Err("artifact host is a blocked address".into()) } else { Ok(()) };
    }
    let addresses: Vec<IpAddr> = tokio::net::lookup_host((bare, 443))
        .await
        .map(|found| found.map(|address| address.ip()).collect())
        .unwrap_or_default();
    if addresses.is_empty() {
        return Err("artifact host could not be resolved".into());
    }
    if addresses.iter().any(|address| is_private_addr(&address.to_string())) {
        return Err("artifact host resolves to a blocked address".into());
    }
    Ok(())
}

/// Fetches the artifact, following at most three redirects by hand so every hop re-runs the
/// public-host check, and verifying the mp4 magic before handing the bytes back.
pub(super) async fn download(
    endpoints: &VeoEndpoints,
    session: &mut Session,
    artifact_url: &str,
) -> Result<Vec<u8>, DownloadError> {
    let mut current = url::Url::parse(artifact_url).map_err(|cause| failed(cause.to_string()))?;
    for _ in 0..=MAX_REDIRECTS {
        let plain_http_ok = endpoints.allow_private_hosts && current.scheme() == "http";
        if current.scheme() != "https" && !plain_http_ok {
            return Err(failed("artifact URL must use HTTPS"));
        }
        assert_public_host(endpoints, current.host_str().unwrap_or_default())
            .await
            .map_err(DownloadError::Failed)?;
        let response = send(endpoints, session, reqwest::Method::GET, current.as_str(), None)
            .await
            .map_err(|cause| failed(cause.to_string()))?;
        let status = response.status();
        if status.is_redirection() {
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .filter(|location| !location.is_empty())
                .ok_or_else(|| failed("artifact redirect is missing a destination"))?;
            current = current.join(location).map_err(|cause| failed(cause.to_string()))?;
            continue;
        }
        match status.as_u16() {
            202 | 404 | 409 | 425 => return Err(DownloadError::NotReady(status.as_u16())),
            200 => {}
            other => return Err(failed(format!("artifact download failed (HTTP {other})"))),
        }
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .unwrap_or_default()
            .to_lowercase();
        if content_type != "video/mp4" && content_type != "application/octet-stream" {
            return Err(failed(format!("artifact returned unsupported content type ({content_type})")));
        }
        let bytes = read_limited(response, MAX_ARTIFACT + 1)
            .await
            .map_err(|cause| failed(cause.to_string()))?;
        if bytes.len() > MAX_ARTIFACT {
            return Err(failed("artifact exceeds 100MB limit"));
        }
        if bytes.len() < 12 || &bytes[4..8] != b"ftyp" {
            return Err(failed("artifact is not a valid MP4 file"));
        }
        return Ok(bytes);
    }
    Err(failed("artifact exceeded the redirect limit"))
}

/// Keeps retrying the not-yet-ready statuses.
pub(super) async fn download_with_retry(
    endpoints: &VeoEndpoints,
    session: &mut Session,
    artifact_url: &str,
) -> Result<Vec<u8>, String> {
    let mut last = String::new();
    for _ in 0..READY_TRIES {
        match download(endpoints, session, artifact_url).await {
            Ok(bytes) => return Ok(bytes),
            Err(DownloadError::NotReady(status)) => {
                last = DownloadError::NotReady(status).to_string();
                tokio::time::sleep(endpoints.ready_wait).await;
            }
            Err(DownloadError::Failed(message)) => return Err(message),
        }
    }
    Err(last)
}

/// `/v1/images/generations` for veoaifree-web: the nano-banana generator answering URLs or raw
/// base64 parts. Every failure answers 502, as in Go.
pub(super) async fn image_lane(endpoints: &VeoEndpoints, body: &[u8]) -> Response {
    match generate_image(endpoints, body).await {
        Ok(response) => response,
        Err(message) => crate::media::error_json::json_error(StatusCode::BAD_GATEWAY, message),
    }
}

async fn generate_image(endpoints: &VeoEndpoints, body: &[u8]) -> Result<Response, String> {
    let request: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let text = |key: &str| request.get(key).and_then(Value::as_str).unwrap_or_default();
    let prompt = text("prompt").trim();
    if prompt.is_empty() {
        return Err("missing required field: prompt".into());
    }
    let mut session = Session::default();
    let nonce = fetch_nonce(endpoints, &mut session).await?;
    let aspect = aspect(text("size"), "IMAGE_ASPECT_RATIO");
    let result = post_ajax(
        endpoints,
        &mut session,
        &nonce,
        &[
            ("promptIMG", prompt),
            ("totalVariationsIMG", "1"),
            ("aspectRatioIMG", &aspect),
            ("actionType", "banan-image-generator"),
        ],
    )
    .await?;
    if rejected(&result) {
        return Err(format!("veoaifree image generation failed: {}", first_chars(result.trim())));
    }
    let data = result
        .trim()
        .split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(|part| {
            if part.starts_with("http://") || part.starts_with("https://") {
                json!({"url": part})
            } else {
                json!({"b64_json": part, "mime_type": "image/png"})
            }
        })
        .collect::<Vec<_>>();
    if data.is_empty() {
        return Err("veoaifree image generation returned no artifacts".into());
    }
    Ok(Json(json!({"created": chrono::Utc::now().timestamp(), "data": data})).into_response())
}
