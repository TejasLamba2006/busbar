//! UC web Clerk session plumbing, ported from Go `uc_web_session.go` / `uc_web.go`: the cookie jar,
//! the 60s `__session` JWT minted from the durable `__client` cookie (and the rotated cookie
//! persisted back onto the connection), the result poll and the artifact download.

use std::{collections::BTreeMap, time::Duration};

use axum::{
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use base64::Engine;
use serde_json::{Value, json};

use crate::ApiState;

pub(super) const ORIGIN: &str = "https://uncensored.com";
const CLERK_JS_VERSION: &str = "5.127.1";
const POLL_TIMEOUT: Duration = Duration::from_secs(300);
/// The longest result wait a response may ask for; Go has no cap, a bound keeps the deadline
/// arithmetic finite.
const MAX_POLL_TIMEOUT: Duration = Duration::from_secs(24 * 3600);
const CALL_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_ARTIFACT: usize = 100 << 20;

/// The persona endpoints: fixed HTTPS origins in production, injectable so tests aim them at fakes.
#[derive(Clone, Debug)]
pub(crate) struct UcEndpoints {
    pub clerk_fapi: String,
    pub image_url: String,
    pub video_url: String,
    pub signed_url: String,
    pub poll_interval: Duration,
}

impl UcEndpoints {
    pub(crate) fn production() -> Self {
        Self {
            clerk_fapi: "https://clerk.uncensored.com".to_owned(),
            image_url: "https://internal.chatuncensored.ai/v2/image-gen".to_owned(),
            video_url: "https://internal.chatuncensored.ai/image_to_video".to_owned(),
            signed_url: "https://internal-6.pubyar.com/generate-signed-url".to_owned(),
            poll_interval: Duration::from_secs(5),
        }
    }
}

/// A lane failure with the HTTP status the caller must answer with. Go's `ucMediaError` carries a
/// typed status; any other failure shape answers 502.
#[derive(Debug)]
pub(crate) struct UcError {
    pub status: StatusCode,
    pub message: String,
}

impl UcError {
    pub(crate) fn new(status: u16, message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY),
            message: message.into(),
        }
    }

    pub(crate) fn plain(message: impl Into<String>) -> Self {
        Self::new(502, message)
    }
}

impl IntoResponse for UcError {
    fn into_response(self) -> Response {
        crate::media::error_json::json_error(self.status, self.message)
    }
}

/// A minted Clerk session.
#[derive(Debug)]
pub(crate) struct Session {
    pub jwt: String,
    pub uid: String,
    pub rotated_client: String,
}

impl Session {
    /// The headers every persona API call carries (the JSON content type comes with the body).
    pub(crate) fn api_headers(&self) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in [
            ("authorization", format!("Bearer {}", self.jwt)),
            ("origin", ORIGIN.to_owned()),
            ("referer", format!("{ORIGIN}/")),
        ] {
            if let Ok(value) = value.parse() {
                headers.insert(name, value);
            }
        }
        headers
    }
}

/// Dashboard cookie check: mints a Clerk session without spending a generation.
pub(crate) async fn validate_cookie(state: &ApiState, cookie: &str) -> (bool, String) {
    validate_cookie_at(state, &UcEndpoints::production(), cookie).await
}

pub(super) async fn validate_cookie_at(
    state: &ApiState,
    endpoints: &UcEndpoints,
    cookie: &str,
) -> (bool, String) {
    match mint(state, endpoints, cookie).await {
        Ok(_) => (true, String::new()),
        Err(error) => (false, error.message),
    }
}

/// Mints the Clerk session over the best `uc-web` connection, persists a rotated `__client`
/// cookie and stamps the connection used (Go `withUcSession`). A pinned connection id is not
/// honoured: the Go lane always lets the rotation choose.
pub(super) async fn acquire(
    state: &ApiState,
    endpoints: &UcEndpoints,
    kind: &str,
) -> Result<Session, UcError> {
    let ctx = busbar_chat::connections::SelectCtx {
        service_kind: kind.to_owned(),
        ..Default::default()
    };
    let selected = state
        .chat
        .get_best_connection("uc-web", "", &[], "", &ctx)
        .map_err(|cause| UcError::plain(format!("no active connection for uc-web: {cause}")))?;
    let cookie = selected.data.api_key.as_str();
    let session = mint(state, endpoints, cookie).await?;
    let id = selected.conn.id.as_str();
    if id != "noauth" {
        let next = with_rotated_client(cookie, &session.rotated_client);
        if !next.is_empty()
            && let Some(data) = swap_api_key(&selected.conn.data, &next)
        {
            let _ = state.repo.update_connection_data_context(id, &data);
        }
        let _ = state.repo.update_connection_last_used(id);
    }
    Ok(session)
}

/// Mints the 60s Clerk `__session` JWT from the durable `__client` cookie. Newer Clerk clients
/// ship a `__client` JWT without a `sid` claim, so the session id falls back to
/// `GET /v1/client`'s session list.
pub(super) async fn mint(
    state: &ApiState,
    endpoints: &UcEndpoints,
    cookie_header: &str,
) -> Result<Session, UcError> {
    let jar = parse_cookie(cookie_header);
    let Some(client) = jar.get("__client").filter(|value| !value.is_empty()) else {
        return Err(UcError::new(
            401,
            "UC credential missing the __client cookie — paste the full uncensored.com Cookie header from a logged-in session",
        ));
    };
    let jar_header = jar_header(&jar);
    let mut sid = decode_claims(client)
        .and_then(|claims| claims.get("sid").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_default();
    let mut rotated = String::new();
    if sid.is_empty() {
        let listing = state
            .http
            .get(format!("{}/v1/client?_clerk_js_version={CLERK_JS_VERSION}", endpoints.clerk_fapi))
            .header("cookie", &jar_header)
            .header("origin", ORIGIN)
            .header("referer", format!("{ORIGIN}/"))
            .header("accept", "application/json")
            .timeout(CALL_TIMEOUT)
            .send()
            .await;
        // A failed listing is not an error here: the missing session id answers below.
        if let Ok(response) = listing {
            rotated = read_set_cookie(response.headers(), "__client");
            let body = read_limited(response, 1 << 20).await.unwrap_or_default();
            sid = serde_json::from_slice::<Value>(&body)
                .ok()
                .map(|payload| session_id(&payload))
                .unwrap_or_default();
        }
    }
    if sid.is_empty() {
        return Err(UcError::new(
            401,
            "UC Clerk session not found — the __client cookie has no active session. Log in again and re-paste the Cookie header",
        ));
    }

    let response = state
        .http
        .post(format!(
            "{}/v1/client/sessions/{sid}/tokens?_clerk_js_version={CLERK_JS_VERSION}",
            endpoints.clerk_fapi
        ))
        .header("content-type", "application/x-www-form-urlencoded")
        .header("origin", ORIGIN)
        .header("referer", format!("{ORIGIN}/"))
        .header("cookie", &jar_header)
        .body("")
        .timeout(CALL_TIMEOUT)
        .send()
        .await
        .map_err(|cause| UcError::new(502, format!("UC Clerk token mint failed: {cause}")))?;
    let status = response.status();
    if status != reqwest::StatusCode::OK {
        let detail = read_limited(response, 200).await.unwrap_or_default();
        return Err(UcError::new(
            status.as_u16(),
            format!("UC Clerk token mint failed (HTTP {}) {}", status.as_u16(), String::from_utf8_lossy(&detail)),
        ));
    }
    let rotated_now = read_set_cookie(response.headers(), "__client");
    if !rotated_now.is_empty() {
        rotated = rotated_now;
    }
    let raw = read_limited(response, 1 << 20).await.unwrap_or_default();
    let Some(jwt) = serde_json::from_slice::<Value>(&raw)
        .ok()
        .and_then(|body| body.get("jwt").and_then(Value::as_str).map(str::to_owned))
        .filter(|jwt| !jwt.is_empty())
    else {
        return Err(UcError::new(502, "UC Clerk token mint returned no jwt"));
    };
    let uid = decode_claims(&jwt)
        .and_then(|claims| claims.get("uid").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_default();
    Ok(Session { jwt, uid, rotated_client: rotated })
}

/// The active session's id from a `/v1/client` payload: the last active one, else the first listed.
fn session_id(payload: &Value) -> String {
    let sessions = ["/response/sessions", "/client/sessions", "/sessions"]
        .iter()
        .filter_map(|pointer| payload.pointer(pointer).and_then(Value::as_array))
        .find(|sessions| !sessions.is_empty());
    let mut sid = String::new();
    for session in sessions.into_iter().flatten() {
        let id = session.get("id").and_then(Value::as_str).unwrap_or_default();
        if session.get("status").and_then(Value::as_str) == Some("active") || sid.is_empty() {
            sid = id.to_owned();
        }
    }
    sid
}

/// Posts a JSON body and reads the response's result URL plus its optional `timeout_seconds`.
pub(super) async fn post_json(
    state: &ApiState,
    url: &str,
    headers: &HeaderMap,
    payload: &Value,
) -> Result<(String, Duration), UcError> {
    let out = post_json_into(state, url, headers, payload).await?;
    let Some(result_url) = out.get("url").and_then(Value::as_str).filter(|url| !url.is_empty()) else {
        return Err(UcError::new(502, "UC response carried no result url"));
    };
    let timeout = out
        .get("timeout_seconds")
        .and_then(Value::as_f64)
        .filter(|seconds| *seconds > 0.0)
        .and_then(|seconds| Duration::try_from_secs_f64(seconds).ok())
        .map_or(POLL_TIMEOUT, |timeout| timeout.min(MAX_POLL_TIMEOUT));
    Ok((result_url.to_owned(), timeout))
}

pub(super) async fn post_json_into(
    state: &ApiState,
    url: &str,
    headers: &HeaderMap,
    payload: &Value,
) -> Result<Value, UcError> {
    let response = state
        .http
        .post(url)
        .headers(headers.clone())
        .json(payload)
        .timeout(CALL_TIMEOUT)
        .send()
        .await
        .map_err(|cause| UcError::new(502, format!("UC request failed: {cause}")))?;
    let status = response.status();
    if status != reqwest::StatusCode::OK {
        let detail = read_limited(response, 200).await.unwrap_or_default();
        return Err(UcError::new(
            status.as_u16(),
            format!("UC request failed (HTTP {}) {}", status.as_u16(), String::from_utf8_lossy(&detail)),
        ));
    }
    let body = read_limited(response, 10 << 20)
        .await
        .map_err(|cause| UcError::plain(cause.to_string()))?;
    serde_json::from_slice(&body).map_err(|_| UcError::new(502, "UC response was not valid JSON"))
}

/// HEAD-polls the pre-determined result URL until it serves 200. A 4xx other than 429 is logged
/// and polling continues: the artifact can appear after a transient probe failure.
pub(super) async fn poll_result(
    state: &ApiState,
    endpoints: &UcEndpoints,
    url: &str,
    timeout: Duration,
) -> Result<(), UcError> {
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        tokio::time::sleep(endpoints.poll_interval).await;
        let Ok(response) = state
            .http
            .head(url)
            .header("referer", format!("{ORIGIN}/"))
            .timeout(CALL_TIMEOUT)
            .send()
            .await
        else {
            continue; // transient network: keep polling
        };
        let status = response.status();
        if status == reqwest::StatusCode::OK {
            return Ok(());
        }
        if status.is_client_error() && status != reqwest::StatusCode::TOO_MANY_REQUESTS {
            tracing::warn!(status = status.as_u16(), "uc-web result poll got HTTP status");
        }
    }
    Err(UcError::new(504, "UC result did not become available in time"))
}

/// Fetches the finished artifact as base64 plus its MIME type.
pub(super) async fn download(state: &ApiState, url: &str) -> Result<(String, String), UcError> {
    let response = state
        .http
        .get(url)
        .header("referer", format!("{ORIGIN}/"))
        .timeout(CALL_TIMEOUT)
        .send()
        .await
        .map_err(|cause| UcError::plain(cause.to_string()))?;
    if response.status() != reqwest::StatusCode::OK {
        return Err(UcError::new(
            502,
            format!("UC result download failed (HTTP {})", response.status().as_u16()),
        ));
    }
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .unwrap_or_default()
        .to_owned();
    let bytes = read_limited(response, MAX_ARTIFACT + 1)
        .await
        .map_err(|cause| UcError::plain(cause.to_string()))?;
    if bytes.len() > MAX_ARTIFACT {
        return Err(UcError::new(502, "UC artifact exceeds 100MB limit"));
    }
    let mime = if content_type.is_empty() || content_type == "application/octet-stream" {
        detect_content_type(&bytes).to_owned()
    } else {
        content_type
    };
    Ok((base64::engine::general_purpose::STANDARD.encode(bytes), mime))
}

/// Decodes an input image reference (data URL, http(s) URL or bare base64); URLs go through the
/// SSRF-guarded image downloader.
pub(super) async fn resolve_image_bytes(reference: &str) -> Result<Vec<u8>, UcError> {
    let standard = &base64::engine::general_purpose::STANDARD;
    let decode = |encoded: &str| {
        standard
            .decode(encoded)
            .map_err(|cause| UcError::plain(format!("illegal base64 data in input image: {cause}")))
    };
    if let Some(rest) = reference.strip_prefix("data:")
        && let Some((media_type, rest)) = rest.split_once(';')
        && !media_type.contains(';')
        && let Some(encoded) = rest.strip_prefix("base64,")
        && !encoded.contains('\n')
    {
        return decode(encoded);
    }
    if reference.starts_with("http://") || reference.starts_with("https://") {
        return super::vision_image_download::download_capped(reference, UC_INPUT_IMAGE_LIMIT)
            .await
            .map_err(UcError::plain);
    }
    decode(reference)
}

/// The most an input image may weigh on the uc-web lane (Go `io.LimitReader(resp.Body, 50<<20)`).
const UC_INPUT_IMAGE_LIMIT: usize = 50 << 20;

/// Reads at most `limit` bytes of a response body (Go `io.LimitReader`).
pub(super) async fn read_limited(mut response: reqwest::Response, limit: usize) -> Result<Vec<u8>, reqwest::Error> {
    let mut out = Vec::new();
    while out.len() < limit {
        let Some(chunk) = response.chunk().await? else { break };
        let room = limit - out.len();
        out.extend_from_slice(&chunk[..chunk.len().min(room)]);
    }
    Ok(out)
}

/// The subset of Go `http.DetectContentType` the artifacts need.
fn detect_content_type(bytes: &[u8]) -> &'static str {
    let head = &bytes[..bytes.len().min(512)];
    if head.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else if head.starts_with(b"\xff\xd8\xff") {
        "image/jpeg"
    } else if head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a") {
        "image/gif"
    } else if head.len() >= 12 && &head[..4] == b"RIFF" && &head[8..12] == b"WEBP" {
        "image/webp"
    } else if head.len() >= 12 && &head[4..8] == b"ftyp" {
        "video/mp4"
    } else if head.starts_with(b"\x1a\x45\xdf\xa3") {
        "video/webm"
    } else if !head.is_empty()
        && head.iter().all(|&byte| matches!(byte, b'\t' | b'\n' | b'\r' | 0x20..=0x7e) || byte >= 0x80)
    {
        "text/plain; charset=utf-8"
    } else {
        "application/octet-stream"
    }
}

/// The stored data blob with `apiKey` swapped for `next_cookie`; `None` when the blob is not a
/// JSON object.
fn swap_api_key(conn_data: &str, next_cookie: &str) -> Option<String> {
    let mut data: Value = serde_json::from_str(conn_data).ok()?;
    data.as_object_mut()?.insert("apiKey".into(), json!(next_cookie));
    serde_json::to_string(&data).ok()
}

/// The cookie header with the rotated `__client` swapped in, or "" when there is nothing to
/// persist (no rotation, or the same value).
pub(super) fn with_rotated_client(cookie: &str, rotated: &str) -> String {
    let mut jar = parse_cookie(cookie);
    if rotated.is_empty() || jar.get("__client").is_some_and(|current| current == rotated) {
        return String::new();
    }
    jar.insert("__client".into(), rotated.to_owned());
    jar_header(&jar)
}

pub(super) fn parse_cookie(value: &str) -> BTreeMap<String, String> {
    value
        .split(';')
        .filter_map(|item| item.split_once('='))
        .map(|(name, value)| (name.trim().to_owned(), value.trim().to_owned()))
        .filter(|(name, _)| !name.is_empty())
        .collect()
}

fn jar_header(jar: &BTreeMap<String, String>) -> String {
    jar.iter().map(|(name, value)| format!("{name}={value}")).collect::<Vec<_>>().join("; ")
}

/// The first `name=` value among a response's `Set-Cookie` headers, or "".
fn read_set_cookie(headers: &HeaderMap, name: &str) -> String {
    headers
        .get_all("set-cookie")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .filter_map(|value| value.split(';').next()?.split_once('='))
        .find(|(key, _)| key.trim() == name)
        .map(|(_, value)| value.trim().to_owned())
        .unwrap_or_default()
}

/// Reads the payload claims without verifying the signature; the token was minted by Clerk this
/// same request (or is the durable client JWT).
pub(super) fn decode_claims(token: &str) -> Option<Value> {
    let parts: Vec<&str> = token.split('.').collect();
    let [_, payload, _] = parts[..] else { return None };
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload)
        // Some issuers pad; tolerate the padded alphabet too.
        .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(payload))
        .ok()?;
    serde_json::from_slice::<Value>(&bytes).ok().filter(Value::is_object)
}
